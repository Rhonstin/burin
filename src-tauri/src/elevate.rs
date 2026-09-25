//! Starting the writer with administrator rights on each platform.

use std::io;
use std::path::Path;
use std::process::Child;

/// A process started with elevated rights.
pub enum Elevated {
    #[cfg_attr(windows, allow(dead_code))]
    Process(Child),
    #[cfg(windows)]
    Windows(windows::ProcessHandle),
}

pub enum Exit {
    Code(i32),
    /// The user dismissed the password / UAC prompt.
    #[cfg_attr(windows, allow(dead_code))] // UAC reports this from ShellExecuteExW instead.
    AuthCancelled,
    /// Elevation itself failed (not authorized, no polkit agent, ...).
    #[cfg_attr(windows, allow(dead_code))]
    AuthFailed(String),
}

impl Elevated {
    pub fn try_wait(&mut self) -> io::Result<Option<Exit>> {
        match self {
            Elevated::Process(child) => {
                let Some(status) = child.try_wait()? else { return Ok(None) };
                let stderr = read_stderr(child);
                Ok(Some(interpret(status.code().unwrap_or(-1), &stderr)))
            }
            #[cfg(windows)]
            Elevated::Windows(handle) => Ok(handle.try_wait()?.map(Exit::Code)),
        }
    }

    #[allow(irrefutable_let_patterns)] // Only one variant outside Windows.
    pub fn kill(&mut self) {
        // Only works while the elevation helper itself is still ours (e.g. the
        // password prompt is showing); the root process is stopped over IPC.
        if let Elevated::Process(child) = self {
            let _ = child.kill();
        }
    }
}

fn read_stderr(child: &mut Child) -> String {
    use std::io::Read;
    let mut text = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut text);
    }
    text
}

#[cfg(target_os = "linux")]
fn interpret(code: i32, stderr: &str) -> Exit {
    match code {
        // pkexec: 126 = dialog dismissed, 127 = not authorized / no agent.
        126 => Exit::AuthCancelled,
        127 => Exit::AuthFailed(non_empty(stderr, "not authorized (is a polkit agent running?)")),
        c => Exit::Code(c),
    }
}

#[cfg(target_os = "macos")]
fn interpret(code: i32, stderr: &str) -> Exit {
    // osascript reports the script's failure, not the writer's exit code.
    if stderr.contains("(-128)") {
        Exit::AuthCancelled
    } else if code != 0 && stderr.contains("execution error") && !stderr.contains("burin-writer") {
        Exit::AuthFailed(non_empty(stderr, "authorization failed"))
    } else {
        Exit::Code(code)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn interpret(code: i32, _stderr: &str) -> Exit {
    Exit::Code(code)
}

#[cfg_attr(windows, allow(dead_code))]
fn non_empty(text: &str, fallback: &str) -> String {
    let text = text.trim();
    if text.is_empty() { fallback.to_owned() } else { text.to_owned() }
}

#[cfg(target_os = "linux")]
pub fn spawn(program: &Path, args: &[String]) -> io::Result<Elevated> {
    use std::process::{Command, Stdio};

    // SAFETY: geteuid has no preconditions.
    let is_root = unsafe { libc::geteuid() } == 0;
    let mut command = if is_root {
        Command::new(program)
    } else {
        let mut c = Command::new("pkexec");
        c.arg("--disable-internal-agent").arg(program);
        c
    };
    let child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    Ok(Elevated::Process(child))
}

#[cfg(target_os = "macos")]
pub fn spawn(program: &Path, args: &[String]) -> io::Result<Elevated> {
    use std::process::{Command, Stdio};

    let shell = std::iter::once(program.display().to_string())
        .chain(args.iter().cloned())
        .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
        .collect::<Vec<_>>()
        .join(" ");
    let applescript = format!(
        "do shell script \"{}\" with prompt \"Burin needs to write to the selected drive.\" with administrator privileges",
        shell.replace('\\', r"\\").replace('"', "\\\"")
    );
    let child = Command::new("/usr/bin/osascript")
        .args(["-e", &applescript])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    Ok(Elevated::Process(child))
}

#[cfg(windows)]
pub fn spawn(program: &Path, args: &[String]) -> io::Result<Elevated> {
    windows::run_as(program, args).map(Elevated::Windows)
}

#[cfg(windows)]
pub mod windows {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    pub struct ProcessHandle(HANDLE);

    // SAFETY: a process handle may be used from any thread.
    unsafe impl Send for ProcessHandle {}

    impl ProcessHandle {
        pub fn try_wait(&mut self) -> io::Result<Option<i32>> {
            // SAFETY: valid process handle owned by self.
            unsafe {
                if WaitForSingleObject(self.0, 0) != WAIT_OBJECT_0 {
                    return Ok(None);
                }
                let mut code = 0u32;
                if GetExitCodeProcess(self.0, &mut code) == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(code as i32))
            }
        }
    }

    impl Drop for ProcessHandle {
        fn drop(&mut self) {
            // SAFETY: closing a handle we own.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    /// Quotes an argument following the `CommandLineToArgvW` rules.
    pub fn quote(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            return arg.to_owned();
        }
        let mut out = String::from('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                c => {
                    out.extend(std::iter::repeat_n('\\', backslashes));
                    out.push(c);
                    backslashes = 0;
                }
            }
        }
        out.extend(std::iter::repeat_n('\\', backslashes * 2));
        out.push('"');
        out
    }

    pub fn run_as(program: &Path, args: &[String]) -> io::Result<ProcessHandle> {
        let params = args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
        let verb = wide(OsStr::new("runas"));
        let file = wide(program.as_os_str());
        let params = wide(OsStr::new(&params));
        // SAFETY: zero is a valid initial state for this plain C struct.
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        // SAFETY: all pointers outlive the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "cancelled"));
            }
            return Err(err);
        }
        if info.hProcess.is_null() {
            return Err(io::Error::other("the elevated process handle is missing"));
        }
        Ok(ProcessHandle(info.hProcess))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn quoting() {
            assert_eq!(super::quote("plain"), "plain");
            assert_eq!(super::quote(r"C:\My Images\os.img"), r#""C:\My Images\os.img""#);
            assert_eq!(super::quote(r#"a"b"#), r#""a\"b""#);
            assert_eq!(super::quote(r"dir with space\"), r#""dir with space\\""#);
        }
    }
}
