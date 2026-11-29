//! Desktop capture with DXGI Desktop Duplication.
//!
//! [`Capturer`] delivers the image of one display as BGRA pixels whenever
//! the desktop changed. It has to run in a process that owns an interactive
//! desktop - the desktop agent - and does not work in session 0.
//!
//! Limits of this implementation:
//!
//! * the mouse pointer is not part of the image (Desktop Duplication reports
//!   it separately; the viewer draws its own pointer);
//! * rotated displays are delivered as the unrotated surface;
//! * secure desktop capture requires the installed SYSTEM helper attached
//!   to the active input desktop; ordinary user agents pause until it returns.
//!
//! Capture is passive: it never changes a Windows display mode, resolution,
//! orientation or scaling setting. Dropping it only releases capture resources.

#[cfg(not(windows))]
compile_error!("TS Remote targets Windows 10/11 only");

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_DENIED, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource,
};
use windows::core::Interface;

mod composite;
mod gdi;

/// Bytes per pixel of a captured frame (BGRA).
pub const BYTES_PER_PIXEL: usize = 4;
/// Capture the bounding rectangle of every active display in one picture.
pub const ALL_DISPLAYS: u32 = 255;

/// Avoid retrying D3D creation on every frame while UAC owns the desktop.
const RECOVERY_INTERVAL: Duration = Duration::from_millis(250);

/// Why capturing failed.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// The display does not exist.
    #[error("display {0} does not exist")]
    NoSuchDisplay(u32),
    /// A desktop is too large to capture within the bounded raster budget.
    #[error("unsupported desktop geometry: {0}")]
    InvalidGeometry(String),
    /// The process has no access to a desktop that can be duplicated (for
    /// example: a service in session 0, or no display attached).
    #[error("the desktop cannot be captured from this process: {0}")]
    Unavailable(String),
    /// A Direct3D or DXGI call failed.
    #[error("{context}: {source}")]
    Graphics {
        context: &'static str,
        #[source]
        source: windows::core::Error,
    },
}

impl CaptureError {
    /// A desktop switch, lock or graphics reset can make duplication
    /// temporarily unavailable. Retrying these never changes display settings.
    pub fn is_recoverable(&self) -> bool {
        match self {
            Self::Unavailable(_) => true,
            Self::Graphics { source, .. } => matches!(
                source.code(),
                E_ACCESSDENIED
                    | DXGI_ERROR_ACCESS_DENIED
                    | DXGI_ERROR_ACCESS_LOST
                    | DXGI_ERROR_DEVICE_REMOVED
                    | DXGI_ERROR_DEVICE_RESET
                    | DXGI_ERROR_SESSION_DISCONNECTED
                    | DXGI_ERROR_UNSUPPORTED
            ),
            Self::NoSuchDisplay(_) | Self::InvalidGeometry(_) => false,
        }
    }
}

fn graphics(context: &'static str) -> impl FnOnce(windows::core::Error) -> CaptureError {
    move |source| CaptureError::Graphics { context, source }
}

/// A display that can be captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// Index to pass to [`Capturer::new`].
    pub index: u32,
    /// Device name, e.g. `\\.\DISPLAY1`.
    pub name: String,
    /// Position of the display on the virtual desktop.
    pub left: i32,
    pub top: i32,
    /// Size in pixels. From [`displays`] the size is in the coordinates of
    /// the calling process (scaled unless the process is DPI aware); from
    /// [`Capturer::display`] it is the real size of the captured surface.
    pub width: u32,
    pub height: u32,
}

/// One captured image.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes: rows from top to bottom, pixels as
    /// blue, green, red, alpha.
    pub data: Vec<u8>,
    pub captured_at: Instant,
}

struct Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

