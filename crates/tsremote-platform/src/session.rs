//! Interactive sessions and starting a process inside one.
//!
//! Services run in session 0, which is isolated from every desktop. To show
//! or capture anything, the service starts a helper (the desktop agent) in
//! the session of the logged-on user. The installed service starts a SYSTEM
//! desktop helper there to capture and control the UAC secure desktop.

use std::ffi::c_void;
use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, ImpersonateLoggedOnUser, LookupPrivilegeValueW,
    RevertToSelf, SE_PRIVILEGE_ENABLED, SE_TCB_NAME, SecurityImpersonation, SetTokenInformation,
    TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DUPLICATE, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenPrimary, TokenSessionId,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTSFreeMemory, WTSGetActiveConsoleSessionId,
    WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetCurrentProcess,
    GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess,
    WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use crate::error::{PlatformError, Result};
use crate::security::{TokenInfo, query_token};
use crate::util::{OwnedHandle, to_wide};

/// Value returned by `WTSGetActiveConsoleSessionId` when no session is
/// attached to the physical console.
const NO_SESSION: u32 = 0xFFFF_FFFF;

/// Session attached to the physical console, if any.
pub fn active_console_session() -> Option<u32> {
    // SAFETY: no preconditions.
    let id = unsafe { WTSGetActiveConsoleSessionId() };
    (id != NO_SESSION).then_some(id)
}

/// Name of the user logged on to `session_id`; `None` when nobody is.
pub fn session_user_name(session_id: u32) -> Result<Option<String>> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: the out pointers are valid; on success `buffer` must be
    // released with `WTSFreeMemory`.
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSUserName,
            &mut buffer,
            &mut bytes,
        )
    }
    .map_err(PlatformError::win32("WTSQuerySessionInformationW"))?;
    if buffer.is_null() {
        return Ok(None);
    }
    // SAFETY: on success the buffer is a NUL-terminated string.
    let name = unsafe { buffer.to_string() };
    // SAFETY: the buffer was allocated by the WTS API above.
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    let name =
        name.map_err(|e| PlatformError::InvalidArgument(format!("user name is not UTF-16: {e}")))?;
    Ok((!name.is_empty()).then_some(name))
}

/// Primary token of the user logged on to a session.
///
/// Obtaining it requires the `SeTcbPrivilege`, which only LocalSystem holds.
pub struct SessionUserToken {
    handle: OwnedHandle,
    session_id: u32,
}

impl SessionUserToken {
    /// Queries the token of the user of `session_id`.
    pub fn query(session_id: u32) -> Result<Self> {
        let mut token = HANDLE::default();
        // SAFETY: the out pointer is valid; the handle is owned by the wrapper.
        unsafe { WTSQueryUserToken(session_id, &mut token) }
            .map_err(PlatformError::win32("WTSQueryUserToken"))?;
        Ok(Self {
            handle: OwnedHandle(token),
            session_id,
        })
    }

    /// Duplicates the installed service's own SYSTEM token into an active
    /// interactive session. This never obtains a token from another process.
    /// Only the already-installed LocalSystem service may call it.
    pub fn system_for_session(session_id: u32) -> Result<Self> {
        let info = crate::security::current_token_info()?;
        validate_system_source(&info, session_id)?;
        let mut raw = HANDLE::default();
        // SAFETY: current process and a live owned output handle.
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ADJUST_PRIVILEGES,
                &mut raw,
            )
        }
        .map_err(PlatformError::win32("OpenProcessToken(SYSTEM helper)"))?;
        let source = OwnedHandle(raw);
        let mut privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        // SAFETY: local privilege lookup and correctly sized privilege structure.
        unsafe { LookupPrivilegeValueW(None, SE_TCB_NAME, &mut privileges.Privileges[0].Luid) }
            .map_err(PlatformError::win32(
                "LookupPrivilegeValueW(SeTcbPrivilege)",
            ))?;
        privileges.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        // SAFETY: the source is our own token, never a client impersonation token.
        unsafe { AdjustTokenPrivileges(source.raw(), false, Some(&privileges), 0, None, None) }
            .map_err(PlatformError::win32(
                "AdjustTokenPrivileges(SeTcbPrivilege)",
            ))?;
        let mut duplicate = HANDLE::default();
        // SAFETY: Windows creates an owned primary token with only required rights.
        unsafe {
            DuplicateTokenEx(
                source.raw(),
                TOKEN_QUERY
                    | TOKEN_DUPLICATE
                    | TOKEN_ASSIGN_PRIMARY
                    | TOKEN_ADJUST_SESSIONID
                    | TOKEN_ADJUST_DEFAULT,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut duplicate,
            )
        }
        .map_err(PlatformError::win32("DuplicateTokenEx(SYSTEM helper)"))?;
        let handle = OwnedHandle(duplicate);
        // SAFETY: TokenSessionId requires one u32; the new token is private.
        unsafe {
            SetTokenInformation(
                handle.raw(),
                TokenSessionId,
                (&raw const session_id).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        }
        .map_err(PlatformError::win32("SetTokenInformation(TokenSessionId)"))?;
        let token = Self { handle, session_id };
        let actual = token.info()?;
        if !actual.is_system() || actual.session_id != session_id {
            return Err(PlatformError::AccessDenied(
                "SYSTEM desktop token has an unexpected identity or session".into(),
            ));
        }
        Ok(token)
    }

    /// Synchronous user-scoped file operation. Reverts before returning,
    /// including unwinding, so SYSTEM desktop control cannot elevate file writes.
    pub fn with_impersonation<T>(&self, operation: impl FnOnce() -> T) -> Result<T> {
        // SAFETY: token belongs to the active session user and remains alive.
        unsafe { ImpersonateLoggedOnUser(self.handle.raw()) }
            .map_err(PlatformError::win32("ImpersonateLoggedOnUser"))?;
        let _guard = RevertUser;
        Ok(operation())
    }

    /// Resolves the Downloads known folder using this user token, even
    /// when the desktop helper itself is SYSTEM.
    pub fn downloads_dir(&self) -> Option<std::path::PathBuf> {
        crate::shell::downloads_dir_with_token(Some(self.handle.raw()))
    }

    pub fn session_id(&self) -> u32 {
        self.session_id
    }

    /// User, session and elevation of the token.
    pub fn info(&self) -> Result<TokenInfo> {
        query_token(self.handle.raw())
    }
}

