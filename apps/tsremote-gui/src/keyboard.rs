//! Safe bridge from focus-scoped physical capture to remote input.

use std::sync::Mutex;
use tsremote_protocol::input::InputEvent;

#[derive(Default)]
struct PasteTracker {
    control: [bool; 3],
    shift: [bool; 3],
    pending: bool,
}

impl PasteTracker {
    fn track(&mut self, events: &[InputEvent]) {
        for event in events {
            if let InputEvent::Key { vk, down } = *event {
                match vk {
                    0x11 => self.control[0] = down,
                    0xa2 => self.control[1] = down,
                    0xa3 => self.control[2] = down,
                    0x10 => self.shift[0] = down,
                    0xa0 => self.shift[1] = down,
                    0xa1 => self.shift[2] = down,
                    0x56 if down && self.control.iter().any(|held| *held) => self.pending = true,
                    0x2d if down && self.shift.iter().any(|held| *held) => self.pending = true,
                    _ => {}
                }
            }
        }
    }
}

#[derive(Default)]
pub struct KeyboardCapture {
    capture: tsremote_platform::keyboard::KeyboardCapture,
    paste: Mutex<PasteTracker>,
}

impl KeyboardCapture {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_active(&self, active: bool) {
        self.capture.set_active(active);
    }
    pub fn set_waker(&self, ctx: eframe::egui::Context) {
        self.capture
            .set_waker(std::sync::Arc::new(move || ctx.request_repaint()));
    }
    pub fn set_local_shortcuts(&self, shortcuts: &[u16]) {
        self.capture.set_local_shortcuts(shortcuts);
    }
    pub fn is_active(&self) -> bool {
        self.capture.is_active()
    }
    pub fn is_requested(&self) -> bool {
        self.capture.is_requested()
    }
    pub fn is_disarmed(&self) -> bool {
        self.capture.is_disarmed()
    }
    pub fn failed(&self) -> bool {
        self.capture.failed()
    }
    pub fn take_events(&self) -> Vec<InputEvent> {
        let events = self
            .capture
            .take_events()
            .into_iter()
            .map(|key| InputEvent::Key {
                vk: key.vk,
                down: key.down,
            })
            .collect::<Vec<_>>();
        self.paste
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .track(&events);
        events
    }
    pub fn take_paste_request(&self) -> bool {
        std::mem::take(&mut self.paste.lock().unwrap_or_else(|p| p.into_inner()).pending)
    }
    /// Ctrl+Alt+F was pressed while physical keys were captured. It belongs to
    /// this window and was not sent to the remote device.
    pub fn take_fullscreen_request(&self) -> bool {
        self.capture.take_fullscreen_request()
    }
    pub fn release(&self) -> Vec<InputEvent> {
        *self.paste.lock().unwrap_or_else(|p| p.into_inner()) = PasteTracker::default();
        self.capture
            .release()
            .into_iter()
            .map(|key| InputEvent::Key {
                vk: key.vk,
                down: key.down,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_is_recognized_when_modifier_and_trigger_arrive_in_different_frames() {
        let mut tracker = PasteTracker::default();
        tracker.track(&[InputEvent::Key {
            vk: 0xa2,
            down: true,
        }]);
        assert!(!tracker.pending);
        tracker.track(&[InputEvent::Key {
            vk: 0x56,
            down: true,
        }]);
        assert!(std::mem::take(&mut tracker.pending));
        tracker.track(&[
            InputEvent::Key {
                vk: 0xa2,
                down: false,
            },
            InputEvent::Key {
                vk: 0x56,
                down: true,
            },
        ]);
        assert!(!tracker.pending);
        tracker.track(&[
            InputEvent::Key {
                vk: 0xa1,
                down: true,
            },
            InputEvent::Key {
                vk: 0x2d,
                down: true,
            },
        ]);
        assert!(tracker.pending);
    }
}
