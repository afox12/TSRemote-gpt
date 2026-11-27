//! Keyboard and mouse injection with `SendInput`.
//!
//! Runs in the desktop agent, in the session of the logged-on user. Limits
//! that come from Windows itself:
//!
//! * a process that is not elevated cannot send input to windows of
//!   elevated programs (UIPI), and nobody can type into the secure desktop
//!   (UAC prompt, lock screen) from a user session;
//! * pointer positions refer to the primary display.

#[cfg(not(windows))]
compile_error!("TS Remote targets Windows 10/11 only");

use tsremote_protocol::input::{InputEvent, button};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};

/// Makes the process see real pixels instead of scaled coordinates. Call
/// once at start-up, before any window or capture is created. Without it,
/// pointer positions and screen sizes are wrong on scaled displays.
pub fn enable_dpi_awareness() {
    // SAFETY: no preconditions; fails harmlessly when already set.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Keys that live on the "extended" part of the keyboard. Without the flag
/// Windows would treat, for example, the arrow keys as numeric keypad keys.
fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // Page Up/Down, End, Home, arrows
            | 0x2D | 0x2E // Insert, Delete
            | 0x5B..=0x5D // Windows keys, Menu
            | 0x6F // numeric keypad divide
            | 0x90 // Num Lock
            | 0xA3 | 0xA5 // right Ctrl, right Alt
    )
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Translates one event into the Windows input records that perform it.
/// Invalid events translate to nothing.
pub fn to_inputs(event: &InputEvent) -> Vec<INPUT> {
    if !event.is_valid() {
        return Vec::new();
    }
    match event {
        InputEvent::MouseMove { x, y } => {
            vec![mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                i32::from(*x),
                i32::from(*y),
                0,
            )]
        }
        InputEvent::MouseButton {
            button: which,
            down,
        } => {
            let flags = match (*which, *down) {
                (button::LEFT, true) => MOUSEEVENTF_LEFTDOWN,
                (button::LEFT, false) => MOUSEEVENTF_LEFTUP,
                (button::RIGHT, true) => MOUSEEVENTF_RIGHTDOWN,
                (button::RIGHT, false) => MOUSEEVENTF_RIGHTUP,
                (_, true) => MOUSEEVENTF_MIDDLEDOWN,
                (_, false) => MOUSEEVENTF_MIDDLEUP,
            };
            vec![mouse(flags, 0, 0, 0)]
        }
        InputEvent::MouseWheel { dx, dy } => {
            let mut out = Vec::new();
            if *dy != 0 {
                out.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, i32::from(*dy)));
            }
            if *dx != 0 {
                out.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, i32::from(*dx)));
            }
            out
        }
        InputEvent::Key { vk, down } => {
            // SAFETY: no preconditions.
            let scan = unsafe { MapVirtualKeyW(u32::from(*vk), MAPVK_VK_TO_VSC) } as u16;
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if !*down {
                flags |= KEYEVENTF_KEYUP;
            }
            if is_extended(*vk) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            vec![key(*vk, scan, flags)]
        }
        InputEvent::Text { text } => text
            .encode_utf16()
            .flat_map(|unit| {
                [
                    key(0, unit, KEYEVENTF_UNICODE),
                    key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                ]
            })
            .collect(),
    }
}

/// Performs the events on the desktop of the calling process. Returns the
/// number of input records Windows accepted.
pub fn inject(events: &[InputEvent]) -> usize {
    let inputs: Vec<INPUT> = events.iter().flat_map(to_inputs).collect();
    if inputs.is_empty() {
        return 0;
    }
    // SAFETY: `inputs` is a slice of fully initialised INPUT records.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    if sent != inputs.len() {
        tracing::debug!(
            sent,
            total = inputs.len(),
            "Windows did not accept all input events"
        );
    }
    sent
}

