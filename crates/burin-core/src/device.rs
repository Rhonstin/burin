//! Platform-specific raw device access: opening for direct I/O, unmounting
//! volumes before writing and re-reading the partition table afterwards.

use std::fs::File;
use std::io::{self, Read, Write};

use crate::aligned::{AlignedBuf, round_up};
use crate::drive::Drive;
use crate::error::IoResultExt;
use crate::Result;

/// Keeps whatever must stay alive while a device is being written
/// (volume locks on Windows).
pub(crate) struct Prepared {
    #[allow(dead_code)] // Held only so the handles are closed on drop.
    locks: Vec<File>,
}

impl Prepared {
    pub fn none() -> Self {
        Self { locks: Vec::new() }
    }
}

pub(crate) struct Device {
    file: File,
    /// Writes and reads must be multiples of this size.
    block_size: usize,
    /// Linux only: the file was opened with `O_DIRECT`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    direct: bool,
}

impl Device {
    pub fn open_write(drive: &Drive) -> Result<Self> {
        let (file, direct) = sys::open(&drive.raw, true)
            .context(|| format!("cannot open {} for writing", drive.device))?;
        Ok(Self { file, block_size: block_size(drive), direct })
    }

    pub fn open_read(drive: &Drive) -> Result<Self> {
        let (file, direct) = sys::open(&drive.raw, false)
            .context(|| format!("cannot open {} for reading", drive.device))?;
        Ok(Self { file, block_size: block_size(drive), direct })
    }

    /// Writes a chunk. Only the last chunk may be shorter than the buffer
    /// capacity; its tail must still be zeroed (fresh [`AlignedBuf`]s are).
    pub fn write_chunk(&mut self, buf: &AlignedBuf) -> io::Result<()> {
        let len = buf.len();
        if len.is_multiple_of(self.block_size) {
            return self.file.write_all(buf);
        }
        #[cfg(target_os = "linux")]
        if self.direct {
            // Write the aligned part directly, then the tail through the page cache,
            // so no bytes past the end of the image are touched.
            let aligned = len - len % self.block_size;
            self.file.write_all(&buf[..aligned])?;
            sys::set_direct(&self.file, false)?;
            self.direct = false;
            return self.file.write_all(&buf[aligned..]);
        }
        #[cfg(target_os = "linux")]
        return self.file.write_all(buf);
        // Raw devices on macOS and Windows only accept whole sectors: pad with zeros.
        #[cfg(not(target_os = "linux"))]
        {
            self.file.write_all(buf.with_tail(round_up(len, self.block_size)))
        }
    }

