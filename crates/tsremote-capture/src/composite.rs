//! A bounded, change-driven virtual-desktop mosaic. Each real monitor keeps
//! its own DXGI capture (with the existing GDI fallback for indirect displays).
//! No Windows display modes or topology are changed by this module.

use std::time::{Duration, Instant};

use super::{ALL_DISPLAYS, BYTES_PER_PIXEL, CaptureError, Capturer, DisplayInfo, Frame, displays};

const CHECK_INTERVAL: Duration = Duration::from_millis(250);
const MAX_EDGE: u32 = 16384;
// 128 MiB per mosaic raster, and the same limit for all cached source pixels.
// Bounding the actual allocations also excludes widely separated monitors
// whose bounding rectangle would otherwise allocate many gigabytes.
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_MONITORS: usize = 16;

fn bounds(monitors: &[DisplayInfo]) -> Result<DisplayInfo, CaptureError> {
    if monitors.is_empty() {
        return Err(CaptureError::Unavailable("no active monitors".into()));
    }
    if monitors.len() > MAX_MONITORS {
        return Err(CaptureError::InvalidGeometry(
            "more than 16 active monitors".into(),
        ));
    }
    let left = monitors.iter().map(|m| m.left).min().unwrap();
    let top = monitors.iter().map(|m| m.top).min().unwrap();
    let right = monitors
        .iter()
        .map(|m| i64::from(m.left) + i64::from(m.width))
        .max()
        .unwrap();
    let bottom = monitors
        .iter()
        .map(|m| i64::from(m.top) + i64::from(m.height))
        .max()
        .unwrap();
    let width = right - i64::from(left);
    let height = bottom - i64::from(top);
    let source_pixels: u64 = monitors
        .iter()
        .map(|m| u64::from(m.width) * u64::from(m.height))
        .sum();
    if monitors.iter().any(|m| m.width == 0 || m.height == 0)
        || width <= 0
        || height <= 0
        || width > i64::from(MAX_EDGE)
        || height > i64::from(MAX_EDGE)
        || width as u64 * height as u64 > MAX_PIXELS
        || source_pixels > MAX_PIXELS
    {
        return Err(CaptureError::InvalidGeometry(format!(
            "all-display bounds {width}x{height} exceed 16384 pixels per edge or 128 MiB per raster"
        )));
    }
    Ok(DisplayInfo {
        index: ALL_DISPLAYS,
        name: "All active displays".into(),
        left,
        top,
        width: width as u32,
        height: height as u32,
    })
}

fn blit(
    target: &mut [u8],
    desktop: &DisplayInfo,
    monitor: &DisplayInfo,
    frame: &Frame,
) -> Result<(), CaptureError> {
    let x = i64::from(monitor.left) - i64::from(desktop.left);
    let y = i64::from(monitor.top) - i64::from(desktop.top);
    if frame.width != monitor.width
        || frame.height != monitor.height
        || x < 0
        || y < 0
        || x + i64::from(frame.width) > i64::from(desktop.width)
        || y + i64::from(frame.height) > i64::from(desktop.height)
        || frame.data.len() != frame.width as usize * frame.height as usize * BYTES_PER_PIXEL
        || target.len() != desktop.width as usize * desktop.height as usize * BYTES_PER_PIXEL
    {
        return Err(CaptureError::Unavailable(
            "display geometry changed while composing the desktop".into(),
        ));
    }
    let row_bytes = frame.width as usize * BYTES_PER_PIXEL;
    for row in 0..frame.height as usize {
        let source = row * row_bytes;
        let destination =
            ((y as usize + row) * desktop.width as usize + x as usize) * BYTES_PER_PIXEL;
        target[destination..destination + row_bytes]
            .copy_from_slice(&frame.data[source..source + row_bytes]);
    }
    Ok(())
}

struct Tile {
    capturer: Capturer,
    previous: Option<Frame>,
}

pub(super) struct Capture {
    monitors: Vec<DisplayInfo>,
    tiles: Vec<Tile>,
    display: DisplayInfo,
    next_check: Instant,
    generation: u64,
    recovering: bool,
    scratch: Vec<u8>,
}

impl Capture {
    pub fn new() -> Result<Self, CaptureError> {
        let monitors = displays()?;
        let display = bounds(&monitors)?;
        let mut capture = Self {
            monitors: Vec::new(),
            tiles: Vec::new(),
            display,
            next_check: Instant::now() + CHECK_INTERVAL,
            generation: 0,
            recovering: false,
            scratch: Vec::new(),
        };
        capture.rebuild(monitors)?;
        Ok(capture)
    }

