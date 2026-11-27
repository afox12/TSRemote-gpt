//! Small helpers shared by the platform modules.

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};

use crate::error::{PlatformError, Result};

/// Converts a string to a NUL-terminated UTF-16 buffer.
///
/// Fails when the input contains a NUL character, because Windows would
/// silently truncate the string there.
pub(crate) fn to_wide(value: impl AsRef<OsStr>) -> Result<Vec<u16>> {
    let value = value.as_ref();
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(PlatformError::InvalidArgument(format!(
            "{value:?} contains a NUL character"
        )));
    }
    wide.push(0);
    Ok(wide)
}

/// A kernel handle that is closed when dropped.
pub(crate) struct OwnedHandle(pub(crate) HANDLE);

impl OwnedHandle {
    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: the handle is owned by this value and closed only once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

// SAFETY: a kernel handle may be used and closed from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: the wrapper only hands out the raw handle value; the Win32 calls
// made with it are thread-safe.
unsafe impl Sync for OwnedHandle {}

/// Memory allocated by Windows with `LocalAlloc`, freed when dropped.
pub(crate) struct LocalMem(pub(crate) *mut c_void);

impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a Win32 function documented to
            // return memory that must be released with `LocalFree`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_strings_are_nul_terminated() {
        assert_eq!(to_wide("ab").unwrap(), vec![b'a' as u16, b'b' as u16, 0]);
        assert_eq!(to_wide("").unwrap(), vec![0]);
    }

    #[test]
    fn embedded_nul_is_rejected() {
        assert!(to_wide("a\0b").is_err());
    }
}