fn validate_system_source(source: &TokenInfo, session_id: u32) -> Result<()> {
    if !source.is_system() || source.session_id != 0 || session_id == 0 || session_id == NO_SESSION
    {
        return Err(PlatformError::AccessDenied(
            "only the installed LocalSystem service may start a secure-desktop helper in an interactive session".to_owned(),
        ));
    }
    Ok(())
}

struct RevertUser;
impl Drop for RevertUser {
    fn drop(&mut self) {
        // SAFETY: paired with ImpersonateLoggedOnUser on this same thread.
        if unsafe { RevertToSelf() }.is_err() {
            std::process::abort();
        }
    }
}

/// Environment block created for a user token.
struct EnvironmentBlock(*mut c_void);

impl EnvironmentBlock {
    fn for_token(token: HANDLE) -> Result<Self> {
        let mut block: *mut c_void = std::ptr::null_mut();
        // SAFETY: the out pointer is valid; the block is released in `Drop`.
        unsafe { CreateEnvironmentBlock(&mut block, Some(token), false) }
            .map_err(PlatformError::win32("CreateEnvironmentBlock"))?;
        Ok(Self(block))
    }
}

impl Drop for EnvironmentBlock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the block came from `CreateEnvironmentBlock`.
            let _ = unsafe { DestroyEnvironmentBlock(self.0) };
        }
    }
}

/// Quotes one argument following the rules of `CommandLineToArgvW`.
pub fn quote_argument(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
                continue;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(ch);
                continue;
            }
        }
    }
    // Backslashes before the closing quote must be doubled.
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Builds a command line from an executable and its arguments.
pub fn build_command_line(exe: &Path, args: &[String]) -> String {
    let mut line = quote_argument(&exe.display().to_string());
    for arg in args {
        line.push(' ');
        line.push_str(&quote_argument(arg));
    }
    line
}

/// A process started by [`spawn_as_user`].
pub struct ChildProcess {
    handle: OwnedHandle,
    process_id: u32,
}

impl ChildProcess {
    pub fn process_id(&self) -> u32 {
        self.process_id
    }

    /// Exit code, or `None` while the process is running.
    pub fn try_exit_code(&self) -> Result<Option<u32>> {
        // SAFETY: the handle is valid for the lifetime of `self`.
        let wait = unsafe { WaitForSingleObject(self.handle.raw(), 0) };
        if wait == WAIT_TIMEOUT {
            return Ok(None);
        }
        if wait != WAIT_OBJECT_0 {
            return Err(PlatformError::Win32 {
                context: "WaitForSingleObject",
                source: windows::core::Error::from_thread(),
            });
        }
        let mut code = 0u32;
        // SAFETY: the handle is valid and the out pointer is valid.
        unsafe { GetExitCodeProcess(self.handle.raw(), &mut code) }
            .map_err(PlatformError::win32("GetExitCodeProcess"))?;
        Ok(Some(code))
    }

    /// Whether the process is still running. Errors count as "not running".
    pub fn is_running(&self) -> bool {
        matches!(self.try_exit_code(), Ok(None))
    }

    /// Forcibly ends the process. Does nothing when it already exited.
    pub fn terminate(&self) -> Result<()> {
        if !self.is_running() {
            return Ok(());
        }
        // SAFETY: the handle is valid for the lifetime of `self`.
        match unsafe { TerminateProcess(self.handle.raw(), 1) } {
            Ok(()) => Ok(()),
            // The process may have exited between the check and the call.
            Err(_) if !self.is_running() => Ok(()),
            Err(e) => Err(PlatformError::Win32 {
                context: "TerminateProcess",
                source: e,
            }),
        }
    }

