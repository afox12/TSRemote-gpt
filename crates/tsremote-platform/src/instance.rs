//! Process-wide instance claims and serialized local startup operations.

use std::marker::PhantomData;
use std::rc::Rc;
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CreateMutexExW, MUTEX_MODIFY_STATE, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::security::SecurityDescriptor;
use crate::util::{OwnedHandle, to_wide};
use crate::{PlatformError, Result};

fn create(name: &str, sddl: &str, writable: bool) -> Result<(OwnedHandle, bool)> {
    let name = to_wide(name)?;
    let descriptor = SecurityDescriptor::from_sddl(sddl)?;
    let attributes = descriptor.attributes();
    let rights = if writable {
        SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE
    } else {
        SYNCHRONIZATION_SYNCHRONIZE
    };
    // SAFETY: the terminated name and descriptor remain valid across creation;
    // no thread ownership is requested and the returned handle is owned.
    let handle = unsafe { CreateMutexExW(Some(&attributes), PCWSTR(name.as_ptr()), 0, rights.0) }
        .map_err(PlatformError::win32("CreateMutexExW"))?;
    // SAFETY: queried immediately after successful creation, before another
    // Win32 operation can replace ERROR_ALREADY_EXISTS.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    Ok((OwnedHandle(handle), existed))
}

/// Keeps an instance name claimed until the final owned handle closes.
/// Unlike an owned mutex, this lease may move between async worker threads.
pub struct InstanceClaim {
    _handle: OwnedHandle,
}

impl InstanceClaim {
    /// `None` means another process already claims this name.
    pub fn try_acquire(name: &str, sddl: &str) -> Result<Option<Self>> {
        let (handle, existed) = create(name, sddl, false)?;
        Ok((!existed).then_some(Self { _handle: handle }))
    }
}

/// Serializes a synchronous operation across processes. Windows releases
/// ownership after a crash, so a stale file cannot block future launches.
/// Ownership belongs to the creating thread; the guard cannot move or share.
pub struct OperationGuard {
    handle: OwnedHandle,
    _thread: PhantomData<Rc<()>>,
}

impl OperationGuard {
    pub fn acquire(name: &str, sddl: &str, timeout: Duration) -> Result<Self> {
        let (handle, _) = create(name, sddl, true)?;
        let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the owned mutex handle remains valid for this bounded wait.
        match unsafe { WaitForSingleObject(handle.raw(), millis) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self {
                handle,
                _thread: PhantomData,
            }),
            WAIT_TIMEOUT => Err(PlatformError::Timeout(format!(
                "另一 TS Remote 窗口正在准备后台，请等待它完成后重试（{name}）"
            ))),
            _ => Err(PlatformError::Win32 {
                context: "WaitForSingleObject(startup operation)",
                source: windows::core::Error::from_thread(),
            }),
        }
    }
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        // SAFETY: only a successful wait constructs this non-Send guard, so
        // Drop runs on the thread that owns this mutex.
        let _ = unsafe { ReleaseMutex(self.handle.raw()) };
    }
}

/// One main window/tray per account and Windows session. Repeated launches
/// signal this auto-reset event instead of leaving another hidden GUI alive.
pub struct WindowActivation {
    handle: OwnedHandle,
}

impl WindowActivation {
    pub fn claim(name: &str, sddl: &str, show_existing: bool) -> Result<Option<Self>> {
        use windows::Win32::System::Threading::{
            CREATE_EVENT, CreateEventExW, EVENT_MODIFY_STATE, SetEvent,
        };
        let name = to_wide(name)?;
        let descriptor = SecurityDescriptor::from_sddl(sddl)?;
        let attributes = descriptor.attributes();
        // SAFETY: owned event handle, valid descriptor and terminated name.
        let handle = unsafe {
            CreateEventExW(
                Some(&attributes),
                PCWSTR(name.as_ptr()),
                CREATE_EVENT(0),
                (SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE).0,
            )
        }
        .map_err(PlatformError::win32("CreateEventExW(main window)"))?;
        // SAFETY: GetLastError is checked immediately after CreateEventExW.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let handle = OwnedHandle(handle);
        if existed {
            if show_existing {
                // SAFETY: valid event opened with EVENT_MODIFY_STATE.
                unsafe { SetEvent(handle.raw()) }
                    .map_err(PlatformError::win32("SetEvent(main window)"))?;
            }
            return Ok(None);
        }
        Ok(Some(Self { handle }))
    }

    pub fn take_show_request(&self) -> bool {
        // SAFETY: valid owned auto-reset event, nonblocking poll.
        (unsafe { WaitForSingleObject(self.handle.raw(), 0) }) == WAIT_OBJECT_0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor() -> String {
        let sid = crate::security::current_user_sid().unwrap();
        format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})")
    }

    #[test]
    fn an_instance_is_available_only_after_its_owner_releases_it() {
        let name = format!(r"Local\tsremote-claim-test-{}", std::process::id());
        let descriptor = descriptor();
        let first = InstanceClaim::try_acquire(&name, &descriptor)
            .unwrap()
            .unwrap();
        assert!(
            InstanceClaim::try_acquire(&name, &descriptor)
                .unwrap()
                .is_none()
        );
        drop(first);
        assert!(
            InstanceClaim::try_acquire(&name, &descriptor)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn repeated_main_window_launches_signal_one_existing_owner() {
        let name = format!(r"Local\tsremote-window-test-{}", std::process::id());
        let descriptor = descriptor();
        let first = WindowActivation::claim(&name, &descriptor, true)
            .unwrap()
            .unwrap();
        assert!(!first.take_show_request());
        assert!(
            WindowActivation::claim(&name, &descriptor, false)
                .unwrap()
                .is_none()
        );
        assert!(
            !first.take_show_request(),
            "background startup must remain silent"
        );
        assert!(
            WindowActivation::claim(&name, &descriptor, true)
                .unwrap()
                .is_none()
        );
        assert!(first.take_show_request());
        assert!(!first.take_show_request(), "activation should auto-reset");
        drop(first);
        assert!(
            WindowActivation::claim(&name, &descriptor, true)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn startup_operations_wait_for_the_other_thread_and_can_time_out() {
        let name = format!(r"Local\tsremote-operation-test-{}", std::process::id());
        let descriptor = descriptor();
        let first = OperationGuard::acquire(&name, &descriptor, Duration::ZERO).unwrap();
        let (name2, descriptor2) = (name.clone(), descriptor.clone());
        std::thread::spawn(move || {
            assert!(matches!(
                OperationGuard::acquire(&name2, &descriptor2, Duration::from_millis(20)),
                Err(PlatformError::Timeout(_))
            ));
        })
        .join()
        .unwrap();
        drop(first);
        std::thread::spawn(move || {
            assert!(OperationGuard::acquire(&name, &descriptor, Duration::ZERO).is_ok());
        })
        .join()
        .unwrap();
    }
}