fn create_device(adapter: &IDXGIAdapter) -> Result<Device, CaptureError> {
    let mut device = None;
    let mut context = None;
    // SAFETY: the out pointers refer to live Options and adapter is the exact
    // adapter owning the selected output. An explicit adapter requires UNKNOWN.
    unsafe {
        D3D11CreateDevice(
            Some(adapter),
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(graphics("D3D11CreateDevice(selected adapter)"))?;
    let device = device.ok_or_else(|| CaptureError::Unavailable("no Direct3D device".into()))?;
    let context = context.ok_or_else(|| CaptureError::Unavailable("no device context".into()))?;
    Ok(Device { device, context })
}

fn dxgi_output(name: &str) -> Result<Option<(IDXGIAdapter, IDXGIOutput1)>, CaptureError> {
    // SAFETY: the factory call returns an owned COM interface.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(graphics("CreateDXGIFactory1"))?;
    for adapter_index in 0..128 {
        // SAFETY: enumeration on a valid DXGI factory.
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(graphics("IDXGIFactory1::EnumAdapters1")(error)),
        };
        for output_index in 0..256 {
            // SAFETY: enumeration on a valid adapter.
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(error)
                    if matches!(error.code(), DXGI_ERROR_NOT_FOUND | DXGI_ERROR_UNSUPPORTED) =>
                {
                    break;
                }
                Err(error) => return Err(graphics("IDXGIAdapter::EnumOutputs")(error)),
            };
            let desc = unsafe { output.GetDesc() }.map_err(graphics("IDXGIOutput::GetDesc"))?;
            let length = desc.DeviceName.iter().position(|c| *c == 0).unwrap_or(32);
            if desc.AttachedToDesktop.as_bool()
                && String::from_utf16_lossy(&desc.DeviceName[..length]).eq_ignore_ascii_case(name)
            {
                return Ok(Some((
                    adapter.cast().map_err(graphics("IDXGIAdapter"))?,
                    output.cast().map_err(graphics("IDXGIOutput1"))?,
                )));
            }
        }
    }
    Ok(None)
}

fn ordered_displays(mut monitors: Vec<(bool, DisplayInfo)>) -> Vec<DisplayInfo> {
    fn number(display: &DisplayInfo) -> u32 {
        display
            .name
            .to_ascii_uppercase()
            .strip_prefix(r"\\.\DISPLAY")
            .and_then(|number| number.parse().ok())
            .unwrap_or(u32::MAX)
    }
    monitors.sort_by(|(a_primary, a), (b_primary, b)| {
        b_primary
            .cmp(a_primary)
            .then_with(|| number(a).cmp(&number(b)))
            .then_with(|| {
                a.name
                    .to_ascii_uppercase()
                    .cmp(&b.name.to_ascii_uppercase())
            })
    });
    monitors.dedup_by(|(_, a), (_, b)| a.name.eq_ignore_ascii_case(&b.name));
    monitors
        .into_iter()
        .enumerate()
        .map(|(index, (_, mut display))| {
            display.index = index as u32;
            display
        })
        .collect()
}

/// Lists every active Windows monitor, including secondary GPUs and indirect
/// display drivers. Primary is index zero; remaining names have stable order.
pub fn displays() -> Result<Vec<DisplayInfo>, CaptureError> {
    Ok(ordered_displays(gdi::monitors()?))
}

/// Captures one display.
///
/// Create and use a capturer on one thread.
pub struct Capturer {
    composite: Option<Box<composite::Capture>>,
    device: Option<Device>,
    gdi: Option<gdi::Capture>,
    duplication: Option<IDXGIOutputDuplication>,
    display: DisplayInfo,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    frame_buffer: Vec<u8>,
    /// A frame is acquired and must be released before the next one.
    holding: bool,
    next_retry: Instant,
    generation: u64,
}

fn duplicate(
    info: &DisplayInfo,
) -> Result<Option<(Device, IDXGIOutputDuplication, DisplayInfo)>, CaptureError> {
    let Some((adapter, output)) = dxgi_output(&info.name)? else {
        return Ok(None);
    };
    let device = create_device(&adapter)?;
    // SAFETY: plain COM call; `device.device` is a valid Direct3D device.
    let duplication = unsafe { output.DuplicateOutput(&device.device) }
        .map_err(graphics("IDXGIOutput1::DuplicateOutput"))?;
    // The desktop coordinates are scaled for processes that are not DPI
    // aware; the duplication reports the real pixel size of the surface.
    // SAFETY: plain COM call on a valid interface.
    let mode = unsafe { duplication.GetDesc() }.ModeDesc;
    let info = DisplayInfo {
        width: mode.Width,
        height: mode.Height,
        ..info.clone()
    };
    Ok(Some((device, duplication, info)))
}

