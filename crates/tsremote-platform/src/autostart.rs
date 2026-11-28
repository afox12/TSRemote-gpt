//! Per-user sign-in startup. Nothing is written until the user enables it.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::core::{PCWSTR, w};

use crate::{PlatformError, Result};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE_NAME: PCWSTR = w!("TSRemote");

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: this key was opened by this module and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn command(exe: &Path) -> Result<Vec<u16>> {
    if !exe.is_absolute() {
        return Err(PlatformError::InvalidArgument(
            "startup executable must have an absolute path".to_owned(),
        ));
    }
    let path: Vec<u16> = exe.as_os_str().encode_wide().collect();
    if path.iter().any(|unit| matches!(*unit, 0 | 0x22)) {
        return Err(PlatformError::InvalidArgument(
            "startup executable contains a NUL or quote".to_owned(),
        ));
    }
    let mut value = vec![0x22];
    value.extend(path);
    value.extend("\" --background".encode_utf16());
    // The Windows Run value has a documented 260-character command limit.
    if value.len() > 260 {
        return Err(PlatformError::InvalidArgument(
            "startup command exceeds Windows' 260-character limit; move TSRemote to a shorter path"
                .to_owned(),
        ));
    }
    value.push(0);
    Ok(value)
}

/// Whether this copy of TSRemote is configured to start hidden after sign-in.
pub fn get() -> Result<bool> {
    let exe = std::env::current_exe().map_err(PlatformError::io("locate startup executable"))?;
    let expected = command(&exe)?;
    let mut key = HKEY::default();
    // SAFETY: constant terminated strings and a live output handle are supplied.
    let opened =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_QUERY_VALUE, &mut key) };
    if opened == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    opened
        .ok()
        .map_err(PlatformError::win32("open sign-in startup settings"))?;
    let key = Key(key);
    let mut kind = REG_VALUE_TYPE::default();
    let mut size = 0;
    // SAFETY: the first query only obtains the value type and byte count.
    let queried = unsafe {
        RegQueryValueExW(
            key.0,
            VALUE_NAME,
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
    };
    if queried == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    queried
        .ok()
        .map_err(PlatformError::win32("read sign-in startup settings"))?;
    if kind != REG_SZ || size == 0 || size > 8192 || size % 2 != 0 {
        return Ok(false);
    }
    let mut bytes = vec![0_u8; size as usize];
    // SAFETY: the allocated byte buffer is at least the requested size, and
    // all scalar output pointers remain valid throughout the call.
    unsafe {
        RegQueryValueExW(
            key.0,
            VALUE_NAME,
            None,
            Some(&mut kind),
            Some(bytes.as_mut_ptr()),
            Some(&mut size),
        )
    }
    .ok()
    .map_err(PlatformError::win32("read sign-in startup command"))?;
    bytes.truncate(size as usize);
    let (units, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Ok(false);
    }
    let actual: Vec<u16> = units
        .iter()
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
        .collect();
    Ok(kind == REG_SZ && actual == expected)
}

/// Enable/disable startup for the current Windows user. Does not need UAC.
pub fn set(enabled: bool) -> Result<()> {
    let mut key = HKEY::default();
    if enabled {
        let exe =
            std::env::current_exe().map_err(PlatformError::io("locate startup executable"))?;
        let wide = command(&exe)?;
        let bytes: Vec<u8> = wide.into_iter().flat_map(u16::to_le_bytes).collect();
        // SAFETY: the current-user Run path is terminated and all output
        // pointers are live. This never opens the machine-wide registry.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        }
        .ok()
        .map_err(PlatformError::win32("open sign-in startup settings"))?;
        let key = Key(key);
        // SAFETY: bytes contain a terminated UTF-16 REG_SZ and remain live.
        unsafe { RegSetValueExW(key.0, VALUE_NAME, None, REG_SZ, Some(&bytes)) }
            .ok()
            .map_err(PlatformError::win32("enable sign-in startup"))
    } else {
        // SAFETY: only the current-user Run path and TSRemote's own value
        // are accessed. Missing values already satisfy the requested state.
        let opened =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE, &mut key) };
        if opened == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        opened
            .ok()
            .map_err(PlatformError::win32("open sign-in startup settings"))?;
        let key = Key(key);
        // SAFETY: this deletes the single owned value, never the Run key.
        let deleted = unsafe { RegDeleteValueW(key.0, VALUE_NAME) };
        if deleted == ERROR_SUCCESS || deleted == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            deleted
                .ok()
                .map_err(PlatformError::win32("disable sign-in startup"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_quotes_the_entire_executable_and_uses_hidden_mode() {
        let value = command(Path::new(r"C:\Program Files\TSRemote\tsremote.exe")).unwrap();
        assert_eq!(
            String::from_utf16(&value[..value.len() - 1]).unwrap(),
            r#""C:\Program Files\TSRemote\tsremote.exe" --background"#
        );
        assert_eq!(value.last(), Some(&0));
    }

    #[test]
    fn startup_preserves_unicode_and_rejects_ambiguous_commands() {
        let value = command(Path::new(r"C:\远程软件\tsremote.exe")).unwrap();
        assert_eq!(
            String::from_utf16(&value[..value.len() - 1]).unwrap(),
            r#""C:\远程软件\tsremote.exe" --background"#
        );
        assert!(command(Path::new("tsremote.exe")).is_err());
        assert!(command(Path::new(r#"C:\bad"file.exe"#)).is_err());
        assert!(command(Path::new(&format!("{}\0.exe", r"C:\bad"))).is_err());
        assert!(command(Path::new(&format!(r"C:\{}\tsremote.exe", "a".repeat(260)))).is_err());
    }
}
