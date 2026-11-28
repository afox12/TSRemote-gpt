//! Safe bridge from focus-scoped physical capture to remote input.

use tsremote_protocol::input::InputEvent;

#[derive(Default)]
pub struct KeyboardCapture(tsremote_platform::keyboard::KeyboardCapture);

impl KeyboardCapture {
    pub fn new() -> Self {
        Self(tsremote_platform::keyboard::KeyboardCapture::new())
    }
    pub fn set_active(&self, active: bool) {
        self.0.set_active(active);
    }
    pub fn set_waker(&self, ctx: eframe::egui::Context) {
        self.0
            .set_waker(std::sync::Arc::new(move || ctx.request_repaint()));
    }
    pub fn set_local_shortcuts(&self, shortcuts: &[u16]) {
        self.0.set_local_shortcuts(shortcuts);
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
    pub fn is_requested(&self) -> bool {
        self.0.is_requested()
    }
    pub fn is_disarmed(&self) -> bool {
        self.0.is_disarmed()
    }
    pub fn failed(&self) -> bool {
        self.0.failed()
    }
    pub fn take_events(&self) -> Vec<InputEvent> {
        self.0
            .take_events()
            .into_iter()
            .map(|key| InputEvent::Key {
                vk: key.vk,
                down: key.down,
            })
            .collect()
    }
    pub fn release(&self) -> Vec<InputEvent> {
        self.0
            .release()
            .into_iter()
            .map(|key| InputEvent::Key {
                vk: key.vk,
                down: key.down,
            })
            .collect()
    }
}