    pub fn display(&self) -> &DisplayInfo {
        &self.display
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_recovering(&self) -> bool {
        self.recovering
    }

    fn suspend(&mut self) {
        // Drop every old surface and cached tile together. A fresh desktop
        // must never be combined with pixels retained from before UAC, a GPU
        // reset, removal of a monitor or a change to virtual-display modes.
        self.tiles.clear();
        self.scratch.clear();
        self.recovering = true;
        self.next_check = Instant::now() + CHECK_INTERVAL;
        self.generation = self.generation.wrapping_add(1);
    }

    fn rebuild(&mut self, monitors: Vec<DisplayInfo>) -> Result<(), CaptureError> {
        bounds(&monitors)?;
        self.tiles.clear();
        let mut tiles = Vec::with_capacity(monitors.len());
        for monitor in &monitors {
            let capturer = Capturer::new(monitor.index)?;
            if !capturer.display().name.eq_ignore_ascii_case(&monitor.name) {
                return Err(CaptureError::Unavailable(
                    "monitor order changed while opening the desktop".into(),
                ));
            }
            tiles.push(Tile {
                capturer,
                previous: None,
            });
        }
        self.display = bounds(
            &tiles
                .iter()
                .map(|tile| tile.capturer.display().clone())
                .collect::<Vec<_>>(),
        )?;
        self.monitors = monitors;
        self.tiles = tiles;
        self.recovering = false;
        self.next_check = Instant::now() + CHECK_INTERVAL;
        Ok(())
    }

    pub fn frame(
        &mut self,
        timeout_ms: u32,
        recycled: Vec<u8>,
    ) -> Result<Option<Frame>, CaptureError> {
        if recycled.capacity() > self.scratch.capacity() {
            self.scratch = recycled;
        }
        if Instant::now() >= self.next_check {
            self.next_check = Instant::now() + CHECK_INTERVAL;
            let monitors = match displays() {
                Ok(monitors) => monitors,
                Err(error) if error.is_recoverable() => {
                    self.suspend();
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            if self.recovering || monitors != self.monitors {
                self.suspend();
                match self.rebuild(monitors) {
                    Ok(()) => {}
                    Err(error)
                        if error.is_recoverable()
                            || matches!(error, CaptureError::NoSuchDisplay(_)) =>
                    {
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if self.recovering {
            return Ok(None);
        }
        let mut changed = false;
        let per_monitor_timeout = timeout_ms / self.tiles.len().max(1) as u32;
        for tile in &mut self.tiles {
            let generation = tile.capturer.generation();
            let frame = match tile.capturer.capture(per_monitor_timeout) {
                Ok(frame) => frame,
                Err(error)
                    if error.is_recoverable()
                        || matches!(error, CaptureError::NoSuchDisplay(_)) =>
                {
                    self.suspend();
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            if tile.capturer.is_recovering() || tile.capturer.generation() != generation {
                self.suspend();
                return Ok(None);
            }
            if let Some(frame) = frame {
                if tile.previous.as_ref().is_some_and(|previous| {
                    previous.width == frame.width
                        && previous.height == frame.height
                        && previous.data == frame.data
                }) {
                    tile.capturer.recycle_frame(frame);
                } else {
                    if let Some(previous) = tile.previous.replace(frame) {
                        tile.capturer.recycle_frame(previous);
                    }
                    changed = true;
                }
            }
        }
        if !changed || self.tiles.iter().any(|tile| tile.previous.is_none()) {
            return Ok(None);
        }
        self.scratch.resize(
            self.display.width as usize * self.display.height as usize * BYTES_PER_PIXEL,
            0,
        );
        self.scratch.fill(0);
        for tile in &self.tiles {
            if let Err(error) = blit(
                &mut self.scratch,
                &self.display,
                tile.capturer.display(),
                tile.previous.as_ref().unwrap(),
            ) {
                self.suspend();
                tracing::debug!(%error, "all-display geometry changed; reopening captures");
                return Ok(None);
            }
        }
        Ok(Some(Frame {
            width: self.display.width,
            height: self.display.height,
            data: std::mem::take(&mut self.scratch),
            captured_at: Instant::now(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(index: u32, left: i32, top: i32, width: u32, height: u32) -> DisplayInfo {
        DisplayInfo {
            index,
            name: format!("monitor-{index}"),
            left,
            top,
            width,
            height,
        }
    }

    fn picture(monitor: &DisplayInfo, colour: [u8; 4]) -> Frame {
        Frame {
            width: monitor.width,
            height: monitor.height,
            data: colour
                .into_iter()
                .cycle()
                .take(monitor.width as usize * monitor.height as usize * 4)
                .collect(),
            captured_at: Instant::now(),
        }
    }

    #[test]
    fn negative_coordinates_and_monitor_gaps_are_composed_without_stale_pixels() {
        let monitors = [monitor(0, 0, 0, 4, 2), monitor(1, -4, -2, 2, 2)];
        let desktop = bounds(&monitors).unwrap();
        assert_eq!(
            (desktop.left, desktop.top, desktop.width, desktop.height),
            (-4, -2, 8, 4)
        );
        let mut target = vec![0; desktop.width as usize * desktop.height as usize * 4];
        blit(
            &mut target,
            &desktop,
            &monitors[0],
            &picture(&monitors[0], [1, 2, 3, 255]),
        )
        .unwrap();
        blit(
            &mut target,
            &desktop,
            &monitors[1],
            &picture(&monitors[1], [4, 5, 6, 255]),
        )
        .unwrap();
        let pixel = |x: usize, y: usize| &target[(y * 8 + x) * 4..(y * 8 + x + 1) * 4];
        assert_eq!(pixel(0, 0), [4, 5, 6, 255]);
        assert_eq!(pixel(1, 1), [4, 5, 6, 255]);
        assert_eq!(pixel(3, 1), [0, 0, 0, 0]);
        assert_eq!(pixel(4, 2), [1, 2, 3, 255]);
        assert_eq!(pixel(7, 3), [1, 2, 3, 255]);
        assert!(
            blit(
                &mut target,
                &desktop,
                &monitors[0],
                &picture(&monitors[1], [9; 4])
            )
            .is_err()
        );
    }

    #[test]
    fn oversized_or_overflowing_desktop_bounds_are_rejected_before_allocating() {
        for monitors in [
            vec![monitor(0, 0, 0, 16385, 2)],
            vec![monitor(0, 0, 0, 8192, 8192)],
            vec![
                monitor(0, i32::MIN, 0, 2, 2),
                monitor(1, i32::MAX - 1, 0, 2, 2),
            ],
        ] {
            let error = bounds(&monitors).unwrap_err();
            assert!(matches!(error, CaptureError::InvalidGeometry(_)));
            assert!(!error.is_recoverable());
        }
        assert!(bounds(&[]).unwrap_err().is_recoverable());
    }

    #[test]
    fn captures_every_actual_monitor_as_one_bounded_frame() {
        let _turn = crate::tests::TURN.lock().unwrap_or_else(|p| p.into_inner());
        let mut capture = match Capturer::new(ALL_DISPLAYS) {
            Ok(capture) => capture,
            Err(error) if std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none() => {
                println!("skipped all-display capture: {error}");
                return;
            }
            Err(error) => panic!("cannot capture all displays: {error}"),
        };
        let frame = (0..30)
            .find_map(|_| capture.capture(100).unwrap())
            .expect("all active monitors supply a first frame");
        assert_eq!(
            (frame.width, frame.height),
            (capture.display().width, capture.display().height)
        );
        assert_eq!(
            frame.data.len(),
            frame.width as usize * frame.height as usize * 4
        );
        assert_eq!(capture.display().index, ALL_DISPLAYS);
        assert!(!capture.is_recovering());
    }

    #[test]
    fn one_invalidated_monitor_discards_the_entire_previous_desktop_epoch() {
        let _turn = crate::tests::TURN.lock().unwrap_or_else(|p| p.into_inner());
        let mut capture = match Capturer::new(ALL_DISPLAYS) {
            Ok(capture) => capture,
            Err(error) if std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none() => {
                println!("skipped all-display recovery: {error}");
                return;
            }
            Err(error) => panic!("cannot capture all displays: {error}"),
        };
        let frame = (0..30)
            .find_map(|_| capture.capture(100).unwrap())
            .expect("the initial mosaic is available");
        let generation = capture.generation();
        capture.recycle_frame(frame);
        capture.composite.as_mut().unwrap().tiles[0]
            .capturer
            .invalidate();
        assert!(capture.capture(1).unwrap().is_none());
        assert!(capture.is_recovering());
        assert!(capture.generation() > generation);
        let mosaic = capture.composite.as_ref().unwrap();
        assert!(
            mosaic.tiles.is_empty(),
            "no pre-switch cached tile survives"
        );
        assert!(mosaic.scratch.is_empty(), "no pre-switch mosaic survives");
        capture.composite.as_mut().unwrap().next_check = Instant::now();
        let frame = (0..30)
            .find_map(|_| capture.capture(100).unwrap())
            .expect("every monitor supplies fresh pixels after recovery");
        assert_eq!(
            frame.data.len(),
            frame.width as usize * frame.height as usize * 4
        );
        assert!(!capture.is_recovering());
    }
}
