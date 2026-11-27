//! Desktop metrics of the session the calling process runs in.
//!
//! The desktop agent uses these to prove that it really has access to the
//! interactive desktop, which a service in session 0 does not.

use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CMONITORS, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_REMOTESESSION,
};

/// Geometry of the desktop of the current session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DesktopInfo {
    /// Size of the primary monitor in pixels.
    pub primary_width: u32,
    pub primary_height: u32,
    /// Bounding box of all monitors.
    pub virtual_width: u32,
    pub virtual_height: u32,
    pub monitor_count: u32,
    /// The session is a Remote Desktop (RDP) session.
    pub remote_session: bool,
}

fn metric(index: windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX) -> u32 {
    // SAFETY: GetSystemMetrics has no preconditions.
    unsafe { GetSystemMetrics(index) }.max(0) as u32
}

/// Reads the desktop geometry. All values are zero when the process has no
/// access to a desktop.
pub fn desktop_info() -> DesktopInfo {
    DesktopInfo {
        primary_width: metric(SM_CXSCREEN),
        primary_height: metric(SM_CYSCREEN),
        virtual_width: metric(SM_CXVIRTUALSCREEN),
        virtual_height: metric(SM_CYVIRTUALSCREEN),
        monitor_count: metric(SM_CMONITORS),
        remote_session: metric(SM_REMOTESESSION) != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_are_consistent() {
        let info = desktop_info();
        // Headless CI sessions still report a (virtual) display; the checks
        // only assert internal consistency.
        if info.monitor_count > 0 {
            assert!(
                info.primary_width > 0 && info.primary_height > 0,
                "{info:?}"
            );
            assert!(info.virtual_width >= info.primary_width, "{info:?}");
            assert!(info.virtual_height >= info.primary_height, "{info:?}");
        }
    }
}
