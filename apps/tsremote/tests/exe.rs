//! Tests of the real `tsremote.exe`: one file, started in its different
//! roles as separate processes.
//!
//! The service runs in console mode on the loopback interface, so nothing
//! here needs administrator rights, Tailscale or a second machine - and
//! nothing here says anything about those.

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_tsremote");

fn unique(tag: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A service process in console mode, stopped and cleaned up on drop.
struct Service {
    child: Child,
    instance: String,
    dir: PathBuf,
    port: u16,
}

impl Service {
    fn start(tag: &str, agent: bool) -> Self {
        Self::start_with(tag, agent, &[])
    }

    /// Starts a service with extra environment variables, which its
    /// desktop agent inherits.
    fn start_with(tag: &str, agent: bool, env: &[(&str, &std::ffi::OsStr)]) -> Self {
        let instance = unique(tag);
        let dir = std::env::temp_dir().join(format!("tsremote-exe-{instance}"));
        let port = free_port();
        let mut command = Command::new(EXE);
        command
            .args(["--instance", &instance, "service", "console", "--loopback"])
            .args(["--port", &port.to_string()])
            .arg("--data-dir")
            .arg(&dir);
        if !agent {
            command.arg("--no-agent");
        }
        for (name, value) in env {
            command.env(name, value);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("tsremote.exe starts");
        let service = Self {
            child,
            instance,
            dir,
            port,
        };
        service.wait_until("the service answers", |s| {
            s.tool(&["status"]).status.success()
        });
        service
    }

    /// Runs the command line tool against this service.
    fn tool(&self, args: &[&str]) -> Output {
        Command::new(EXE)
            .args(["--instance", &self.instance])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("tsremote.exe runs")
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let output = self.tool(&all);
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }

    fn wait_until(&self, what: &str, check: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !check(self) {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// Asks the service to stop and returns its exit code.
    fn shutdown(&mut self) -> Option<i32> {
        assert!(self.tool(&["shutdown"]).status.success());
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < deadline, "the service did not exit");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn duplicate_main_windows_exit_and_signal_the_existing_tray_owner() {
    let instance = unique("main-window");
    let sid = tsremote_platform::security::current_user_sid().unwrap();
    let name = format!(r"Local\tsremote-main-window-{sid}-{instance}");
    let descriptor = format!("D:P(A;;GA;;;SY)(A;;0x00100002;;;{sid})S:(ML;;NW;;;ME)");
    let owner = tsremote_platform::instance::WindowActivation::claim(&name, &descriptor, false)
        .unwrap()
        .unwrap();
    for background in [true, true, false, false] {
        let mut command = Command::new(EXE);
        command.args(["--instance", &instance]);
        if background {
            command.arg("--background");
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("a duplicate main window stayed alive");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success());
        assert_eq!(owner.take_show_request(), !background);
    }
}

#[test]
fn concurrent_console_launches_keep_one_daemon_without_touching_losers_data() {
    use std::sync::{Arc, Barrier};

    let instance = unique("singleton");
    let root = std::env::temp_dir().join(format!("tsremote-exe-{instance}"));
    let port = free_port();
    let barrier = Arc::new(Barrier::new(4));
    let launches: Vec<_> = (0..4)
        .map(|index| {
            let instance = instance.clone();
            let dir = root.join(index.to_string());
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let child = Command::new(EXE)
                    .args([
                        "--instance",
                        &instance,
                        "service",
                        "console",
                        "--loopback",
                        "--no-agent",
                    ])
                    .args(["--port", &port.to_string()])
                    .arg("--data-dir")
                    .arg(&dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                Service {
                    child,
                    instance,
                    dir,
                    port,
                }
            })
        })
        .collect();
    let mut candidates: Vec<_> = launches
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    candidates[0].wait_until("one concurrently started daemon to answer", |service| {
        service.tool(&["status"]).status.success()
    });
    let status = candidates[0].json(&["status"]);
    let owner = status["process_id"].as_u64().unwrap() as u32;
    let winner = candidates
        .iter()
        .position(|service| service.child.id() == owner)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    for (index, service) in candidates.iter_mut().enumerate() {
        if index == winner {
            continue;
        }
        loop {
            if let Some(status) = service.child.try_wait().unwrap() {
                assert_eq!(
                    status.code(),
                    Some(1),
                    "a duplicate daemon should be refused"
                );
                break;
            }
            assert!(Instant::now() < deadline, "duplicate daemon remained alive");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !service.dir.join("secure").exists(),
            "duplicate created secure data before claiming its instance"
        );
    }
    assert!(candidates[winner].child.try_wait().unwrap().is_none());
    assert_eq!(candidates[winner].json(&["status"])["process_id"], owner);
    // Even after control-client connections open and close, a late duplicate
    // cannot steal the instance or rewrite its pairing identity.
    let duplicate_dir = root.join("late");
    let duplicate_child = Command::new(EXE)
        .args([
            "--instance",
            &instance,
            "service",
            "console",
            "--loopback",
            "--no-agent",
        ])
        .args(["--port", &port.to_string()])
        .arg("--data-dir")
        .arg(&duplicate_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut duplicate = Service {
        child: duplicate_child,
        instance: instance.clone(),
        dir: duplicate_dir.clone(),
        port,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = duplicate.child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(1));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "late duplicate daemon remained alive"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!duplicate_dir.join("secure").exists());
    assert_eq!(candidates[winner].shutdown(), Some(0));
    drop(duplicate);
    drop(candidates);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn one_file_runs_as_service_agent_and_command_line_tool() {
    let mut service = Service::start("roles", true);

    // The service started the desktop agent - the same file, as a second
    // process - and accepted it on the agent pipe.
    service.wait_until("the agent attaches", |s| {
        s.json(&["status"])["agent"]["state"] == "connected"
    });
    let status = service.json(&["status"]);
    assert_eq!(status["mode"], "console");
    assert_eq!(status["bind"], "loopback");
    assert_eq!(status["listener"]["state"], "listening");
    let agent_pid = status["agent"]["process_id"].as_u64().unwrap();
    let service_pid = status["process_id"].as_u64().unwrap();
    assert_eq!(service_pid, u64::from(service.child.id()));
    assert_ne!(
        agent_pid, service_pid,
        "service and agent are separate processes"
    );
    assert!(
        status["agent"]["desktop"]["monitor_count"]
            .as_u64()
            .is_some()
    );

    // Plain text output reaches a redirected stdout although the program is
    // built for the GUI subsystem.
    let plain = service.tool(&["status"]);
    assert!(
        text(&plain).contains("Desktop agent    connected"),
        "{}",
        text(&plain)
    );

    // The agent exits together with the service.
    assert_eq!(service.shutdown(), Some(0));
    let gone = Instant::now() + Duration::from_secs(10);
    loop {
        let listed = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {agent_pid}"), "/NH"])
            .output()
            .unwrap();
        if !String::from_utf8_lossy(&listed.stdout).contains(&agent_pid.to_string()) {
            break;
        }
        assert!(
            Instant::now() < gone,
            "the agent process {agent_pid} is still running"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn a_control_connection_without_its_own_view_cannot_install_a_remote_display() {
    use tsremote_ipc::client::ClientError;
    use tsremote_ipc::control::{Request, Response};

    let service = Service::start("install-view-owner", false);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let timeout = Duration::from_secs(5);
        let pipe = tsremote_core::paths::control_pipe_name(Some(&service.instance));
        let client = tsremote_ipc::ControlClient::connect(&pipe, timeout)
            .await
            .unwrap();
        // No remote session exists, so even a broken connection gate cannot
        // reach an installer. The exact denial proves the connection's own
        // view is checked before global session state is consulted.
        let error = client
            .call(
                Request::InstallVirtualDisplay { local_id: u64::MAX },
                timeout,
            )
            .await
            .unwrap_err();
        let ClientError::Service(error) = error else {
            panic!("the service did not report the refusal: {error}");
        };
        assert_eq!(error.kind, "access_denied");
        assert!(
            error
                .message
                .contains("this control client has no active remote view")
        );
        assert!(matches!(
            client.call(Request::GetStatus, timeout).await.unwrap(),
            Response::Status(_)
        ));
    });
}

#[test]
fn two_services_pair_and_exchange_messages_through_the_command_line() {
    let a = Service::start("pair-a", false);
    let b = Service::start("pair-b", false);

    // Exit code 2: the service answered with an error.
    let refused = b.tool(&["connect", &a.address()]);
    assert_eq!(refused.status.code(), Some(2), "{}", text(&refused));
    assert!(text(&refused).contains("not paired"), "{}", text(&refused));

    let code = a.json(&["pair"])["code"].as_str().unwrap().replace(' ', "");
    let connected = b.tool(&[
        "connect",
        &a.address(),
        "--pair",
        &code,
        "-m",
        "hello from b",
    ]);
    assert!(connected.status.success(), "{}", text(&connected));
    assert!(text(&connected).contains("Connected."));

    a.wait_until("the message arrives", |s| {
        s.json(&["sessions"])
            .as_array()
            .is_some_and(|list| list.len() == 1 && list[0]["texts_received"] == 1)
    });
    let incoming = a.json(&["sessions"])[0]["local_id"]
        .as_u64()
        .unwrap()
        .to_string();
    assert!(
        a.tool(&["send", &incoming, "hello from a"])
            .status
            .success()
    );
    b.wait_until("the reply arrives", |s| {
        s.json(&["sessions"])[0]["texts_received"] == 1
    });

    let ping = b.json(&["ping", &a.address(), "-c", "3"]);
    assert!(ping["rtt"]["samples"].as_u64().unwrap() >= 3, "{ping}");

    let trusted = a.json(&["trusted"]);
    let device = trusted[0]["device_id"].as_str().unwrap().to_owned();
    assert!(a.tool(&["revoke", &device]).status.success());
    b.wait_until("the session ends", |s| {
        s.json(&["sessions"]).as_array().unwrap().is_empty()
    });
    assert_eq!(b.tool(&["connect", &a.address()]).status.code(), Some(2));
}

#[test]
fn command_line_errors_have_distinct_exit_codes() {
    // No service is listening for this instance: exit code 1 and a hint.
    let instance = unique("nobody");
    let output = Command::new(EXE)
        .args(["--instance", &instance, "status"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output).contains("tsremote service console"),
        "{}",
        text(&output)
    );

    // The Windows service entry point refuses to run by hand.
    let output = Command::new(EXE)
        .args(["service", "run"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output).contains("Windows starts it"),
        "{}",
        text(&output)
    );

    // Help and version work and name the single program.
    let output = Command::new(EXE)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(text(&output).starts_with("tsremote "), "{}", text(&output));
    let help = Command::new(EXE)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let help = text(&help);
    for word in [
        "status",
        "devices",
        "connect",
        "pair",
        "service",
        "diagnostics",
    ] {
        assert!(help.contains(word), "help lacks {word}: {help}");
    }
    // Internal roles are not advertised as commands.
    assert!(
        !help
            .lines()
            .any(|line| line.trim_start().starts_with("agent")),
        "{help}"
    );
}

/// Remote desktop from end to end with the real program: device B asks
/// device A for its screen, receives pictures of this machine's real desktop
/// that decode, and a key B presses is pressed on A's desktop.
///
/// Both devices are processes on this machine talking over the loopback
/// interface. This says nothing about two machines, Tailscale or a real
/// network.
#[test]
fn one_instance_views_and_controls_the_desktop_of_the_other() {
    use tsremote_ipc::control::{Request, Response};
    use tsremote_protocol::input::InputEvent;

    if let Err(e) = tsremote_capture_probe() {
        assert!(
            std::env::var_os("TSREMOTE_REQUIRE_DISPLAY").is_none(),
            "no desktop to capture: {e}"
        );
        eprintln!("skipped: no desktop to capture ({e})");
        return;
    }

    let a = Service::start("screen-a", true);
    let b = Service::start("screen-b", false);
    a.wait_until("the agent attaches", |s| {
        s.json(&["status"])["agent"]["state"] == "connected"
    });
    let code = a.json(&["pair"])["code"].as_str().unwrap().replace(' ', "");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let timeout = Duration::from_secs(30);
        let pipe = tsremote_core::paths::control_pipe_name(Some(&b.instance));
        let client = tsremote_ipc::ControlClient::connect(&pipe, Duration::from_secs(5))
            .await
            .unwrap();
        let connect = Request::Connect {
            target: a.address(),
            pairing_code: Some(code),
        };
        let Response::Session(session) = client.call(connect, timeout).await.unwrap() else {
            panic!("no session");
        };
        let local_id = session.session.local_id;

        // ---- the screen
        let mut video = client.take_video().await.unwrap();
        let mut events = client.subscribe(timeout).await.unwrap();
        let start = Request::StartVideo {
            local_id,
            display: 0,
            max_width: 1280,
            fps: 30,
            bitrate_kbps: 3000,
        };
        client.call(start.clone(), timeout).await.unwrap();

        let mut decoder = tsremote_codec::H264Decoder::new().unwrap();
        let mut rgba = Vec::new();
        let (mut received, mut shown) = (0u32, 0u32);
        let started = Instant::now();
        // A desktop on which nothing happens produces no pictures. Asking
        // again makes the device send one that decodes on its own.
        while received < 20 {
            assert!(
                started.elapsed() < Duration::from_secs(40),
                "only {received} picture(s) arrived"
            );
            let Ok(next) = tokio::time::timeout(Duration::from_millis(300), video.recv()).await
            else {
                client.call(start.clone(), timeout).await.unwrap();
                continue;
            };
            let (of, frame) = match next.expect("the picture channel stays open") {
                tsremote_ipc::media::VideoDelivery::Picture(of, frame) => (of, frame),
                tsremote_ipc::media::VideoDelivery::Recover(_) => {
                    client.call(start.clone(), timeout).await.unwrap();
                    continue;
                }
            };
            assert_eq!(of, local_id);
            if received == 0 {
                assert!(frame.keyframe, "the first picture must decode on its own");
            }
            received += 1;
            assert!(frame.width <= 1280 && frame.width >= 320, "{}", frame.width);
            for picture in decoder.decode(&frame.data, frame.timestamp_us).unwrap() {
                picture.to_rgba(u32::from(frame.width), u32::from(frame.height), &mut rgba);
                assert_eq!(
                    rgba.len(),
                    usize::from(frame.width) * usize::from(frame.height) * 4
                );
                // A real desktop is not one flat colour.
                let first = &rgba[..3];
                assert!(
                    rgba.chunks(4).step_by(97).any(|p| &p[..3] != first),
                    "the picture is blank"
                );
                shown += 1;
            }
        }
        assert!(shown >= 10, "only {shown} of {received} pictures decoded");

        // ---- the device described its screen: displays and pointer.
        let described = async {
            loop {
                match events.recv().await.expect("the event channel stays open") {
                    tsremote_ipc::Event::Session(tsremote_session::SessionEvent::ScreenInfo {
                        local_id: of,
                        info,
                    }) if of == local_id => break info,
                    _ => {}
                }
            }
        };
        let info = tokio::time::timeout(Duration::from_secs(10), described)
            .await
            .expect("a description of the remote screen");
        assert_eq!(info.display, 0);
        assert!(!info.displays.is_empty());
        let display_count = info.displays.len();

        // ---- the keyboard: F24 exists on no keyboard and does nothing.
        const VK_F24: u16 = 0x87;
        assert!(!tsremote_input::key_is_down(VK_F24));
        let press = |down| Request::Input {
            local_id,
            events: vec![InputEvent::Key { vk: VK_F24, down }],
        };
        client.call(press(true), timeout).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !tsremote_input::key_is_down(VK_F24) {
            assert!(Instant::now() < deadline, "the key press did not arrive");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        client.call(press(false), timeout).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while tsremote_input::key_is_down(VK_F24) {
            assert!(Instant::now() < deadline, "the key release did not arrive");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // ---- the sound. A tone 66 dB below full scale - too quiet to hear -
        // is played on this machine's output; the agent of A captures and
        // encodes what the machine plays, and B receives frames that decode.
        match tsremote_audio::Player::new() {
            Err(e) => eprintln!("sound part skipped: {e}"),
            Ok(mut player) => {
                let mut frames = client.take_audio().await.unwrap();
                let switch = |enabled| Request::SetAudio { local_id, enabled };
                client.call(switch(true), timeout).await.unwrap();
                let mut decoder = tsremote_codec::aac::AacDecoder::new().unwrap();
                let (mut received, mut samples, mut position) = (0u32, 0usize, 0usize);
                let mut last_sequence = 0u32;
                let started = Instant::now();
                while received < 40 {
                    assert!(
                        started.elapsed() < Duration::from_secs(20),
                        "only {received} sound frame(s) arrived"
                    );
                    if player.queued() < 4800 {
                        let pcm: Vec<i16> = (position..position + 4800)
                            .flat_map(|n| {
                                let phase =
                                    2.0 * std::f32::consts::PI * 3000.0 * n as f32 / 48_000.0;
                                let value = (phase.sin() * 16.0) as i16;
                                [value, value]
                            })
                            .collect();
                        position += player.write(&pcm).unwrap();
                    }
                    let Ok(next) =
                        tokio::time::timeout(Duration::from_millis(20), frames.recv()).await
                    else {
                        continue;
                    };
                    let (of, sequence, data) = next.expect("the sound channel stays open");
                    assert_eq!(of, local_id);
                    assert!(sequence > last_sequence, "sound frames out of order");
                    last_sequence = sequence;
                    received += 1;
                    samples += decoder.decode(&data).unwrap().len();
                }
                assert!(samples >= 20 * 1024 * 2, "only {samples} samples decoded");
                // Switched off, the stream ends.
                client.call(switch(false), timeout).await.unwrap();
                tokio::time::sleep(Duration::from_millis(700)).await;
                while frames.try_recv().is_ok() {}
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert!(
                    frames.try_recv().is_err(),
                    "sound arrived after it was switched off"
                );
            }
        }

        // ---- the clipboard. It belongs to the person at this machine, so
        // this part only runs when what is on it can be put back afterwards.
        use tsremote_platform::clipboard;
        let before = clipboard::read_text(16 << 20).unwrap();
        let clipboard_tested = before.is_some() || clipboard::is_empty();
        if clipboard_tested {
            let mut copied = client.take_clipboard().await.unwrap();
            // From the controlling device to the controlled desktop.
            let sent = "from the controlling device 文本";
            let request = Request::Clipboard {
                local_id,
                text: sent.into(),
            };
            client.call(request, timeout).await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while clipboard::read_text(1024).unwrap().as_deref() != Some(sent) {
                assert!(Instant::now() < deadline, "the text did not arrive");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // Text copied on the controlled desktop reaches the viewer.
            clipboard::write_text("copied on the controlled desktop").unwrap();
            let (of, text) = tokio::time::timeout(Duration::from_secs(10), copied.recv())
                .await
                .expect("the copied text arrives")
                .unwrap();
            assert_eq!(
                (of, text.as_str()),
                (local_id, "copied on the controlled desktop")
            );
            // What was sent to the desktop does not come back.
            assert!(copied.try_recv().is_err());
        } else {
            eprintln!("clipboard part skipped: the clipboard holds something that is not text");
        }

        // ---- stopping: no more pictures, and input is no longer accepted
        // by the desktop (only the device that views the screen controls it).
        client
            .call(Request::StopVideo { local_id }, timeout)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        while video.try_recv().is_ok() {}
        client.call(press(true), timeout).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let leaked = tsremote_input::key_is_down(VK_F24);
        // Whatever happened, do not leave the key pressed.
        if leaked {
            tsremote_input::inject(&[InputEvent::Key {
                vk: VK_F24,
                down: false,
            }]);
        }
        if clipboard_tested {
            // Sharing has stopped, so this does not travel anywhere.
            match &before {
                Some(previous) => clipboard::write_text(previous).unwrap(),
                None => clipboard::clear().unwrap(),
            }
        }
        assert!(
            !leaked,
            "input was performed although the screen is not shared"
        );
        assert!(
            video.try_recv().is_err(),
            "pictures arrived after viewing stopped"
        );

        // ---- a display that does not exist: sharing ends, the session
        // stays.
        let missing = Request::StartVideo {
            local_id,
            display: display_count as u8 + 3,
            max_width: 1280,
            fps: 30,
            bitrate_kbps: 3000,
        };
        client.call(missing, timeout).await.unwrap();
        let stopped = async {
            loop {
                match events.recv().await.expect("the event channel stays open") {
                    tsremote_ipc::Event::Session(
                        tsremote_session::SessionEvent::VideoStopped { local_id: of },
                    ) if of == local_id => break,
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), stopped)
            .await
            .expect("sharing ends when the display does not exist");
        assert!(video.try_recv().is_err());
        let Response::Sessions(sessions) =
            client.call(Request::ListSessions, timeout).await.unwrap()
        else {
            panic!("no session list");
        };
        assert!(sessions.iter().any(|s| s.session.local_id == local_id));
        eprintln!("displays on this machine: {display_count}");
    });
}

/// Whether a desktop can be captured here at all (not in a session without
/// a display). The capturing itself is done by the agent of service A.
fn tsremote_capture_probe() -> Result<(), String> {
    tsremote_capture::Capturer::new(0)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// File transfer from end to end with the real program: B sends files to A,
/// whose desktop agent saves them - into a directory of this test instead of
/// the download folder of the person at this machine.
#[test]
fn files_sent_from_one_instance_are_saved_by_the_agent_of_the_other() {
    let source = std::env::temp_dir().join(format!("tsremote-exe-{}", unique("files-src")));
    let target = std::env::temp_dir().join(format!("tsremote-exe-{}", unique("files-dst")));
    std::fs::create_dir_all(&source).unwrap();
    let a = Service::start_with(
        "files-a",
        true,
        &[("TSREMOTE_RECEIVE_DIR", target.as_os_str())],
    );
    let b = Service::start("files-b", false);
    a.wait_until("the agent attaches", |s| {
        s.json(&["status"])["agent"]["state"] == "connected"
    });

    let code = a.json(&["pair"])["code"].as_str().unwrap().replace(' ', "");
    let connected = b.tool(&["connect", &a.address(), "--pair", &code]);
    assert!(connected.status.success(), "{}", text(&connected));
    let session = b.json(&["sessions"])[0]["local_id"]
        .as_u64()
        .unwrap()
        .to_string();

    // A few megabytes (several chunks), a small file with a name in another
    // script, and an empty file.
    let big: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(31) >> 3) as u8)
        .collect();
    let files = [
        ("big.bin", big.as_slice()),
        ("说明 notes.txt", "第一行\r\nsecond line".as_bytes()),
        ("empty.dat", &[][..]),
    ];
    let mut args = vec!["send-file".to_owned(), session.clone()];
    for (name, content) in files {
        let path = source.join(name);
        std::fs::write(&path, content).unwrap();
        args.push(path.to_string_lossy().into_owned());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let sent = b.tool(&args);
    assert!(sent.status.success(), "{}", text(&sent));
    assert_eq!(
        text(&sent).matches("saved as").count(),
        3,
        "{}",
        text(&sent)
    );
    for (name, content) in files {
        let saved = std::fs::read(target.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(saved == content, "{name} changed on the way");
    }

    // Sending the same name again keeps the first file.
    let again = source.join("说明 notes.txt");
    std::fs::write(&again, b"changed").unwrap();
    let sent = b.tool(&["send-file", &session, &again.to_string_lossy()]);
    assert!(sent.status.success(), "{}", text(&sent));
    assert!(
        text(&sent).contains("说明 notes (2).txt"),
        "{}",
        text(&sent)
    );
    assert_eq!(
        std::fs::read(target.join("说明 notes.txt")).unwrap(),
        "第一行\r\nsecond line".as_bytes()
    );
    assert_eq!(
        std::fs::read(target.join("说明 notes (2).txt")).unwrap(),
        b"changed"
    );

    // A file that does not exist is reported, with exit code 1.
    let missing = b.tool(&[
        "send-file",
        &session,
        &source.join("nope.bin").to_string_lossy(),
    ]);
    assert_eq!(missing.status.code(), Some(1), "{}", text(&missing));
    assert!(text(&missing).contains("cannot open"), "{}", text(&missing));

    // The controlled device cannot push files to its controller: exit code 1
    // and nothing saved anywhere.
    let reverse = a.json(&["sessions"])[0]["local_id"]
        .as_u64()
        .unwrap()
        .to_string();
    let pushed = a.tool(&["send-file", &reverse, &again.to_string_lossy()]);
    assert_eq!(pushed.status.code(), Some(1), "{}", text(&pushed));
    assert!(
        text(&pushed).contains("does not accept files"),
        "{}",
        text(&pushed)
    );

    // Nothing unfinished is left behind.
    let mut names: Vec<String> = std::fs::read_dir(&target)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "big.bin",
            "empty.dat",
            "说明 notes (2).txt",
            "说明 notes.txt"
        ]
    );

    drop(a);
    drop(b);
    let _ = std::fs::remove_dir_all(&source);
    let _ = std::fs::remove_dir_all(&target);
}
