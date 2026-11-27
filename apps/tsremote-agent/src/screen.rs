//! Sharing the desktop: capture, shrink, encode.
//!
//! One thread owns the capturer and the encoder (both must stay on the
//! thread that created them). It idles until the service asks for pictures
//! and hands each encoded picture to the pipe writer through a small bounded
//! channel: when the viewer's network is slow the channel fills up and the
//! thread waits, which lowers the frame rate instead of building a backlog.

use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::mpsc as async_mpsc;
use tsremote_capture::Capturer;
use tsremote_codec::convert::{bgra_to_nv12, shrink_factor};
use tsremote_codec::{EncoderConfig, H264Encoder};
use tsremote_input::DesktopRect;
use tsremote_ipc::VideoFrameMsg;
use tsremote_ipc::agent::AgentMessage;
use tsremote_protocol::limits::{MAX_DISPLAYS, MAX_VIDEO_DATA};
use tsremote_protocol::message::{DisplayDesc, ScreenInfo, VideoRequest};

/// Lowest bit rate the encoder is asked for.
const MIN_BITRATE: u32 = 200_000;
/// Highest bit rate the encoder is asked for.
const MAX_BITRATE: u32 = 50_000_000;

enum Order {
    Start(VideoRequest),
    Stop,
}

/// What the viewer asked for, limited to what this device supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Params {
    display: u32,
    max_width: u32,
    fps: u32,
    bitrate: u32,
}

impl Params {
    fn of(request: &VideoRequest) -> Self {
        Self {
            display: u32::from(request.display),
            // 0 means "as large as the display".
            max_width: match request.max_width {
                0 => u32::from(u16::MAX),
                width => u32::from(width).max(320),
            },
            fps: u32::from(request.fps).clamp(1, 60),
            bitrate: request
                .bitrate_kbps
                .saturating_mul(1000)
                .clamp(MIN_BITRATE, MAX_BITRATE),
        }
    }
}

/// Where on the Windows desktop the shared display is, for the code that
/// performs the viewer's mouse events. `None` while nothing is shared.
pub(crate) type SharedDisplay = Arc<Mutex<Option<DesktopRect>>>;

pub(crate) fn lock_display(display: &SharedDisplay) -> MutexGuard<'_, Option<DesktopRect>> {
    display
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn rect_of(capturer: &Capturer) -> DesktopRect {
    let display = capturer.display();
    DesktopRect {
        left: display.left,
        top: display.top,
        width: display.width,
        height: display.height,
    }
}

/// The displays of this desktop and the one being shared.
fn screen_info(shared: u32) -> ScreenInfo {
    let displays = tsremote_capture::displays()
        .unwrap_or_default()
        .iter()
        .take(MAX_DISPLAYS)
        .map(|display| DisplayDesc {
            width: display.width.min(u32::from(u16::MAX)) as u16,
            height: display.height.min(u32::from(u16::MAX)) as u16,
            primary: display.left == 0 && display.top == 0,
        })
        .collect();
    ScreenInfo {
        display: shared.min(255) as u8,
        displays,
        cursor: tsremote_input::cursor_kind(),
    }
}

/// Why a sharing run ended without an error.
enum Ended {
    /// The service asked to stop.
    Stopped,
    /// The agent is exiting.
    Exiting,
}

/// Handle of the capture thread.
pub(crate) struct ScreenShare {
    orders: mpsc::Sender<Order>,
}

