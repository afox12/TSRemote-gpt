//! Fallback for indirect displays which do not expose Desktop Duplication.

use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW,
    HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;

use super::{CaptureError, DisplayInfo, Frame, graphics};

pub(super) fn monitors() -> Result<Vec<(bool, DisplayInfo)>, CaptureError> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: EnumDisplayMonitors invokes this callback synchronously with
        // the mutable Vec pointer passed below; no callback runs concurrently.
        let monitors = unsafe { &mut *(data.0 as *mut Vec<(bool, DisplayInfo)>) };
        let mut native = MONITORINFOEXW::default();
        native.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: the extended structure starts with MONITORINFO and cbSize
        // tells Windows that szDevice is available after it.
        if !unsafe { GetMonitorInfoW(monitor, &mut native.monitorInfo) }.as_bool() {
            return BOOL(1);
        }
        let rect = native.monitorInfo.rcMonitor;
        let length = native.szDevice.iter().position(|c| *c == 0).unwrap_or(32);
        if rect.right > rect.left && rect.bottom > rect.top {
            monitors.push((
                native.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                DisplayInfo {
                    index: 0,
                    name: String::from_utf16_lossy(&native.szDevice[..length]),
                    left: rect.left,
                    top: rect.top,
                    width: (rect.right - rect.left) as u32,
                    height: (rect.bottom - rect.top) as u32,
                },
            ));
        }
        BOOL(1)
    }
    let mut monitors: Vec<(bool, DisplayInfo)> = Vec::new();
    // SAFETY: callback and Vec pointer remain valid until enumeration returns.
    if !unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM((&raw mut monitors) as isize),
        )
    }
    .as_bool()
    {
        return Err(graphics("EnumDisplayMonitors")(
            windows::core::Error::from_thread(),
        ));
    }
    Ok(monitors)
}

pub(super) struct Capture {
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut c_void,
    display: DisplayInfo,
    check_at: Instant,
}

impl Capture {
    pub(super) fn new(display: &DisplayInfo) -> Result<Self, CaptureError> {
        if display.width == 0
            || display.height == 0
            || display.width > 16384
            || display.height > 16384
        {
            return Err(CaptureError::Unavailable(
                "invalid indirect display geometry".into(),
            ));
        }
        // SAFETY: acquiring the current desktop DC and a compatible memory DC
        // requires no borrowed pointers; all acquired objects are released.
        let screen = unsafe { GetDC(None) };
        if screen.is_invalid() {
            return Err(CaptureError::Unavailable(
                "no desktop device context".into(),
            ));
        }
        let memory = unsafe { CreateCompatibleDC(Some(screen)) };
        if memory.is_invalid() {
            unsafe {
                ReleaseDC(None, screen);
            }
            return Err(CaptureError::Unavailable(
                "no capture device context".into(),
            ));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: display.width as i32,
                biHeight: -(display.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        // SAFETY: info is a valid top-down 32-bit DIB descriptor and pixels is
        // a live out pointer. The returned bitmap owns its pixel allocation.
        let bitmap = match unsafe {
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut pixels, None, 0)
        } {
            Ok(bitmap) => bitmap,
            Err(error) => {
                unsafe {
                    let _ = DeleteDC(memory);
                    ReleaseDC(None, screen);
                }
                return Err(graphics("CreateDIBSection")(error));
            }
        };
        // SAFETY: bitmap and memory DC are valid. The previous selected object
        // is restored before either object is destroyed.
        let previous = unsafe { SelectObject(memory, HGDIOBJ(bitmap.0)) };
        let capture = Self {
            screen,
            memory,
            bitmap,
            previous,
            pixels,
            display: display.clone(),
            check_at: Instant::now(),
        };
        if pixels.is_null() || previous.is_invalid() {
            return Err(CaptureError::Unavailable(
                "cannot select capture bitmap".into(),
            ));
        }
        Ok(capture)
    }

    pub(super) fn frame(&mut self, mut data: Vec<u8>) -> Result<Frame, CaptureError> {
        if self.check_at.elapsed() >= std::time::Duration::from_millis(250) {
            self.check_at = Instant::now();
            let current = monitors()?
                .into_iter()
                .map(|(_, info)| info)
                .find(|info| info.name.eq_ignore_ascii_case(&self.display.name));
            if current.as_ref().is_none_or(|info| {
                info.left != self.display.left
                    || info.top != self.display.top
                    || info.width != self.display.width
                    || info.height != self.display.height
            }) {
                return Err(CaptureError::Unavailable(
                    "indirect display geometry changed".into(),
                ));
            }
        }
        // SAFETY: the compatible DC owns a DIB of exactly these dimensions;
        // source coordinates are this monitor's real virtual-desktop bounds.
        unsafe {
            BitBlt(
                self.memory,
                0,
                0,
                self.display.width as i32,
                self.display.height as i32,
                Some(self.screen),
                self.display.left,
                self.display.top,
                SRCCOPY | CAPTUREBLT,
            )
        }
        .map_err(|error| {
            // A mode or input-desktop switch can invalidate a screen DC
            // between the geometry check and this copy. GDI reports Win32
            // handle/parameter errors, rather than DXGI's access-lost code.
            // Let Capturer release the old DCs and reopen this monitor.
            CaptureError::Unavailable(format!("BitBlt(indirect display): {error}"))
        })?;
        // SAFETY: synchronize GDI's batched write before reading DIB memory.
        if !unsafe { GdiFlush() }.as_bool() {
            return Err(CaptureError::Unavailable(
                "cannot flush captured desktop pixels".into(),
            ));
        }
        let bytes = self.display.width as usize * self.display.height as usize * 4;
        data.resize(bytes, 0);
        // SAFETY: top-down 32-bit DIB has tightly packed width*4 byte rows,
        // and its owned bitmap stays selected and alive for the copy.
        unsafe {
            std::ptr::copy_nonoverlapping(self.pixels.cast::<u8>(), data.as_mut_ptr(), bytes);
        }
        Ok(Frame {
            width: self.display.width,
            height: self.display.height,
            data,
            captured_at: Instant::now(),
        })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: each handle belongs to this capture, and the old object is
        // reselected before destroying its replacement DIB and memory DC.
        unsafe {
            if !self.previous.is_invalid() {
                let _ = SelectObject(self.memory, self.previous);
            }
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.memory);
            ReleaseDC(None, self.screen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalidated_gdi_context_requests_capture_recovery() {
        let _turn = crate::tests::TURN.lock().unwrap_or_else(|p| p.into_inner());
        let Some((_, monitor)) = monitors().unwrap().into_iter().next() else {
            return;
        };
        let mut capture = match Capture::new(&monitor) {
            Ok(capture) => capture,
            Err(error) if std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none() => {
                println!("skipped GDI capture: {error}");
                return;
            }
            Err(error) => panic!("cannot open GDI fallback: {error}"),
        };
        // Model a device context invalidated by Windows without changing
        // the real desktop or retaining a handle that Drop might reuse.
        let memory = std::mem::take(&mut capture.memory);
        // SAFETY: this DC belongs to capture and has been removed from it.
        assert!(unsafe { DeleteDC(memory) }.as_bool());
        let error = match capture.frame(Vec::new()) {
            Ok(_) => panic!("an invalid destination DC unexpectedly captured a frame"),
            Err(error) => error,
        };
        assert!(error.is_recoverable(), "{error}");
    }
}
