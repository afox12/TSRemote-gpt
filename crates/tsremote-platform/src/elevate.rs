//! Starting a program with administrator rights (UAC prompt).

use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::PCWSTR;

use crate::error::{PlatformError, Result};
use crate::session::quote_argument;
use crate::util::{OwnedHandle, to_wide};

/// Win32 error reported when the user answers "No" to the UAC prompt.
const ERROR_CANCELLED: u32 = 1223;

/// How an elevated run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevatedOutcome {
    /// The program ran and exited with this code.
    Exited(u32),
    /// The user declined the UAC prompt; nothing was started.
    Declined,
}

/// Result of asking Windows to start a long-running administrator process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationLaunch {
    /// The user approved Windows' UAC prompt and this process was started.
    /// A started process may still fail during its own initialisation.
    Started(u32),
    /// The user declined; no elevated child was started.
    Declined,
}

/// Starts this executable with administrator rights after the local user
/// confirms Windows' UAC prompt. Does not wait for the child to exit.
///
/// This is only for an explicit local action. Remote input must never invoke
/// it automatically. The call blocks while the prompt is open, so run it on
/// a worker thread. It neither installs a service nor changes firewall rules.
pub fn spawn_elevated(args: &[String]) -> Result<ElevationLaunch> {
    let exe = std::env::current_exe().map_err(PlatformError::io("current executable"))?;
    let Some(process) = launch_elevated(&exe, args)? else {
        return Ok(ElevationLaunch::Declined);
    };
    // SAFETY: ShellExecuteExW returned a live process handle.
    let pid = unsafe { GetProcessId(process.raw()) };
    if pid == 0 {
        return Err(PlatformError::Win32 {
            context: "GetProcessId(elevated process)",
            source: windows::core::Error::from_thread(),
        });
    }
    Ok(ElevationLaunch::Started(pid))
}

/// Runs `exe` with `args` as administrator and waits for it to finish.
///
/// Windows shows the UAC prompt; the user decides. The function blocks for
/// as long as the prompt is open and the program runs, so call it from a
/// worker thread, not from a UI thread.
pub fn run_elevated(exe: &Path, args: &[String], timeout: Duration) -> Result<ElevatedOutcome> {
    let Some(process) = launch_elevated(exe, args)? else {
        return Ok(ElevatedOutcome::Declined);
    };
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: `process` is a valid process handle for the duration of the calls.
    let wait = unsafe { WaitForSingleObject(process.raw(), millis) };
    if wait == WAIT_TIMEOUT {
        return Err(PlatformError::Timeout(format!(
            "{} did not finish within {} s",
            exe.display(),
            timeout.as_secs()
        )));
    }
    if wait != WAIT_OBJECT_0 {
        return Err(PlatformError::Win32 {
            context: "WaitForSingleObject",
            source: windows::core::Error::from_thread(),
        });
    }
    let mut code = 0u32;
    // SAFETY: the handle is valid and the out pointer is valid.
    unsafe { GetExitCodeProcess(process.raw(), &mut code) }
        .map_err(PlatformError::win32("GetExitCodeProcess"))?;
    Ok(ElevatedOutcome::Exited(code))
}

/// Shared `runas` launch. `None` means the UAC request was declined.
fn launch_elevated(exe: &Path, args: &[String]) -> Result<Option<OwnedHandle>> {
    if !exe.is_absolute() {
        return Err(PlatformError::InvalidArgument(format!(
            "{} is not an absolute path",
            exe.display()
        )));
    }
    let verb = to_wide("runas")?;
    let file = to_wide(exe)?;
    let parameters = to_wide(
        args.iter()
            .map(|a| quote_argument(a))
            .collect::<Vec<_>>()
            .join(" "),
    )?;
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` is fully initialised and every string it points to is
    // NUL-terminated and alive until the call returns.
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        // HRESULT_FROM_WIN32(ERROR_CANCELLED)
        if e.code().0 as u32 == 0x8007_0000 | ERROR_CANCELLED {
            return Ok(None);
        }
        return Err(PlatformError::Win32 {
            context: "ShellExecuteExW(runas)",
            source: e,
        });
    }
    if info.hProcess.is_invalid() || info.hProcess.0.is_null() {
        return Err(PlatformError::InvalidArgument(
            "Windows started the program but returned no process handle".to_owned(),
        ));
    }
    Ok(Some(OwnedHandle(info.hProcess)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_are_refused_before_any_prompt() {
        let result = run_elevated(Path::new("tsremote.exe"), &[], Duration::from_secs(1));
        assert!(matches!(result, Err(PlatformError::InvalidArgument(_))));
    }

    #[test]
    fn invalid_arguments_are_refused_before_any_prompt() {
        let result = run_elevated(
            Path::new(r"C:\TSRemote\tsremote.exe"),
            &[format!("bad{}argument", char::from(0))],
            Duration::from_secs(1),
        );
        assert!(matches!(result, Err(PlatformError::InvalidArgument(_))));
    }
}
