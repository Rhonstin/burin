//! Page-aligned byte buffers, required for direct (unbuffered) I/O on
//! block devices: `O_DIRECT` on Linux, raw devices on macOS and
//! `FILE_FLAG_NO_BUFFERING` on Windows.

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::io::{self, Read};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// Alignment that satisfies every sector size we care about (512 and 4K).
pub const ALIGN: usize = 4096;

pub struct AlignedBuf {
    ptr: NonNull<u8>,
    cap: usize,
    len: usize,
}

// SAFETY: the buffer exclusively owns its allocation, like a `Vec<u8>`.
unsafe impl Send for AlignedBuf {}
unsafe impl Sync for AlignedBuf {}

impl AlignedBuf {
    /// Allocates a zeroed buffer whose capacity is `capacity` rounded up to [`ALIGN`].
    pub fn new(capacity: usize) -> Self {
        let cap = round_up(capacity.max(1), ALIGN);
        let layout = Self::layout(cap);
        // SAFETY: `layout` has a non-zero size.
        let ptr = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(ptr).unwrap_or_else(|| handle_alloc_error(layout));
        Self { ptr, cap, len: 0 }
    }

    fn layout(cap: usize) -> Layout {
        Layout::from_size_align(cap, ALIGN).expect("valid aligned layout")
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Sets the length of the initialized part. Memory is always initialized
    /// (zeroed on allocation), so this is safe.
    pub fn set_len(&mut self, len: usize) {
        assert!(len <= self.cap, "length exceeds capacity");
        self.len = len;
    }

    /// The whole allocation, regardless of the current length.
    pub fn full_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` is valid for `cap` initialized bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.cap) }
    }

    /// The first `len` bytes of the allocation, which may extend past the
    /// current length. Bytes past the length are zero unless they were
    /// written through [`full_mut`](Self::full_mut).
    pub fn with_tail(&self, len: usize) -> &[u8] {
        assert!(len <= self.cap, "length exceeds capacity");
        // SAFETY: `len <= cap` and the memory is initialized.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), len) }
    }

    /// Reads from `reader` until the buffer is full or the reader is exhausted.
    /// Returns the number of bytes now held (0 means end of stream).
    pub fn fill_from(&mut self, reader: &mut dyn Read) -> io::Result<usize> {
        self.len = 0;
        while self.len < self.cap {
            let start = self.len;
            match reader.read(&mut self.full_mut()[start..]) {
                Ok(0) => break,
                Ok(n) => self.len += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(self.len)
    }
}

impl Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `len <= cap` and the memory is initialized.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, with exclusive access through `&mut self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with the same layout.
        unsafe { dealloc(self.ptr.as_ptr(), Self::layout(self.cap)) }
    }
}

pub fn round_up(value: usize, multiple: usize) -> usize {
    value.div_ceil(multiple) * multiple
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_aligned_and_fills() {
        let mut buf = AlignedBuf::new(10_000);
        assert_eq!(buf.capacity(), 12_288);
        assert_eq!(buf.as_ptr() as usize % ALIGN, 0);
        let data = vec![7u8; 5000];
        assert_eq!(buf.fill_from(&mut &data[..]).unwrap(), 5000);
        assert_eq!(buf.with_tail(5120).len(), 5120);
        assert!(buf.with_tail(5120)[5000..].iter().all(|&b| b == 0));
    }
}