/// Whether Windows currently considers the key with this virtual-key code
/// to be held down on the desktop of the calling process.
pub fn key_is_down(vk: u16) -> bool {
    // SAFETY: no preconditions.
    let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
    state < 0
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
    };

    use super::*;

    fn mouse_of(input: &INPUT) -> MOUSEINPUT {
        assert_eq!(input.r#type, INPUT_MOUSE);
        // SAFETY: the type tag says the union holds a mouse record.
        unsafe { input.Anonymous.mi }
    }

    fn key_of(input: &INPUT) -> KEYBDINPUT {
        assert_eq!(input.r#type, INPUT_KEYBOARD);
        // SAFETY: the type tag says the union holds a keyboard record.
        unsafe { input.Anonymous.ki }
    }

    #[test]
    fn mouse_events_translate() {
        let moved = to_inputs(&InputEvent::MouseMove { x: 100, y: 65535 });
        let m = mouse_of(&moved[0]);
        assert_eq!((m.dx, m.dy), (100, 65535));
        assert_eq!(m.dwFlags, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE);

        let cases = [
            (button::LEFT, true, MOUSEEVENTF_LEFTDOWN),
            (button::LEFT, false, MOUSEEVENTF_LEFTUP),
            (button::RIGHT, true, MOUSEEVENTF_RIGHTDOWN),
            (button::MIDDLE, false, MOUSEEVENTF_MIDDLEUP),
        ];
        for (which, down, flags) in cases {
            let inputs = to_inputs(&InputEvent::MouseButton {
                button: which,
                down,
            });
            assert_eq!(mouse_of(&inputs[0]).dwFlags, flags);
        }

        let wheel = to_inputs(&InputEvent::MouseWheel { dx: 120, dy: -240 });
        assert_eq!(wheel.len(), 2);
        assert_eq!(mouse_of(&wheel[0]).dwFlags, MOUSEEVENTF_WHEEL);
        assert_eq!(mouse_of(&wheel[0]).mouseData as i32, -240);
        assert_eq!(mouse_of(&wheel[1]).dwFlags, MOUSEEVENTF_HWHEEL);
        assert!(to_inputs(&InputEvent::MouseWheel { dx: 0, dy: 0 }).is_empty());
    }

    #[test]
    fn key_events_translate() {
        let a = key_of(
            &to_inputs(&InputEvent::Key {
                vk: 0x41,
                down: true,
            })[0],
        );
        assert_eq!(a.wVk, VIRTUAL_KEY(0x41));
        assert_eq!(a.wScan, 0x1E, "scan code of the A key");
        assert_eq!(a.dwFlags, KEYBD_EVENT_FLAGS(0));

        let up = key_of(
            &to_inputs(&InputEvent::Key {
                vk: 0x41,
                down: false,
            })[0],
        );
        assert_eq!(up.dwFlags, KEYEVENTF_KEYUP);

        // Arrow keys carry the extended flag.
        let left = key_of(
            &to_inputs(&InputEvent::Key {
                vk: 0x25,
                down: true,
            })[0],
        );
        assert_eq!(left.dwFlags, KEYEVENTF_EXTENDEDKEY);
    }

    #[test]
    fn text_becomes_unicode_key_strokes() {
        let inputs = to_inputs(&InputEvent::Text {
            text: "é你".into()
        });
        assert_eq!(inputs.len(), 4);
        let first = key_of(&inputs[0]);
        assert_eq!((first.wVk, first.wScan), (VIRTUAL_KEY(0), 'é' as u16));
        assert_eq!(first.dwFlags, KEYEVENTF_UNICODE);
        assert_eq!(
            key_of(&inputs[1]).dwFlags,
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
        );
        assert_eq!(key_of(&inputs[2]).wScan, '你' as u16);
    }

    #[test]
    fn invalid_events_do_nothing() {
        assert!(to_inputs(&InputEvent::Key { vk: 0, down: true }).is_empty());
        assert!(
            to_inputs(&InputEvent::MouseButton {
                button: 9,
                down: true
            })
            .is_empty()
        );
        assert_eq!(
            inject(&[InputEvent::Text {
                text: String::new()
            }]),
            0
        );
        assert_eq!(inject(&[]), 0);
    }

    /// Real injection, chosen to be harmless: the pointer is "moved" to the
    /// place where it already is.
    #[test]
    fn injecting_a_pointer_move_reaches_windows() {
        let mut before = POINT::default();
        // SAFETY: the out pointer refers to a live value.
        if unsafe { GetCursorPos(&mut before) }.is_err() {
            println!("skipped: no pointer in this session");
            return;
        }
        // SAFETY: no preconditions.
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        if w <= 1 || h <= 1 || before.x < 0 || before.y < 0 || before.x >= w || before.y >= h {
            println!("skipped: the pointer is not on the primary display");
            return;
        }
        let x = ((i64::from(before.x) * 65535 + i64::from(w - 1) / 2) / i64::from(w - 1)) as u16;
        let y = ((i64::from(before.y) * 65535 + i64::from(h - 1) / 2) / i64::from(h - 1)) as u16;
        assert_eq!(inject(&[InputEvent::MouseMove { x, y }]), 1);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut after = POINT::default();
        // SAFETY: as above.
        unsafe { GetCursorPos(&mut after) }.unwrap();
        // The user may be moving the mouse; allow a small distance.
        let moved = (after.x - before.x).abs().max((after.y - before.y).abs());
        println!(
            "pointer at ({}, {}) -> ({}, {}) on {w}x{h}",
            before.x, before.y, after.x, after.y
        );
        assert!(moved <= 40, "the pointer jumped by {moved} pixels");
    }
}
