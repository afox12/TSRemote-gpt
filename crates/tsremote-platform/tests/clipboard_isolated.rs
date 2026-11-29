//! The clipboard functions against a real Windows clipboard that is not the
//! user's.
//!
//! Every window station has a clipboard of its own. This test creates (or
//! re-opens) a non-interactive window station with one desktop, moves itself
//! there and works on that clipboard, so whatever the person at this machine
//! has copied stays untouched. It is a test binary of its own because the window station of
//! a process is shared by all its threads.

use tsremote_platform::clipboard::{self, TextWatcher};
use windows::Win32::System::DataExchange::{CloseClipboard, GetOpenClipboardWindow, OpenClipboard};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CloseWindowStation, CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS,
    GetProcessWindowStation, HDESK, SetProcessWindowStation, SetThreadDesktop,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{PCWSTR, w};

/// `WINSTA_ALL_ACCESS`.
const WINSTA_ALL_ACCESS: u32 = 0x37F;
/// `GENERIC_ALL`.
const GENERIC_ALL: u32 = 0x1000_0000;

#[test]
fn text_and_watcher_on_a_private_clipboard() {
    // SAFETY: plain calls with valid arguments. The handles are closed at
    // the end; the process returns to its original window station first.
    let (original, station, desktop) = unsafe {
        let original = GetProcessWindowStation().expect("the current window station");
        // No name: Windows picks a unique one.
        let station = CreateWindowStationW(PCWSTR::null(), 0, WINSTA_ALL_ACCESS, None)
            .expect("a private window station");
        SetProcessWindowStation(station).expect("switching to the private window station");
        let desktop = CreateDesktopW(
            w!("tsremote-test"),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            GENERIC_ALL,
            None,
        )
        .expect("a desktop in the private window station");
        SetThreadDesktop(desktop).expect("attaching this thread to the private desktop");
        (original, station, desktop)
    };

    // Windows names an unnamed window station after the logon session, so
    // an earlier run in the same logon session may have used this one.
    clipboard::clear().unwrap();
    assert!(clipboard::is_empty());
    assert_eq!(clipboard::read_text(1024).unwrap(), None);

    let text = "TS Remote clipboard test: 你好, καλημέρα, 🙂\r\nsecond line";
    let first = clipboard::sequence();
    clipboard::write_text(text).unwrap();
    assert_ne!(
        clipboard::sequence(),
        first,
        "the sequence number must change"
    );
    assert!(!clipboard::is_empty());
    assert_eq!(clipboard::read_text(1024).unwrap().as_deref(), Some(text));
    // Text above the limit is not returned at all.
    assert_eq!(clipboard::read_text(10).unwrap(), None);
    // A limit that fits the characters but not their UTF-8 form.
    assert_eq!(clipboard::read_text(text.len() - 1).unwrap(), None);
    assert_eq!(
        clipboard::read_text(text.len()).unwrap().as_deref(),
        Some(text)
    );

    // Large text survives unchanged.
    let large = "0123456789abcdef".repeat(16 * 1024);
    clipboard::write_text(&large).unwrap();
    assert_eq!(
        clipboard::read_text(large.len()).unwrap().as_deref(),
        Some(large.as_str())
    );

    clipboard::clear().unwrap();
    assert!(clipboard::is_empty());
    assert_eq!(clipboard::read_text(1024).unwrap(), None);

    // The watcher reports what is copied locally, once, and never what it
    // put on the clipboard itself.
    clipboard::write_text("already there").unwrap();
    let mut watcher = TextWatcher::new(1024);
    assert_eq!(watcher.poll(), None, "existing content is not reported");
    assert_eq!(
        watcher.snapshot().unwrap().as_deref(),
        Some("already there"),
        "explicit paste includes text copied before the viewer was focused"
    );
    assert_eq!(watcher.poll(), None, "paste snapshot must not echo");
    clipboard::write_text("copied locally").unwrap();
    assert_eq!(watcher.poll().as_deref(), Some("copied locally"));
    assert_eq!(watcher.poll(), None);
    clipboard::write_text("copied locally").unwrap();
    assert_eq!(watcher.poll(), None, "the same text is not sent twice");
    watcher.apply("from the other device").unwrap();
    assert_eq!(watcher.poll(), None, "applied text must not echo");
    assert_eq!(
        clipboard::read_text(1024).unwrap().as_deref(),
        Some("from the other device")
    );
    clipboard::write_text("from the other device").unwrap();
    assert_eq!(watcher.poll(), None);
    clipboard::write_text("copied again").unwrap();
    assert_eq!(watcher.poll().as_deref(), Some("copied again"));

    // A different thread owns this private clipboard beyond the normal
    // retry window. Failure must not consume the change or block a write
    // forever: once ownership is released the same sequence can be read.
    clipboard::write_text("copied while clipboard is busy").unwrap();
    let changed = clipboard::sequence();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let desktop_handle = desktop.0 as usize;
    let holder = std::thread::spawn(move || {
        // SAFETY: the private desktop stays open until after this thread
        // joins. A message-only window gives this holder a distinct owner;
        // NULL would let another OpenClipboard(NULL) share its open state.
        let owner = unsafe {
            SetThreadDesktop(HDESK(desktop_handle as *mut _)).unwrap();
            let owner = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("TS Remote private clipboard holder"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .unwrap();
            OpenClipboard(Some(owner)).unwrap();
            owner
        };
        ready_tx.send(owner.0 as usize).unwrap();
        let _ = release_rx.recv();
        // SAFETY: this thread owns both the open clipboard and its window.
        unsafe {
            CloseClipboard().unwrap();
            DestroyWindow(owner).unwrap();
        }
    });
    let owner = ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    // SAFETY: this query only observes the holder's live message window.
    assert_eq!(
        unsafe { GetOpenClipboardWindow() }.unwrap().0 as usize,
        owner
    );
    assert_eq!(watcher.poll(), None);
    assert_eq!(watcher.try_poll(), None);
    assert!(watcher.try_apply("remote update after contention").is_err());
    assert_eq!(clipboard::sequence(), changed);
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(
        watcher.try_poll().as_deref(),
        Some("copied while clipboard is busy")
    );
    watcher.try_apply("remote update after contention").unwrap();
    assert_eq!(
        clipboard::read_text(1024).unwrap().as_deref(),
        Some("remote update after contention")
    );
    assert_eq!(
        watcher.try_poll(),
        None,
        "a retried remote update must not echo"
    );

    // Too long for this watcher: neither applied nor reported.
    assert!(watcher.apply(&"x".repeat(2000)).is_err());
    clipboard::write_text(&"y".repeat(2000)).unwrap();
    assert_eq!(watcher.poll(), None);
    // Two watchers on one clipboard (both devices on one machine) settle
    // instead of sending the same text back and forth.
    let mut other = TextWatcher::new(1024);
    clipboard::write_text("shared").unwrap();
    let reported = watcher.poll().expect("reported once");
    other.apply(&reported).unwrap();
    assert_eq!(watcher.poll(), None);
    assert_eq!(other.poll(), None);

    clipboard::clear().unwrap();

    // SAFETY: the handles were created above; nothing else uses them.
    unsafe {
        SetProcessWindowStation(original).expect("returning to the original window station");
        let _ = CloseDesktop(desktop);
        let _ = CloseWindowStation(station);
    }
}