    /// Waits until the process exits; `None` when `timeout` elapses first.
    pub async fn wait(&self, timeout: Duration) -> Result<Option<u32>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(code) = self.try_exit_code()? {
                return Ok(Some(code));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Starts `exe` with the given arguments as the user owning `token`, on that
/// user's interactive desktop, with that user's environment.
///
/// The process does not inherit handles and gets no console window.
pub fn spawn_as_user(
    token: &SessionUserToken,
    exe: &Path,
    args: &[String],
) -> Result<ChildProcess> {
    if !exe.is_absolute() {
        return Err(PlatformError::InvalidArgument(format!(
            "{} is not an absolute path",
            exe.display()
        )));
    }
    let application = to_wide(exe)?;
    let mut command_line = to_wide(build_command_line(exe, args))?;
    let mut desktop = to_wide(r"winsta0\default")?;
    let working_dir = match exe.parent() {
        Some(dir) => to_wide(dir)?,
        None => to_wide(".")?,
    };
    let environment = EnvironmentBlock::for_token(token.handle.raw())?;

    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: every pointer refers to a live, NUL-terminated buffer; the
    // command line buffer is mutable as the API requires; `info` receives
    // two handles that are wrapped immediately below.
    unsafe {
        CreateProcessAsUserW(
            Some(token.handle.raw()),
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            Some(environment.0.cast_const()),
            PCWSTR(working_dir.as_ptr()),
            &startup,
            &mut info,
        )
    }
    .map_err(PlatformError::win32("CreateProcessAsUserW"))?;
    drop(OwnedHandle(info.hThread));
    Ok(ChildProcess {
        handle: OwnedHandle(info.hProcess),
        process_id: info.dwProcessId,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_quoting_follows_windows_rules() {
        assert_eq!(quote_argument("plain"), "plain");
        assert_eq!(quote_argument(""), "\"\"");
        assert_eq!(quote_argument("two words"), "\"two words\"");
        assert_eq!(
            quote_argument(r"C:\Program Files\x"),
            r#""C:\Program Files\x""#
        );
        // A trailing backslash inside quotes must be doubled.
        assert_eq!(
            quote_argument(r"C:\dir with space\"),
            r#""C:\dir with space\\""#
        );
        assert_eq!(quote_argument(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_argument(r#"a\"b"#), r#""a\\\"b""#);
        // Backslashes without quotes or spaces need no quoting at all.
        assert_eq!(quote_argument(r"C:\a\b"), r"C:\a\b");
    }

    #[test]
    fn command_line_assembly() {
        let line = build_command_line(
            Path::new(r"C:\Program Files\TS Remote\tsremote.exe"),
            &[
                "agent".to_owned(),
                "--instance".to_owned(),
                "dev 1".to_owned(),
            ],
        );
        assert_eq!(
            line,
            r#""C:\Program Files\TS Remote\tsremote.exe" agent --instance "dev 1""#
        );
    }

    #[test]
    fn session_queries_do_not_fail_for_the_current_session() {
        let session = crate::process::current_session_id().unwrap();
        // The name can be absent (services) but the query itself must work.
        let _ = session_user_name(session).unwrap();
        // The console session may legitimately be absent (headless hosts).
        let _ = active_console_session();
    }

    #[test]
    fn user_token_needs_system_privileges() {
        let session = crate::process::current_session_id().unwrap();
        match SessionUserToken::query(session) {
            // Only LocalSystem may do this.
            Ok(token) => {
                assert!(crate::security::current_token_info().unwrap().is_system());
                assert_eq!(token.session_id(), session);
            }
            Err(e) => assert!(e.is_access_denied(), "{e:?}"),
        }
    }

    #[test]
    fn secure_desktop_token_requires_the_installed_system_service() {
        let source = TokenInfo {
            user_sid: crate::security::SID_LOCAL_SYSTEM.to_owned(),
            session_id: 0,
            elevated: true,
        };
        assert!(validate_system_source(&source, 7).is_ok());
        assert!(validate_system_source(&source, 0).is_err());
        assert!(validate_system_source(&source, NO_SESSION).is_err());
        assert!(
            validate_system_source(
                &TokenInfo {
                    session_id: 7,
                    ..source.clone()
                },
                7
            )
            .is_err()
        );
        assert!(
            validate_system_source(
                &TokenInfo {
                    user_sid: "S-1-5-21-123-1001".into(),
                    ..source
                },
                7
            )
            .is_err()
        );
    }

    #[test]
    fn ordinary_process_cannot_create_a_system_desktop_token() {
        if !crate::security::current_token_info().unwrap().is_system() {
            assert!(matches!(
                SessionUserToken::system_for_session(7),
                Err(PlatformError::AccessDenied(_))
            ));
        }
    }
}