impl Capturer {
    /// Starts capturing the display with the given index (0 = first).
    pub fn new(display_index: u32) -> Result<Self, CaptureError> {
        if display_index == ALL_DISPLAYS {
            let composite = composite::Capture::new()?;
            return Ok(Self {
                display: composite.display().clone(),
                composite: Some(Box::new(composite)),
                device: None,
                gdi: None,
                duplication: None,
                staging: None,
                frame_buffer: Vec::new(),
                holding: false,
                next_retry: Instant::now(),
                generation: 0,
            });
        }
        let display = displays()?
            .into_iter()
            .find(|display| display.index == display_index)
            .ok_or(CaptureError::NoSuchDisplay(display_index))?;
        let (device, duplication, gdi, display) = match duplicate(&display) {
            Ok(Some((device, duplication, display))) => {
                (Some(device), Some(duplication), None, display)
            }
            Ok(None) => (None, None, Some(gdi::Capture::new(&display)?), display),
            Err(error)
                if matches!(&error, CaptureError::Unavailable(_))
                    || matches!(&error, CaptureError::Graphics { source, .. } if source.code() == DXGI_ERROR_UNSUPPORTED) =>
            {
                let monitor_name = &display.name;
                tracing::info!(monitor = %monitor_name, %error, "using GDI capture for indirect display");
                (None, None, Some(gdi::Capture::new(&display)?), display)
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            composite: None,
            device,
            gdi,
            duplication,
            display,
            staging: None,
            frame_buffer: Vec::new(),
            holding: false,
            next_retry: Instant::now(),
            generation: 0,
        })
    }

    /// The display being captured.
    pub fn display(&self) -> &DisplayInfo {
        &self.display
    }

    /// Reuse a previously delivered BGRA allocation after its pixels have
    /// been converted. The next frame overwrites every visible byte.
    pub fn recycle_frame(&mut self, frame: Frame) {
        if frame.data.capacity() > self.frame_buffer.capacity() {
            self.frame_buffer = frame.data;
        }
    }

    /// Changes when capture has recovered with a fresh D3D device. Encoders
    /// must begin an independent picture rather than extend an old frame chain.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The ordinary desktop is temporarily unavailable (for example UAC).
    pub fn is_recovering(&self) -> bool {
        if let Some(composite) = &self.composite {
            return composite.is_recovering();
        }
        self.duplication.is_none() && self.gdi.is_none()
    }

    fn release(&mut self) {
        if self.holding {
            // SAFETY: a frame is held, as tracked by `holding`.
            if let Some(duplication) = &self.duplication {
                let _ = unsafe { duplication.ReleaseFrame() };
            }
            self.holding = false;
        }
    }

    /// Re-creates the duplication after the desktop was switched or the
    /// display mode changed.
    fn recreate(&mut self) -> Result<(), CaptureError> {
        // A device removed/reset error also invalidates the D3D device.
        // A fresh device is safe for desktop switches as well as GPU resets.
        let display = displays()?
            .into_iter()
            .find(|display| display.name.eq_ignore_ascii_case(&self.display.name))
            .ok_or(CaptureError::NoSuchDisplay(self.display.index))?;
        let mut recovered = Self::new(display.index)?;
        recovered.generation = self.generation.wrapping_add(1);
        recovered.frame_buffer = std::mem::take(&mut self.frame_buffer);
        *self = recovered;
        Ok(())
    }

    fn invalidate(&mut self) {
        self.release();
        self.duplication = None;
        self.device = None;
        self.gdi = None;
        self.staging = None;
        self.next_retry = Instant::now() + RECOVERY_INTERVAL;
    }