    /// Reads up to `want` bytes into `buf` (reading whole sectors), returning
    /// how many valid bytes it holds.
    pub fn read_chunk(&mut self, buf: &mut AlignedBuf, want: usize) -> io::Result<usize> {
        let request = round_up(want, self.block_size).min(buf.capacity());
        let target = &mut buf.full_mut()[..request];
        let mut filled = 0;
        while filled < request {
            match self.file.read(&mut target[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let valid = filled.min(want);
        buf.set_len(valid);
        Ok(valid)
    }

    pub fn sync(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.file.sync_all()?;
        #[cfg(target_os = "linux")]
        sys::drop_cache(&self.file);
        Ok(())
    }
}

fn block_size(drive: &Drive) -> usize {
    (drive.logical_block_size as usize).clamp(512, crate::aligned::ALIGN)
}

/// Unmounts every volume of the drive so it can be opened exclusively.
pub(crate) fn prepare(drive: &Drive) -> Result<Prepared> {
    sys::prepare(drive)
}

/// Makes the OS notice the new partition table; optionally ejects the drive.
pub(crate) fn finish(drive: &Drive, eject: bool) {
    sys::finish(drive, eject)
}

#[cfg(target_os = "linux")]
mod sys {
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};

    use super::Prepared;
    use crate::drive::Drive;
    use crate::{Error, Result};

    // _IO(0x12, 95): re-read partition table.
    const BLKRRPART: libc::c_ulong = 0x125f;

    pub fn open(path: &str, write: bool) -> io::Result<(File, bool)> {
        let is_block = std::fs::metadata(path)?.file_type().is_block_device();
        let mut flags = libc::O_DIRECT;
        if is_block && write {
            // Fails with EBUSY if anything (a mounted filesystem, LVM, ...) holds the device.
            flags |= libc::O_EXCL;
        }
        let attempt = |flags| OpenOptions::new().read(!write).write(write).custom_flags(flags).open(path);
        match attempt(flags) {
            Ok(file) => Ok((file, true)),
            // tmpfs and a few other filesystems reject O_DIRECT; only relevant for file targets.
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) && !is_block => {
                Ok((attempt(flags & !libc::O_DIRECT)?, false))
            }
            Err(e) => Err(e),
        }
    }

    pub fn set_direct(file: &File, direct: bool) -> io::Result<()> {
        let fd = file.as_raw_fd();
        // SAFETY: plain fcntl calls on an owned, open descriptor.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            let flags = if direct { flags | libc::O_DIRECT } else { flags & !libc::O_DIRECT };
            if libc::fcntl(fd, libc::F_SETFL, flags) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn drop_cache(file: &File) {
        // SAFETY: advisory call on an open descriptor.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }

    pub fn prepare(drive: &Drive) -> Result<Prepared> {
        // Deepest mountpoints first so nested mounts don't block their parents.
        let mut paths: Vec<&str> = drive.mountpoints.iter().map(|m| m.path.as_str()).collect();
        paths.sort_by_key(|p| std::cmp::Reverse(p.len()));
        for path in paths {
            let c = CString::new(path).map_err(|_| Error::Validation(format!("bad mountpoint {path}")))?;
            // SAFETY: valid NUL-terminated path.
            if unsafe { libc::umount2(c.as_ptr(), 0) } != 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EINVAL) {
                    // EINVAL: not mounted anymore. Anything else is a real failure.
                    return Err(Error::IoContext { context: format!("cannot unmount {path}"), source: err });
                }
            }
        }
        Ok(Prepared { locks: Vec::new() })
    }

    pub fn finish(drive: &Drive, eject: bool) {
        if let Ok(file) = File::open(&drive.raw) {
            // SAFETY: ioctl without arguments on an open block device.
            unsafe { libc::ioctl(file.as_raw_fd(), BLKRRPART) };
        }
        if eject {
            // Let udev settle, then unmount anything the desktop auto-mounted.
            std::thread::sleep(std::time::Duration::from_secs(1));
            if let Ok(Some(fresh)) = crate::drive::find(&drive.device, Default::default()) {
                let _ = prepare(&fresh);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::process::Command;

    use super::Prepared;
    use crate::drive::Drive;
    use crate::{Error, Result};

    pub fn open(path: &str, write: bool) -> io::Result<(File, bool)> {
        let file = OpenOptions::new().read(!write).write(write).open(path)?;
        // SAFETY: fcntl on an open descriptor; disables the unified buffer cache.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) };
        Ok((file, true))
    }

    pub fn prepare(drive: &Drive) -> Result<Prepared> {
        let output = Command::new("/usr/sbin/diskutil")
            .args(["unmountDisk", "force", &drive.device])
            .output()
            .map_err(|e| Error::Command { command: "diskutil unmountDisk".into(), message: e.to_string() })?;
        if !output.status.success() {
            return Err(Error::Command {
                command: "diskutil unmountDisk".into(),
                message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Ok(Prepared { locks: Vec::new() })
    }

    pub fn finish(drive: &Drive, eject: bool) {
        let action = if eject { "eject" } else { "unmountDisk" };
        let _ = Command::new("/usr/sbin/diskutil").args([action, &drive.device]).output();
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_DISK_UPDATE_PROPERTIES,
    };

    use super::Prepared;
    use crate::drive::Drive;
    use crate::{Error, Result};

    pub fn open(path: &str, write: bool) -> io::Result<(File, bool)> {
        let file = OpenOptions::new()
            .read(true)
            .write(write)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH)
            .open(path)?;
        Ok((file, true))
    }

    fn ioctl(file: &File, code: u32) -> io::Result<()> {
        let mut returned = 0u32;
        // SAFETY: control codes without input/output buffers on an open handle.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as _,
                code,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Locks and dismounts each lettered volume; the locks are held (via the
    /// returned handles) until writing finishes, so Windows can't remount them.
    pub fn prepare(drive: &Drive) -> Result<Prepared> {
        let mut locks = Vec::new();
        for mount in &drive.mountpoints {
            let letter = mount.path.trim_end_matches('\\');
            let volume = format!(r"\\.\{letter}");
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(&volume)
                .map_err(|e| Error::IoContext { context: format!("cannot open volume {letter}"), source: e })?;
            let mut locked = Err(io::Error::other("not attempted"));
            for _ in 0..10 {
                locked = ioctl(&file, FSCTL_LOCK_VOLUME);
                if locked.is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            locked.map_err(|e| Error::IoContext { context: format!("cannot lock volume {letter}"), source: e })?;
            ioctl(&file, FSCTL_DISMOUNT_VOLUME)
                .map_err(|e| Error::IoContext { context: format!("cannot dismount {letter}"), source: e })?;
            locks.push(file);
        }
        Ok(Prepared { locks })
    }

    pub fn finish(drive: &Drive, _eject: bool) {
        if let Ok((file, _)) = open(&drive.raw, false) {
            let _ = ioctl(&file, IOCTL_DISK_UPDATE_PROPERTIES);
        }
    }
}
