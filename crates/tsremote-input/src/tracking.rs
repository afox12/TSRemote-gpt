//! Per-connection ownership and cleanup of accepted injected input.

use std::collections::{BTreeMap, BTreeSet};

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum HeldControl {
    Key(u16),
    Unicode(u16),
    Mouse(u8),
}

impl HeldControl {
    fn virtual_key(self) -> Option<u16> {
        match self {
            Self::Key(vk) => Some(vk),
            Self::Unicode(_) => None,
            Self::Mouse(button::LEFT) => Some(0x01),
            Self::Mouse(button::RIGHT) => Some(0x02),
            Self::Mouse(_) => Some(0x04),
        }
    }
}

/// An accepted down/up transition and its matching release record.
fn transitions(input: &INPUT) -> Vec<(HeldControl, bool, INPUT)> {
    if input.r#type == INPUT_KEYBOARD {
        // SAFETY: the INPUT type tag identifies the active union member.
        let mut record = unsafe { input.Anonymous.ki };
        let control = if record.dwFlags.0 & KEYEVENTF_UNICODE.0 != 0 {
            HeldControl::Unicode(record.wScan)
        } else {
            HeldControl::Key(record.wVk.0)
        };
        let down = record.dwFlags.0 & KEYEVENTF_KEYUP.0 == 0;
        record.dwFlags |= KEYEVENTF_KEYUP;
        return vec![(
            control,
            down,
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: record },
            },
        )];
    }
    if input.r#type != INPUT_MOUSE {
        return Vec::new();
    }
    // SAFETY: the INPUT type tag identifies the active union member.
    let record = unsafe { input.Anonymous.mi };
    let mut out = Vec::new();
    for (button, down_flag, up_flag) in [
        (button::LEFT, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        (button::RIGHT, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        (button::MIDDLE, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    ] {
        if record.dwFlags.0 & down_flag.0 != 0 {
            out.push((HeldControl::Mouse(button), true, mouse(up_flag, 0, 0, 0)));
        }
        if record.dwFlags.0 & up_flag.0 != 0 {
            out.push((HeldControl::Mouse(button), false, mouse(up_flag, 0, 0, 0)));
        }
    }
    out
}

/// Input owned by one desktop-agent connection. Only controls whose down
/// record Windows accepted are released. Controls already held before our
/// first down are excluded; this is not a global "release every key".
///
/// Windows cannot distinguish physical and injected state through
/// GetAsyncKeyState. Concurrent local use of the same control cannot be
/// perfectly separated without a low-level input hook.
pub struct InputInjector {
    held: BTreeMap<HeldControl, INPUT>,
    release_pending: bool,
    send: fn(&[INPUT]) -> InjectionReport,
    key_state: fn(u16) -> bool,
}

impl Default for InputInjector {
    fn default() -> Self {
        Self {
            held: BTreeMap::new(),
            release_pending: false,
            send: send_report,
            key_state: key_is_down,
        }
    }
}

impl InputInjector {
    fn accepted(&mut self, inputs: &[INPUT], sent: usize, already_down: &BTreeSet<HeldControl>) {
        // SendInput inserts records serially. Only its accepted prefix can
        // change ownership, including a partly expanded protocol event.
        for input in inputs.iter().take(sent) {
            for (control, down, release) in transitions(input) {
                if down {
                    if !already_down.contains(&control) {
                        self.held.entry(control).or_insert(release);
                    }
                } else {
                    self.held.remove(&control);
                }
            }
        }
    }

    /// Injects a batch and tracks exactly its accepted INPUT prefix.
    pub fn inject(
        &mut self,
        events: &[InputEvent],
        display: Option<DesktopRect>,
    ) -> InjectionReport {
        let inputs = match display {
            Some(display) => inputs_at(events, display),
            None => events.iter().flat_map(to_inputs).collect(),
        };
        if self.release_pending {
            let cleanup = self.release_all();
            if self.release_pending {
                return InjectionReport {
                    requested: inputs.len(),
                    sent: 0,
                    failure: cleanup.failure,
                };
            }
        }
        let mut already_down = BTreeSet::new();
        for input in &inputs {
            for (control, down, _) in transitions(input) {
                if down
                    && !self.held.contains_key(&control)
                    && control.virtual_key().is_some_and(|vk| (self.key_state)(vk))
                {
                    already_down.insert(control);
                }
            }
        }
        let report = (self.send)(&inputs);
        self.accepted(&inputs, report.sent, &already_down);
        report
    }

    /// Releases only controls this connection owns. Rejected releases stay
    /// pending for retry when the ordinary desktop accepts input again.
    pub fn release_all(&mut self) -> InjectionReport {
        let inputs: Vec<INPUT> = self.held.values().copied().collect();
        let report = (self.send)(&inputs);
        self.accepted(&inputs, report.sent, &BTreeSet::new());
        self.release_pending = !self.held.is_empty();
        report
    }

    /// Retries cleanup after StopCapture without releasing current input
    /// during an active control session.
    pub fn retry_release(&mut self) -> Option<InjectionReport> {
        self.release_pending.then(|| self.release_all())
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        let report = self.release_all();
        if report.failure.is_some() {
            tracing::warn!(
                remaining = self.held.len(),
                "Windows rejected cleanup of this connection's injected input"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    thread_local! {
        static SENT: RefCell<Vec<(HeldControl, bool)>> = const { RefCell::new(Vec::new()) };
        static NEXT_LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    // This backend records accepted records without calling SendInput.
    fn send_fake(inputs: &[INPUT]) -> InjectionReport {
        let sent = NEXT_LIMIT
            .with(|limit| limit.take().unwrap_or(inputs.len()))
            .min(inputs.len());
        SENT.with(|records| {
            records.borrow_mut().extend(
                inputs
                    .iter()
                    .take(sent)
                    .flat_map(transitions)
                    .map(|(control, down, _)| (control, down)),
            );
        });
        InjectionReport {
            requested: inputs.len(),
            sent,
            failure: classify_failure(inputs.len(), sent, 0, false),
        }
    }

    fn injector(key_state: fn(u16) -> bool) -> InputInjector {
        SENT.with(|records| records.borrow_mut().clear());
        NEXT_LIMIT.with(|limit| limit.set(None));
        InputInjector {
            held: BTreeMap::new(),
            release_pending: false,
            send: send_fake,
            key_state,
        }
    }

    fn key_event(vk: u16, down: bool) -> InputEvent {
        InputEvent::Key { vk, down }
    }
    fn recorded() -> Vec<(HeldControl, bool)> {
        SENT.with(|records| records.borrow().clone())
    }

    #[test]
    fn stop_and_connection_drop_release_only_owned_controls_once() {
        let mut input = injector(|_| false);
        input.inject(
            &[
                key_event(0x11, true),
                key_event(0x11, true),
                InputEvent::MouseButton {
                    button: button::LEFT,
                    down: true,
                },
                key_event(0x41, true),
                key_event(0x41, false),
            ],
            None,
        );
        assert_eq!(
            input.held.len(),
            2,
            "repeat down is one owned control; normal up clears A"
        );
        assert!(
            input.retry_release().is_none(),
            "active holds must not be released by polling"
        );
        let released = input.release_all(); // StopCapture
        assert_eq!((released.requested, released.sent), (2, 2));
        assert!(input.held.is_empty());
        drop(input); // Later disconnect must not repeat the releases.
        let count = |control| {
            recorded()
                .iter()
                .filter(|(got, down)| *got == control && !*down)
                .count()
        };
        assert_eq!(count(HeldControl::Key(0x11)), 1);
        assert_eq!(count(HeldControl::Mouse(button::LEFT)), 1);
        assert_eq!(count(HeldControl::Key(0x41)), 1);

        // An early return/disconnect without StopCapture uses the same guard.
        {
            let mut input = injector(|_| false);
            input.inject(
                &[
                    key_event(0x10, true),
                    InputEvent::MouseButton {
                        button: button::RIGHT,
                        down: true,
                    },
                ],
                None,
            );
        }
        let got = recorded();
        assert!(got.contains(&(HeldControl::Key(0x10), false)));
        assert!(got.contains(&(HeldControl::Mouse(button::RIGHT), false)));
    }

    #[test]
    fn partial_success_tracks_records_including_half_a_unicode_event() {
        let mut input = injector(|_| false);
        NEXT_LIMIT.with(|limit| limit.set(Some(1)));
        let report = input.inject(&[InputEvent::Text { text: "你".into() }], None);
        assert_eq!((report.requested, report.sent), (2, 1));
        assert!(input.held.contains_key(&HeldControl::Unicode('你' as u16)));
        input.release_all();
        assert_eq!(
            recorded(),
            vec![
                (HeldControl::Unicode('你' as u16), true),
                (HeldControl::Unicode('你' as u16), false)
            ]
        );

        NEXT_LIMIT.with(|limit| limit.set(Some(0)));
        input.inject(&[key_event(0x42, true)], None);
        assert!(
            input.held.is_empty(),
            "a rejected down must not become owned"
        );
        NEXT_LIMIT.with(|limit| limit.set(Some(1)));
        input.inject(&[key_event(0x11, true), key_event(0x41, true)], None);
        assert_eq!(input.held.len(), 1);
        assert!(input.held.contains_key(&HeldControl::Key(0x11)));
        input.release_all();
        assert!(
            !recorded()
                .iter()
                .any(|(control, _)| *control == HeldControl::Key(0x41))
        );
    }

    #[test]
    fn controls_held_before_remote_down_are_not_cleanup_owned() {
        let mut input = injector(|vk| vk == 0x11 || vk == 0x01);
        input.inject(
            &[
                key_event(0x11, true),
                key_event(0x42, true),
                InputEvent::MouseButton {
                    button: button::LEFT,
                    down: true,
                },
            ],
            None,
        );
        assert_eq!(input.held.len(), 1);
        input.release_all();
        assert!(recorded().contains(&(HeldControl::Key(0x42), false)));
        assert!(!recorded().contains(&(HeldControl::Key(0x11), false)));
        assert!(!recorded().contains(&(HeldControl::Mouse(button::LEFT), false)));
    }

    #[test]
    fn rejected_cleanup_is_retained_and_new_input_waits_for_it() {
        let mut input = injector(|_| false);
        input.inject(&[key_event(0x41, true)], None);
        NEXT_LIMIT.with(|limit| limit.set(Some(0)));
        assert!(input.release_all().failure.is_some());
        assert!(input.release_pending);
        NEXT_LIMIT.with(|limit| limit.set(Some(0)));
        assert_eq!(input.inject(&[key_event(0x42, true)], None).sent, 0);
        assert!(
            !recorded()
                .iter()
                .any(|(control, _)| *control == HeldControl::Key(0x42))
        );
        assert_eq!(input.retry_release().unwrap().sent, 1);
        assert!(!input.release_pending);
        assert!(input.retry_release().is_none());
        assert_eq!(input.inject(&[key_event(0x42, true)], None).sent, 1);
    }
}
