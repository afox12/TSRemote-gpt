//! Console access for a program built for the Windows GUI subsystem.
//!
//! `tsremote.exe` is one file with several roles. It is built as a *window*
//! program so that double-clicking it opens the window without a console
//! flashing up. A window program starts without standard output, so when it
//! is used as a command line tool it has to attach itself to the console of
//! the program that started it.

use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_UNKNOWN,
    GetFileType, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows::core::PCWSTR;

use crate::util::to_wide;

/// Whether a standard handle is already usable (redirected to a file or a
/// pipe, or inherited from a console program).
fn is_usable(which: STD_HANDLE) -> bool {
    // SAFETY: GetStdHandle and GetFileType have no preconditions; an
    // invalid handle is reported through the return value.
    unsafe {
        match GetStdHandle(which) {
            Ok(handle) if !handle.is_invalid() && !handle.0.is_null() => {
                GetFileType(handle) != FILE_TYPE_UNKNOWN
            }
            _ => false,
        }
    }
}

fn open_console(name: &str, access: u32) -> Option<HANDLE> {
    let wide = to_wide(name).ok()?;
    // SAFETY: `wide` is NUL-terminated and outlives the call. The handle is
    // deliberately never closed: it becomes a standard handle of the process.
    unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()
}

/// Connects the standard streams to the console of the parent process, for
/// every stream that is not already redirected.
///
/// Returns `true` when a parent console was attached. Returns `false` when
/// there is none - for example after a double-click in Explorer - in which
/// case output is simply discarded.
///
/// Streams that the caller redirected (`tsremote status > file`, a pipe, a
/// test harness) are left untouched, so redirection keeps working.
pub fn attach_parent_console() -> bool {
    let streams = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE, STD_INPUT_HANDLE];
    let usable: Vec<bool> = streams.iter().map(|s| is_usable(*s)).collect();
    if usable.iter().all(|u| *u) {
        return false;
    }
    // SAFETY: no preconditions; fails when the parent has no console.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
        return false;
    }
    let write = GENERIC_READ.0 | GENERIC_WRITE.0;
    for (stream, usable) in streams.iter().zip(usable) {
        if usable {
            continue;
        }
        let handle = if *stream == STD_INPUT_HANDLE {
            open_console("CONIN$", write)
        } else {
            open_console("CONOUT$", write)
        };
        if let Some(handle) = handle {
            // SAFETY: `handle` is a valid console handle owned by the process.
            let _ = unsafe { SetStdHandle(*stream, handle) };
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirected_streams_are_left_alone() {
        // The test harness captures the output of tests, so the standard
        // streams are pipes here. Attaching must not replace them.
        let before = is_usable(STD_OUTPUT_HANDLE);
        let attached = attach_parent_console();
        assert_eq!(is_usable(STD_OUTPUT_HANDLE), before || attached);
        // Calling it again is harmless.
        let _ = attach_parent_console();
        println!("output still works after attach");
    }
}
