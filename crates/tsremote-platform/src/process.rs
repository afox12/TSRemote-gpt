//! Process queries.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::TOKEN_QUERY;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

use crate::error::{PlatformError, Result};
use crate::security::{TokenInfo, query_token};
use crate::util::OwnedHandle;

/// Identifier of the current process.
pub fn current_process_id() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetCurrentProcessId() }
}

/// Terminal Services session a process runs in.
pub fn process_session_id(pid: u32) -> Result<u32> {
    let mut session = 0u32;
    // SAFETY: the out pointer is valid.
    unsafe { ProcessIdToSessionId(pid, &mut session) }
        .map_err(PlatformError::win32("ProcessIdToSessionId"))?;
    Ok(session)
}

/// Session of the current process (0 for services).
pub fn current_session_id() -> Result<u32> {
    process_session_id(current_process_id())
}

fn open_for_query(pid: u32) -> Result<OwnedHandle> {
    // SAFETY: no pointer arguments; the returned handle is owned by the wrapper.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(PlatformError::win32("OpenProcess"))?;
    Ok(OwnedHandle(handle))
}

/// Full path of the executable of a process.
pub fn process_image_path(pid: u32) -> Result<PathBuf> {
    let process = open_for_query(pid)?;
    let mut buffer = vec![0u16; 32_768];
    let mut len = buffer.len() as u32;
    // SAFETY: `buffer` holds `len` UTF-16 units; `len` is updated to the
    // number of units written (without the terminator).
    unsafe {
        QueryFullProcessImageNameW(
            process.raw(),
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    }
    .map_err(PlatformError::win32("QueryFullProcessImageNameW"))?;
    buffer.truncate(len as usize);
    Ok(PathBuf::from(String::from_utf16_lossy(&buffer)))
}

/// Token facts (user, session, elevation) of a process.
///
/// A process id can be reused after its process exits, so this must not be
/// the only identity check for a pipe client; see `pipe::client_identity`,
/// which reads the token of the connection itself.
pub fn process_token_info(pid: u32) -> Result<TokenInfo> {
    let process = open_for_query(pid)?;
    let mut token = HANDLE::default();
    // SAFETY: `process` is a valid handle with query access.
    unsafe { OpenProcessToken(process.raw(), TOKEN_QUERY, &mut token) }
        .map_err(PlatformError::win32("OpenProcessToken"))?;
    let token = OwnedHandle(token);
    query_token(token.raw())
}

/// Whether two paths name the same existing file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::current_token_info;

    #[test]
    fn current_process_facts() {
        let pid = current_process_id();
        assert_eq!(pid, std::process::id());
        let image = process_image_path(pid).unwrap();
        assert!(
            same_file(&image, &std::env::current_exe().unwrap()),
            "{image:?}"
        );
        assert_eq!(
            process_token_info(pid).unwrap(),
            current_token_info().unwrap()
        );
        assert_eq!(
            current_session_id().unwrap(),
            current_token_info().unwrap().session_id
        );
    }

    #[test]
    fn unknown_process_is_an_error() {
        // Process ids are multiples of four; this one cannot exist.
        assert!(process_image_path(0xFFFF_FFF3).is_err());
        assert!(process_token_info(0xFFFF_FFF3).is_err());
    }

    #[test]
    fn same_file_comparison() {
        let exe = std::env::current_exe().unwrap();
        let upper = PathBuf::from(exe.display().to_string().to_uppercase());
        assert!(same_file(&exe, &upper));
        assert!(!same_file(&exe, &exe.with_extension("does-not-exist")));
        assert!(!same_file(&exe, &std::env::temp_dir()));
    }
}
