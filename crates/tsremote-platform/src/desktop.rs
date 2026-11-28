//! Thread-local attachment to the active input desktop (Default or Winlogon).
//! This follows Windows' desktop selection; it never switches the visible
//! desktop or changes UAC policy. Use only on dedicated threads without windows.

use std::marker::PhantomData;
use std::rc::Rc;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetThreadDesktop,
    GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

use crate::{PlatformError, Result};

struct Desktop(HDESK);
impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: only owned OpenInputDesktop handles are stored here.
        let _ = unsafe { CloseDesktop(self.0) };
    }
}

fn name(desktop: HDESK) -> Result<String> {
    let mut needed = 0;
    // SAFETY: size query only, followed by an aligned UTF-16 buffer.
    let _ = unsafe {
        GetUserObjectInformationW(HANDLE(desktop.0), UOI_NAME, None, 0, Some(&mut needed))
    };
    if needed == 0 {
        return Err(PlatformError::Win32 {
            context: "GetUserObjectInformationW(UOI_NAME)",
            source: windows::core::Error::from_thread(),
        });
    }
    let mut buffer = vec![0u16; (needed as usize).div_ceil(2)];
    // SAFETY: buffer holds at least needed bytes and lives across the call.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            Some(&mut needed),
        )
    }
    .map_err(PlatformError::win32("GetUserObjectInformationW(UOI_NAME)"))?;
    let length = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Ok(String::from_utf16_lossy(&buffer[..length]))
}

fn open_input() -> Result<Desktop> {
    // SAFETY: opens the desktop selected by Windows without switching it.
    unsafe {
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            // Generic all maps to the complete desktop access mask. A
            // read/write-object-only handle attaches successfully but Windows
            // rejects SendInput with ERROR_ACCESS_DENIED on that handle.
            DESKTOP_ACCESS_FLAGS(0x1000_0000),
        )
    }
    .map(Desktop)
    .map_err(PlatformError::win32("OpenInputDesktop"))
}

/// Query without changing the calling thread's desktop. Clipboard syncing
/// is suspended when this is false or Windows refuses the query.
pub fn input_is_default() -> Result<bool> {
    Ok(name(open_input()?.0)?.eq_ignore_ascii_case("Default"))
}

/// Locks the interactive session containing this desktop agent. Windows
/// performs the normal lock transition; no credentials or policy are changed.
pub fn lock_workstation() -> Result<()> {
    // SAFETY: no pointer arguments; the agent lives in the interactive session.
    unsafe { windows::Win32::System::Shutdown::LockWorkStation() }
        .map_err(PlatformError::win32("LockWorkStation"))
}

/// This value must be created, used and dropped on one dedicated OS thread.
#[derive(Default)]
pub struct InputDesktop {
    original: Option<HDESK>,
    attached: Option<Desktop>,
    name: Option<String>,
    thread_affine: PhantomData<Rc<()>>,
}

impl InputDesktop {
    pub fn is_default(&self) -> bool {
        self.name
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case("Default"))
    }

    /// Inspect before dropping desktop-bound capture objects.
    pub fn has_changed(&self) -> Result<bool> {
        Ok(self.name.as_deref() != Some(name(open_input()?.0)?.as_str()))
    }

    /// Attach this thread to the current input desktop. Callers must drop
    /// desktop-bound GDI/capture resources before a change.
    pub fn attach_current(&mut self) -> Result<bool> {
        let target = open_input()?;
        let target_name = name(target.0)?;
        if self.name.as_deref() == Some(target_name.as_str()) {
            return Ok(false);
        }
        if self.original.is_none() {
            // SAFETY: borrowed thread desktop is never closed by this wrapper.
            self.original = Some(
                unsafe { GetThreadDesktop(GetCurrentThreadId()) }
                    .map_err(PlatformError::win32("GetThreadDesktop"))?,
            );
        }
        // SAFETY: dedicated thread has no windows or hooks. Old owned handle
        // stays live until the thread has successfully left that desktop.
        unsafe { SetThreadDesktop(target.0) }.map_err(PlatformError::win32("SetThreadDesktop"))?;
        self.attached = Some(target);
        self.name = Some(target_name);
        Ok(true)
    }
}

impl Drop for InputDesktop {
    fn drop(&mut self) {
        if let Some(original) = self.original {
            // SAFETY: borrowed original remains owned by Windows. If a
            // foreign window prevents restoration, do not close an assigned handle.
            if unsafe { SetThreadDesktop(original) }.is_err()
                && let Some(attached) = self.attached.take()
            {
                std::mem::forget(attached);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, DESKTOP_CREATEWINDOW, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS,
    };
    use windows::core::PCWSTR;

    #[test]
    fn attachment_leaves_a_private_desktop_and_restores_it_on_drop() {
        std::thread::spawn(|| {
            // A private desktop exercises a real SetThreadDesktop transition
            // without activating it or displaying a permission prompt.
            let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.unwrap();
            let title = crate::util::to_wide(format!(
                "tsremote-private-{}-{}",
                std::process::id(),
                unsafe { GetCurrentThreadId() }
            ))
            .unwrap();
            let private = Desktop(
                unsafe {
                    CreateDesktopW(
                        PCWSTR(title.as_ptr()),
                        PCWSTR::null(),
                        None,
                        DESKTOP_CONTROL_FLAGS(0),
                        DESKTOP_CREATEWINDOW.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0,
                        None,
                    )
                }
                .unwrap(),
            );
            unsafe { SetThreadDesktop(private.0) }.unwrap();
            let private_name = name(private.0).unwrap();
            let mut desktop = InputDesktop::default();
            desktop.attach_current().unwrap();
            assert_ne!(desktop.name.as_deref(), Some(private_name.as_str()));
            drop(desktop);
            let restored = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.unwrap();
            assert_eq!(name(restored).unwrap(), private_name);
            unsafe { SetThreadDesktop(original) }.unwrap();
        })
        .join()
        .unwrap();
    }

    #[test]
    fn dedicated_thread_attaches_without_switching_the_visible_desktop() {
        std::thread::spawn(|| {
            let before = input_is_default().unwrap();
            let mut desktop = InputDesktop::default();
            assert!(desktop.has_changed().unwrap());
            assert!(desktop.attach_current().unwrap());
            assert_eq!(desktop.is_default(), before);
            assert!(!desktop.has_changed().unwrap());
            assert!(!desktop.attach_current().unwrap());
            drop(desktop);
            assert_eq!(input_is_default().unwrap(), before);
        })
        .join()
        .unwrap();
    }
}
