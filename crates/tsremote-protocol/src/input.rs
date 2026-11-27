//! Keyboard and mouse events sent from the controlling device to the
//! controlled device.

use serde::{Deserialize, Serialize};

/// Mouse buttons.
pub mod button {
    pub const LEFT: u8 = 0;
    pub const RIGHT: u8 = 1;
    pub const MIDDLE: u8 = 2;
}

/// Maximum number of events in one message.
pub const MAX_EVENTS: usize = 64;

/// Maximum length of a text event in bytes.
pub const MAX_TEXT_EVENT_BYTES: usize = 256;

/// One input event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Moves the pointer to a position on the shared display. Coordinates
    /// are normalised: 0 is the left / top edge, 65535 the right / bottom.
    MouseMove { x: u16, y: u16 },
    /// Presses or releases a mouse button (see [`button`]).
    MouseButton { button: u8, down: bool },
    /// Turns the wheel. 120 units are one notch; positive `dy` scrolls up,
    /// positive `dx` scrolls right.
    MouseWheel { dx: i16, dy: i16 },
    /// Presses or releases a key, identified by its Windows virtual-key code.
    Key { vk: u16, down: bool },
    /// Types text that has no key of its own (other scripts, IME output).
    Text { text: String },
}

impl InputEvent {
    /// Whether the event is well-formed.
    pub fn is_valid(&self) -> bool {
        match self {
            InputEvent::MouseButton { button, .. } => *button <= button::MIDDLE,
            InputEvent::Key { vk, .. } => (1..=0xFE).contains(vk),
            InputEvent::Text { text } => {
                !text.is_empty()
                    && text.len() <= MAX_TEXT_EVENT_BYTES
                    && !text.chars().any(|c| c.is_control())
            }
            InputEvent::MouseMove { .. } | InputEvent::MouseWheel { .. } => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation() {
        assert!(InputEvent::MouseMove { x: 0, y: 65535 }.is_valid());
        assert!(
            InputEvent::MouseButton {
                button: button::MIDDLE,
                down: true
            }
            .is_valid()
        );
        assert!(
            !InputEvent::MouseButton {
                button: 3,
                down: true
            }
            .is_valid()
        );
        assert!(
            InputEvent::Key {
                vk: 0x41,
                down: true
            }
            .is_valid()
        );
        assert!(!InputEvent::Key { vk: 0, down: true }.is_valid());
        assert!(
            !InputEvent::Key {
                vk: 0xFF,
                down: true
            }
            .is_valid()
        );
        assert!(
            InputEvent::Text {
                text: "你好".into()
            }
            .is_valid()
        );
        assert!(
            !InputEvent::Text {
                text: String::new()
            }
            .is_valid()
        );
        assert!(
            !InputEvent::Text {
                text: "a\nb".into()
            }
            .is_valid()
        );
        assert!(
            !InputEvent::Text {
                text: "x".repeat(MAX_TEXT_EVENT_BYTES + 1)
            }
            .is_valid()
        );
    }
}