impl ScreenShare {
    /// Starts the (idle) capture thread. Pictures go to `pictures`, failures
    /// to `notices`. The thread ends when the handle is dropped.
    pub(crate) fn spawn(
        pictures: async_mpsc::Sender<AgentMessage>,
        notices: async_mpsc::UnboundedSender<AgentMessage>,
        shared_display: SharedDisplay,
    ) -> std::io::Result<Self> {
        let (orders, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("tsremote-screen".into())
            .spawn(move || run(&receiver, &pictures, &notices, &shared_display))?;
        Ok(Self { orders })
    }

    /// Starts sharing, changes the parameters of a running capture or (with
    /// `keyframe`) asks for a picture that decodes on its own.
    pub(crate) fn start(&self, request: VideoRequest) {
        let _ = self.orders.send(Order::Start(request));
    }

    pub(crate) fn stop(&self) {
        let _ = self.orders.send(Order::Stop);
    }
}

fn run(
    orders: &mpsc::Receiver<Order>,
    pictures: &async_mpsc::Sender<AgentMessage>,
    notices: &async_mpsc::UnboundedSender<AgentMessage>,
    shared_display: &SharedDisplay,
) {
    loop {
        let request = match orders.recv() {
            Ok(Order::Start(request)) => request,
            Ok(Order::Stop) => continue,
            Err(_) => return,
        };
        tracing::info!(?request, "screen sharing started");
        let outcome = share(
            Params::of(&request),
            orders,
            pictures,
            notices,
            shared_display,
        );
        // Pointer positions refer to the primary display again.
        *lock_display(shared_display) = None;
        match outcome {
            Ok(Ended::Stopped) => tracing::info!("screen sharing stopped"),
            Ok(Ended::Exiting) => return,
            Err(reason) => {
                tracing::warn!(%reason, "screen sharing failed");
                if notices
                    .send(AgentMessage::CaptureFailed { reason })
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

fn share(
    mut params: Params,
    orders: &mpsc::Receiver<Order>,
    pictures: &async_mpsc::Sender<AgentMessage>,
    notices: &async_mpsc::UnboundedSender<AgentMessage>,
    shared_display: &SharedDisplay,
) -> Result<Ended, String> {
    let mut capturer = Capturer::new(params.display).map_err(|e| e.to_string())?;
    *lock_display(shared_display) = Some(rect_of(&capturer));
    let mut info = screen_info(params.display);
    let _ = notices.send(AgentMessage::ScreenInfo { info: info.clone() });
    let started = Instant::now();
    let mut encoder: Option<H264Encoder> = None;
    // The most recent picture, converted. Encoded again when a key frame is
    // wanted while the desktop does not change.
    let mut nv12 = Vec::new();
    let mut size = (0u32, 0u32);
    let mut force_keyframe = true;
    let mut next_frame = Instant::now();
    let mut sent = 0u64;

    loop {
        loop {
            match orders.try_recv() {
                Ok(Order::Start(request)) => {
                    let wanted = Params::of(&request);
                    force_keyframe |= request.keyframe;
                    if wanted.display != params.display {
                        capturer = Capturer::new(wanted.display).map_err(|e| e.to_string())?;
                        *lock_display(shared_display) = Some(rect_of(&capturer));
                        info = screen_info(wanted.display);
                        let _ = notices.send(AgentMessage::ScreenInfo { info: info.clone() });
                        size = (0, 0);
                        encoder = None;
                    } else if wanted.fps != params.fps {
                        encoder = None;
                    } else if wanted.bitrate != params.bitrate
                        && let Some(encoder) = encoder.as_mut()
                    {
                        encoder.set_bitrate(wanted.bitrate);
                    }
                    if wanted != params {
                        tracing::info!(?wanted, "screen sharing parameters changed");
                    }
                    params = wanted;
                }
                Ok(Order::Stop) => return Ok(Ended::Stopped),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(Ended::Exiting),
            }
        }

        // The viewer shows the pointer itself and needs to know its shape.
        let cursor = tsremote_input::cursor_kind();
        if cursor != info.cursor {
            info.cursor = cursor;
            let _ = notices.send(AgentMessage::ScreenInfo { info: info.clone() });
        }

        // Pace to the frame rate: the capture call returns at once while the
        // desktop keeps changing.
        let now = Instant::now();
        if now < next_frame {
            std::thread::sleep(next_frame - now);
        }
        let interval = Duration::from_micros(1_000_000 / u64::from(params.fps));
        next_frame = Instant::now() + interval;

        let frame = capturer
            .capture(interval.as_millis().max(1) as u32)
            .map_err(|e| e.to_string())?;
        let fresh = match frame {
            Some(frame) => {
                let factor = shrink_factor(frame.width, params.max_width);
                let converted =
                    bgra_to_nv12(&frame.data, frame.width, frame.height, factor, &mut nv12);
                if converted != size {
                    tracing::info!(
                        width = converted.0,
                        height = converted.1,
                        display_width = frame.width,
                        display_height = frame.height,
                        "picture size"
                    );
                    size = converted;
                    encoder = None;
                }
                true
            }
            None => false,
        };
        if size.0 == 0 || !(fresh || force_keyframe) {
            continue;
        }

        let encoder = match encoder.as_mut() {
            Some(encoder) => encoder,
            None => {
                force_keyframe = true;
                encoder.insert(
                    H264Encoder::new(EncoderConfig {
                        width: size.0,
                        height: size.1,
                        fps: params.fps,
                        bitrate: params.bitrate,
                    })
                    .map_err(|e| e.to_string())?,
                )
            }
        };
        let timestamp_us = started.elapsed().as_micros() as u64;
        let encoded = encoder
            .encode(&nv12, timestamp_us, force_keyframe)
            .map_err(|e| e.to_string())?;
        for picture in encoded {
            if picture.data.len() > MAX_VIDEO_DATA {
                // Cannot be sent. Start again from a smaller key frame.
                let bitrate = (encoder.config().bitrate / 2).max(MIN_BITRATE);
                tracing::warn!(
                    bytes = picture.data.len(),
                    bitrate,
                    "a picture was too large; lowering the bit rate"
                );
                encoder.set_bitrate(bitrate);
                force_keyframe = true;
                continue;
            }
            if picture.keyframe {
                force_keyframe = false;
            }
            let message = AgentMessage::Video {
                frame: VideoFrameMsg {
                    width: size.0 as u16,
                    height: size.1 as u16,
                    timestamp_us: picture.timestamp_us,
                    keyframe: picture.keyframe,
                    data: picture.data,
                },
            };
            if pictures.blocking_send(message).is_err() {
                return Ok(Ended::Exiting);
            }
            sent += 1;
            if sent == 1 {
                tracing::info!("first picture sent");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(max_width: u16, fps: u8, bitrate_kbps: u32) -> VideoRequest {
        VideoRequest {
            display: 0,
            max_width,
            fps,
            bitrate_kbps,
            keyframe: false,
        }
    }

    #[test]
    fn requests_are_limited_to_what_the_agent_supports() {
        let p = Params::of(&request(1920, 30, 4000));
        assert_eq!((p.max_width, p.fps, p.bitrate), (1920, 30, 4_000_000));
        // Nonsense values are clamped, never passed to the encoder.
        let p = Params::of(&request(1, 0, 0));
        assert_eq!((p.max_width, p.fps, p.bitrate), (320, 1, MIN_BITRATE));
        let p = Params::of(&request(0, 255, u32::MAX));
        assert_eq!((p.max_width, p.fps, p.bitrate), (65_535, 60, MAX_BITRATE));
    }

    /// The whole capture thread against the real desktop: it produces a key
    /// frame first, another one on request, and stops when told to.
    #[test]
    fn the_capture_thread_shares_the_real_desktop() {
        if let Err(e) = Capturer::new(0) {
            assert!(
                std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none(),
                "no desktop to capture: {e}"
            );
            eprintln!("skipped: no desktop to capture ({e})");
            return;
        }
        let (picture_tx, mut picture_rx) = async_mpsc::channel(2);
        let (notice_tx, mut notice_rx) = async_mpsc::unbounded_channel();
        let display = SharedDisplay::default();
        let share = ScreenShare::spawn(picture_tx, notice_tx, display.clone()).unwrap();
        share.start(request(1280, 20, 2000));

        let mut infos: Vec<ScreenInfo> = Vec::new();
        let mut next = |what: &str| -> VideoFrameMsg {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                match picture_rx.try_recv() {
                    Ok(AgentMessage::Video { frame }) => return frame,
                    Ok(other) => panic!("unexpected message: {other:?}"),
                    Err(_) => {
                        match notice_rx.try_recv() {
                            Ok(AgentMessage::ScreenInfo { info }) => infos.push(info),
                            Ok(notice) => {
                                panic!("capture failed while waiting for {what}: {notice:?}")
                            }
                            Err(_) => {}
                        }
                        assert!(Instant::now() < deadline, "timed out waiting for {what}");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        };

        let first = next("the first picture");
        assert!(first.keyframe, "the first picture must decode on its own");
        assert!(first.width <= 1280 && first.width >= 320);
        assert!(first.width % 2 == 0 && first.height % 2 == 0);
        assert!(tsremote_codec::contains_keyframe(&first.data));

        // A key frame on request, even if the desktop does not change.
        share.start(VideoRequest {
            keyframe: true,
            ..request(1280, 20, 2000)
        });
        let mut found = false;
        for _ in 0..200 {
            if next("the requested key frame").keyframe {
                found = true;
                break;
            }
        }
        assert!(found, "no key frame after asking for one");

        // The pictures decode.
        let mut decoder = tsremote_codec::H264Decoder::new().unwrap();
        let decoded = decoder.decode(&first.data, first.timestamp_us).unwrap();
        if let Some(picture) = decoded.first() {
            let mut rgba = Vec::new();
            picture.to_rgba(u32::from(first.width), u32::from(first.height), &mut rgba);
            assert_eq!(
                rgba.len(),
                usize::from(first.width) * usize::from(first.height) * 4
            );
        }

        // The viewer was told what is shared, and mouse events are mapped
        // to that display while it is.
        let first_info = infos.first().expect("a description of the screen");
        assert_eq!(first_info.display, 0);
        assert!(!first_info.displays.is_empty());
        assert!(first_info.displays.iter().filter(|d| d.primary).count() <= 1);
        let rect = lock_display(&display).expect("the shared display");
        assert!(rect.width >= 320 && rect.height >= 200, "{rect:?}");

        share.stop();
        // Whatever was already under way arrives; then it is quiet.
        std::thread::sleep(Duration::from_millis(500));
        while picture_rx.try_recv().is_ok() {}
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            picture_rx.try_recv().is_err(),
            "pictures after sharing stopped"
        );
        assert!(lock_display(&display).is_none());
    }
}