    fn staging_texture(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D, CaptureError> {
        if let Some((texture, w, h)) = &self.staging
            && *w == width
            && *h == height
        {
            return Ok(texture.clone());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: `desc` is fully initialised and the out pointer is valid.
        unsafe {
            self.device
                .as_ref()
                .expect("DXGI capture device")
                .device
                .CreateTexture2D(&desc, None, Some(&mut texture))
        }
        .map_err(graphics("ID3D11Device::CreateTexture2D"))?;
        let texture =
            texture.ok_or_else(|| CaptureError::Unavailable("no staging texture".into()))?;
        self.staging = Some((texture.clone(), width, height));
        Ok(texture)
    }

    /// Waits up to `timeout_ms` for the desktop image to change.
    ///
    /// Returns `Ok(None)` when nothing changed in time, or while the desktop
    /// is temporarily not capturable (mode change, secure desktop). The first
    /// call returns the current image.
    pub fn capture(&mut self, timeout_ms: u32) -> Result<Option<Frame>, CaptureError> {
        if let Some(composite) = &mut self.composite {
            let result = composite.frame(timeout_ms, std::mem::take(&mut self.frame_buffer));
            self.display = composite.display().clone();
            self.generation = composite.generation();
            return result;
        }
        if self.is_recovering() {
            if Instant::now() < self.next_retry {
                return Ok(None);
            }
            self.next_retry = Instant::now() + RECOVERY_INTERVAL;
            match self.recreate() {
                Ok(()) => tracing::info!("desktop capture recovered"),
                // This output existed when capture began. A disconnected
                // session or monitor transition can temporarily hide it.
                Err(CaptureError::NoSuchDisplay(_)) => return Ok(None),
                Err(e) if e.is_recoverable() => return Ok(None),
                Err(e) => return Err(e),
            }
        }
        match self.capture_frame(timeout_ms) {
            Err(e) if e.is_recoverable() => {
                // Log once on entering recovery; retries remain quiet. Keeping
                // the request alive lets an ordinary desktop resume without
                // requiring the user to stop and restart the remote session.
                tracing::debug!(error = %e, "desktop capture paused; waiting for recovery");
                self.invalidate();
                Ok(None)
            }
            result => result,
        }
    }

    fn capture_frame(&mut self, timeout_ms: u32) -> Result<Option<Frame>, CaptureError> {
        if let Some(gdi) = self.gdi.as_mut() {
            return gdi.frame(std::mem::take(&mut self.frame_buffer)).map(Some);
        }
        self.release();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: the out pointers refer to live values.
        match unsafe {
            self.duplication
                .as_ref()
                .expect("capture is available")
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            Ok(()) => self.holding = true,
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) => return Err(graphics("IDXGIOutputDuplication::AcquireNextFrame")(e)),
        }
        // A pointer-only notification may be the very first acquisition.
        // Its LastPresentTime is zero and its desktop surface need not
        // contain an image yet, so wait for a real present even at startup.
        if !has_desktop_present(&info) {
            self.release();
            return Ok(None);
        }
        let resource =
            resource.ok_or_else(|| CaptureError::Unavailable("no desktop image".into()))?;
        let texture: ID3D11Texture2D = resource.cast().map_err(graphics("ID3D11Texture2D"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the out pointer refers to a live value.
        unsafe { texture.GetDesc(&mut desc) };
        let (width, height) = (desc.Width, desc.Height);
        let staging = self.staging_texture(width, height)?;
        // SAFETY: both textures belong to this device and have the same
        // size and format.
        unsafe {
            self.device
                .as_ref()
                .expect("DXGI capture device")
                .context
                .CopyResource(&staging, &texture)
        };
        drop(texture);
        self.release();

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` is a CPU-readable staging texture.
        unsafe {
            self.device
                .as_ref()
                .expect("DXGI capture device")
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(graphics("ID3D11DeviceContext::Map"))?;
        let row_bytes = width as usize * BYTES_PER_PIXEL;
        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < row_bytes {
            // SAFETY: the successful Map above must be paired with Unmap,
            // even if the driver returned invalid geometry.
            unsafe {
                self.device
                    .as_ref()
                    .expect("DXGI capture device")
                    .context
                    .Unmap(&staging, 0)
            };
            return Err(CaptureError::Unavailable(
                "invalid desktop texture mapping".into(),
            ));
        }
        let mut data = std::mem::take(&mut self.frame_buffer);
        data.resize(row_bytes * height as usize, 0);
        if !mapped.pData.is_null() && pitch >= row_bytes {
            for row in 0..height as usize {
                // SAFETY: the mapping covers `height` rows of `pitch` bytes;
                // `row_bytes <= pitch`, and `data` holds `height` rows of
                // `row_bytes` bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        mapped.pData.cast::<u8>().add(row * pitch),
                        data.as_mut_ptr().add(row * row_bytes),
                        row_bytes,
                    );
                }
            }
        }
        // SAFETY: the texture was mapped above.
        unsafe {
            self.device
                .as_ref()
                .expect("DXGI capture device")
                .context
                .Unmap(&staging, 0)
        };
        Ok(Some(Frame {
            width,
            height,
            data,
            captured_at: Instant::now(),
        }))
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        self.release();
    }
}

fn has_desktop_present(info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
    info.LastPresentTime != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_only_notifications_never_supply_the_initial_desktop_image() {
        let pointer_only = DXGI_OUTDUPL_FRAME_INFO {
            LastMouseUpdateTime: 42,
            PointerShapeBufferSize: 16384,
            ..Default::default()
        };
        assert!(!has_desktop_present(&pointer_only));
        assert!(has_desktop_present(&DXGI_OUTDUPL_FRAME_INFO {
            LastPresentTime: 43,
            ..pointer_only
        }));
    }

    fn monitor(number: u32, primary: bool) -> (bool, DisplayInfo) {
        (
            primary,
            DisplayInfo {
                index: 999,
                name: format!(r"\\.\DISPLAY{number}"),
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
            },
        )
    }

    #[test]
    fn monitor_order_is_primary_first_and_stable_across_adapter_order() {
        let first = ordered_displays(vec![
            monitor(10, false),
            monitor(3, true),
            monitor(2, false),
        ]);
        let second = ordered_displays(vec![
            monitor(2, false),
            monitor(10, false),
            monitor(3, true),
        ]);
        assert_eq!(first, second);
        assert_eq!(
            first
                .iter()
                .map(|display| display.name.clone())
                .collect::<Vec<_>>(),
            vec![r"\\.\DISPLAY3", r"\\.\DISPLAY2", r"\\.\DISPLAY10"]
        );
        assert_eq!(
            first
                .iter()
                .map(|display| display.index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn enumerates_and_captures_each_active_monitor_by_the_same_index() {
        let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
        let monitors = displays().unwrap();
        if monitors.is_empty() && std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_some() {
            panic!("no active monitors were enumerated");
        }
        for monitor in monitors {
            let mut capture = match Capturer::new(monitor.index) {
                Ok(capture) => capture,
                Err(error) if std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none() => {
                    println!("skipped capture of {}: {error}", monitor.name);
                    continue;
                }
                Err(error) => panic!("cannot capture {}: {error}", monitor.name),
            };
            assert_eq!(capture.display().name, monitor.name);
            let frame = (0..20)
                .find_map(|_| capture.capture(100).unwrap())
                .unwrap_or_else(|| panic!("no frame from {}", monitor.name));
            assert_eq!(
                frame.data.len(),
                frame.width as usize * frame.height as usize * 4
            );
            println!(
                "monitor {}: {} {}x{}, backend={}",
                monitor.index,
                monitor.name,
                frame.width,
                frame.height,
                if capture.gdi.is_some() { "GDI" } else { "DXGI" }
            );
        }
    }

    #[test]
    fn gdi_fallback_reads_an_actual_monitor_without_a_mode_change() {
        let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
        let Some(monitor) = displays().unwrap().into_iter().next() else {
            return;
        };
        let mut capture = match gdi::Capture::new(&monitor) {
            Ok(capture) => capture,
            Err(error) if std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none() => {
                println!("skipped GDI capture: {error}");
                return;
            }
            Err(error) => panic!("cannot open GDI fallback: {error}"),
        };
        let frame = capture.frame(Vec::new()).unwrap();
        assert_eq!((frame.width, frame.height), (monitor.width, monitor.height));
        assert_eq!(
            frame.data.len(),
            monitor.width as usize * monitor.height as usize * 4
        );
        assert!(
            frame
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[..3] != frame.data[..3])
        );
        assert_eq!(
            displays()
                .unwrap()
                .into_iter()
                .find(|display| display.name == monitor.name),
            Some(monitor)
        );
    }

    #[test]
    fn desktop_transition_errors_are_recoverable() {
        for code in [
            E_ACCESSDENIED,
            DXGI_ERROR_ACCESS_DENIED,
            DXGI_ERROR_ACCESS_LOST,
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_SESSION_DISCONNECTED,
            DXGI_ERROR_UNSUPPORTED,
        ] {
            assert!(
                graphics("test transition")(windows::core::Error::from_hresult(code))
                    .is_recoverable()
            );
        }
        assert!(!CaptureError::NoSuchDisplay(15).is_recoverable());
        assert!(CaptureError::Unavailable("locked desktop".into()).is_recoverable());
    }

    /// Only a limited number of duplications of one display may exist, so
    /// the tests take turns.
    pub(super) static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Set `TSREMOTE_REQUIRE_DISPLAY=1` to make the absence of a capturable
    /// desktop a failure instead of a skip (hosted CI runners have none).
    fn capturer() -> Option<Capturer> {
        match Capturer::new(0) {
            Ok(capturer) => Some(capturer),
            Err(e) if std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none() => {
                println!("skipped: {e}");
                None
            }
            Err(e) => panic!("a capturable desktop is required: {e}"),
        }
    }

    #[test]
    fn captures_the_real_desktop() {
        let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mut capturer) = capturer() else {
            return;
        };
        let display = capturer.display().clone();
        assert!(display.width >= 640 && display.height >= 480, "{display:?}");
        assert!(displays().unwrap().iter().any(|d| d.index == 0));

        // The first call delivers the current image.
        let frame = (0..20)
            .find_map(|_| capturer.capture(250).unwrap())
            .expect("the first frame arrives within 5 s");
        assert_eq!((frame.width, frame.height), (display.width, display.height));
        assert_eq!(
            frame.data.len(),
            (frame.width * frame.height) as usize * BYTES_PER_PIXEL
        );
        // A real desktop is not a single flat colour.
        let first = &frame.data[..4];
        let varied = frame
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[..3] != first[..3]);
        println!(
            "captured {}x{} from {}, {} distinct from the first pixel: {varied}",
            frame.width,
            frame.height,
            display.name,
            frame
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[..3] != first[..3])
                .count()
        );
        assert!(varied, "the captured desktop is one flat colour");

        // Later calls either time out (nothing changed) or deliver frames.
        for _ in 0..5 {
            if let Some(next) = capturer.capture(50).unwrap() {
                assert_eq!(next.data.len(), frame.data.len());
            }
        }
    }

    #[test]
    fn a_missing_display_is_reported() {
        let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
        if capturer().is_none() {
            return;
        }
        assert!(matches!(
            Capturer::new(15),
            Err(CaptureError::NoSuchDisplay(15))
        ));
    }

    #[test]
    fn invalidated_capture_retries_and_delivers_a_fresh_first_frame() {
        let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mut capturer) = capturer() else {
            return;
        };
        let original = capturer.display().clone();
        let generation = capturer.generation();
        capturer.invalidate();
        assert!(capturer.is_recovering());
        assert!(capturer.capture(1).unwrap().is_none());
        assert_eq!(capturer.generation(), generation, "retry was not throttled");

        let deadline = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            if let Some(frame) = capturer.capture(50).unwrap() {
                break frame;
            }
            assert!(Instant::now() < deadline, "capture did not recover");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(!capturer.is_recovering());
        assert_eq!(capturer.generation(), generation + 1);
        assert_eq!(
            (frame.width, frame.height),
            (original.width, original.height)
        );
        assert_eq!(capturer.display(), &original);
    }
}
