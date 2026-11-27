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
//! * the secure desktop (UAC prompt, lock screen) cannot be captured from a
//!   user session; capture pauses and resumes afterwards.

#[cfg(not(windows))]
compile_error!("TS Remote targets Windows 10/11 only");

use std::time::Instant;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

/// Bytes per pixel of a captured frame (BGRA).
pub const BYTES_PER_PIXEL: usize = 4;

/// Why capturing failed.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// The display does not exist.
    #[error("display {0} does not exist")]
    NoSuchDisplay(u32),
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
    adapter: IDXGIAdapter,
}

fn create_device() -> Result<Device, CaptureError> {
    let mut device = None;
    let mut context = None;
    // SAFETY: the out pointers refer to live `Option`s; no adapter and no
    // software rasteriser module are passed.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| CaptureError::Unavailable(format!("no Direct3D 11 device: {e}")))?;
    let device = device.ok_or_else(|| CaptureError::Unavailable("no Direct3D device".into()))?;
    let context = context.ok_or_else(|| CaptureError::Unavailable("no device context".into()))?;
    let dxgi: IDXGIDevice = device.cast().map_err(graphics("IDXGIDevice"))?;
    // SAFETY: plain COM call on a valid interface.
    let adapter = unsafe { dxgi.GetAdapter() }.map_err(graphics("IDXGIDevice::GetAdapter"))?;
    Ok(Device {
        device,
        context,
        adapter,
    })
}

fn describe(
    adapter: &IDXGIAdapter,
    index: u32,
) -> Result<Option<(IDXGIOutput1, DisplayInfo)>, CaptureError> {
    // SAFETY: plain COM calls on valid interfaces.
    let output = match unsafe { adapter.EnumOutputs(index) } {
        Ok(output) => output,
        Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => return Ok(None),
        Err(e) => return Err(graphics("IDXGIAdapter::EnumOutputs")(e)),
    };
    let desc = unsafe { output.GetDesc() }.map_err(graphics("IDXGIOutput::GetDesc"))?;
    let name_len = desc
        .DeviceName
        .iter()
        .position(|c| *c == 0)
        .unwrap_or(desc.DeviceName.len());
    let rect = desc.DesktopCoordinates;
    let info = DisplayInfo {
        index,
        name: String::from_utf16_lossy(&desc.DeviceName[..name_len]),
        left: rect.left,
        top: rect.top,
        width: (rect.right - rect.left).max(0) as u32,
        height: (rect.bottom - rect.top).max(0) as u32,
    };
    let output1: IDXGIOutput1 = output.cast().map_err(graphics("IDXGIOutput1"))?;
    Ok(Some((output1, info)))
}

/// Lists the displays of the adapter that drives the desktop.
pub fn displays() -> Result<Vec<DisplayInfo>, CaptureError> {
    let device = create_device()?;
    let mut out = Vec::new();
    for index in 0..16 {
        match describe(&device.adapter, index)? {
            Some((_, info)) => out.push(info),
            None => break,
        }
    }
    Ok(out)
}

/// Captures one display.
///
/// Create and use a capturer on one thread.
pub struct Capturer {
    device: Device,
    duplication: IDXGIOutputDuplication,
    display: DisplayInfo,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// A frame is acquired and must be released before the next one.
    holding: bool,
    delivered_any: bool,
}

fn duplicate(
    device: &Device,
    index: u32,
) -> Result<(IDXGIOutputDuplication, DisplayInfo), CaptureError> {
    let (output, info) =
        describe(&device.adapter, index)?.ok_or(CaptureError::NoSuchDisplay(index))?;
    // SAFETY: plain COM call; `device.device` is a valid Direct3D device.
    let duplication = unsafe { output.DuplicateOutput(&device.device) }
        .map_err(|e| CaptureError::Unavailable(format!("cannot duplicate {}: {e}", info.name)))?;
    // The desktop coordinates are scaled for processes that are not DPI
    // aware; the duplication reports the real pixel size of the surface.
    // SAFETY: plain COM call on a valid interface.
    let mode = unsafe { duplication.GetDesc() }.ModeDesc;
    let info = DisplayInfo {
        width: mode.Width,
        height: mode.Height,
        ..info
    };
    Ok((duplication, info))
}

impl Capturer {
    /// Starts capturing the display with the given index (0 = first).
    pub fn new(display_index: u32) -> Result<Self, CaptureError> {
        let device = create_device()?;
        let (duplication, display) = duplicate(&device, display_index)?;
        Ok(Self {
            device,
            duplication,
            display,
            staging: None,
            holding: false,
            delivered_any: false,
        })
    }

    /// The display being captured.
    pub fn display(&self) -> &DisplayInfo {
        &self.display
    }

    fn release(&mut self) {
        if self.holding {
            // SAFETY: a frame is held, as tracked by `holding`.
            let _ = unsafe { self.duplication.ReleaseFrame() };
            self.holding = false;
        }
    }

    /// Re-creates the duplication after the desktop was switched or the
    /// display mode changed.
    fn recreate(&mut self) -> Result<(), CaptureError> {
        self.holding = false;
        self.staging = None;
        let (duplication, display) = duplicate(&self.device, self.display.index)?;
        self.duplication = duplication;
        self.display = display;
        self.delivered_any = false;
        Ok(())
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
        self.release();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: the out pointers refer to live values.
        match unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            Ok(()) => self.holding = true,
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                tracing::debug!("desktop duplication lost; re-creating it");
                // The desktop may be unavailable for a moment (UAC prompt).
                if let Err(e) = self.recreate() {
                    tracing::debug!(error = %e, "desktop not capturable right now");
                }
                return Ok(None);
            }
            Err(e) => return Err(graphics("IDXGIOutputDuplication::AcquireNextFrame")(e)),
        }
        // Only the pointer moved: the image is unchanged.
        if info.LastPresentTime == 0 && self.delivered_any {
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
        unsafe { self.device.context.CopyResource(&staging, &texture) };
        drop(texture);
        self.release();

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` is a CPU-readable staging texture.
        unsafe {
            self.device
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(graphics("ID3D11DeviceContext::Map"))?;
        let row_bytes = width as usize * BYTES_PER_PIXEL;
        let pitch = mapped.RowPitch as usize;
        let mut data = vec![0u8; row_bytes * height as usize];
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
        unsafe { self.device.context.Unmap(&staging, 0) };
        self.delivered_any = true;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a limited number of duplications of one display may exist, so
    /// the tests take turns.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
}
