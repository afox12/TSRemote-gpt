//! Real control-pipe and QUIC subscription ownership, without desktop capture.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tsremote_core::{AppPaths, Config, DataScope};
use tsremote_ipc::ControlClient;
use tsremote_ipc::control::{Request, Response};
use tsremote_protocol::message::DesktopConfigure;
use tsremote_session::SessionEvent;

use super::*;

const TIMEOUT: Duration = Duration::from_secs(10);

async fn daemon(tag: &str) -> (Daemon, std::path::PathBuf) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let instance = format!(
        "vw-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let dir = std::env::temp_dir().join(format!("tsremote-{instance}"));
    let paths = AppPaths::with_data_dir(DataScope::User, &dir, Some(&instance)).unwrap();
    let mut config = Config::default();
    config.network.bind = tsremote_core::config::BindMode::Loopback;
    config.network.port = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    config.agent.auto_start = false;
    let daemon = Daemon::start(DaemonOptions::new(RunMode::Console, paths, config))
        .await
        .unwrap();
    tokio::time::timeout(TIMEOUT, async {
        while daemon.listener_addr().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    (daemon, dir)
}

async fn client(daemon: &Daemon) -> ControlClient {
    ControlClient::connect(&daemon.control_pipe_name(), TIMEOUT)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_one_control_pipe_preserves_the_other_windows_shared_view() {
    let (host, host_dir) = daemon("host").await;
    let (viewer, viewer_dir) = daemon("viewer").await;
    let pairing = client(&host).await;
    let first = client(&viewer).await;
    let second = client(&viewer).await;
    let code = match pairing.call(Request::StartPairing, TIMEOUT).await.unwrap() {
        Response::Pairing(pairing) => pairing.code,
        other => panic!("unexpected pairing answer: {other:?}"),
    };
    let local_id = match first
        .call(
            Request::Connect {
                target: host.listener_addr().unwrap().to_string(),
                pairing_code: Some(code),
            },
            TIMEOUT,
        )
        .await
        .unwrap()
    {
        Response::Session(view) => view.session.local_id,
        other => panic!("unexpected connection answer: {other:?}"),
    };
    // Mark a test agent available so the monitor accepts video requests.
    // No agent is attached: no screen, microphone or keyboard is accessed.
    host.shared.agent_connected.store(true, Ordering::SeqCst);
    let mut events = host.shared.manager.subscribe();
    let start = Request::StartVideo {
        local_id,
        display: 0,
        max_width: 1280,
        fps: 30,
        bitrate_kbps: 4000,
    };
    first.call(start.clone(), TIMEOUT).await.unwrap();
    second.call(start, TIMEOUT).await.unwrap();
    // Changing quality replaces the same pipe's subscription, not its owner.
    second
        .call(
            Request::StartVideo {
                local_id,
                display: 0,
                max_width: 1920,
                fps: 60,
                bitrate_kbps: 8000,
            },
            TIMEOUT,
        )
        .await
        .unwrap();
    first
        .call(
            Request::SetAudio {
                local_id,
                enabled: true,
            },
            TIMEOUT,
        )
        .await
        .unwrap();
    tokio::time::timeout(TIMEOUT, async {
        while !matches!(
            events.recv().await.unwrap(),
            SessionEvent::AudioRequested { enabled: true, .. }
        ) {}
    })
    .await
    .unwrap();
    // Audio is a per-window preference. Repeated enables on the same pipe
    // replace that preference, and muting one pipe preserves the other one.
    for _ in 0..2 {
        second
            .call(
                Request::SetAudio {
                    local_id,
                    enabled: true,
                },
                TIMEOUT,
            )
            .await
            .unwrap();
    }
    first
        .call(
            Request::SetAudio {
                local_id,
                enabled: false,
            },
            TIMEOUT,
        )
        .await
        .unwrap();
    first
        .call(Request::StopVideo { local_id }, TIMEOUT)
        .await
        .unwrap();
    // A second stop from the pipe that has left cannot stop the other one.
    first
        .call(Request::StopVideo { local_id }, TIMEOUT)
        .await
        .unwrap();
    viewer
        .shared
        .manager
        .configure_desktop(
            local_id,
            DesktopConfigure {
                display: 0,
                mode: None,
                restore_mode: false,
                prevent_sleep: true,
            },
        )
        .await
        .expect("the remaining window still owns an active remote view");
    tokio::time::timeout(TIMEOUT, async {
        loop {
            match events.recv().await.unwrap() {
                SessionEvent::AudioRequested { enabled: false, .. } => {
                    panic!("one window leaving must preserve sound for the other viewer")
                }
                SessionEvent::VideoStopped { .. } => {
                    panic!("one window leaving must preserve the shared stream")
                }
                SessionEvent::DesktopConfigure { .. } => break,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(
        first
            .call(
                Request::SetAudio {
                    local_id,
                    enabled: true,
                },
                TIMEOUT,
            )
            .await
            .is_err(),
        "a pipe without a view cannot acquire a lingering sound subscription"
    );
    second
        .call(
            Request::SetAudio {
                local_id,
                enabled: false,
            },
            TIMEOUT,
        )
        .await
        .unwrap();
    tokio::time::timeout(TIMEOUT, async {
        loop {
            match events.recv().await.unwrap() {
                SessionEvent::AudioRequested { enabled: false, .. } => break,
                SessionEvent::VideoStopped { .. } => {
                    panic!("muting the final listener must keep its video stream alive")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("muting the final listener must stop remote sound");
    second
        .call(
            Request::SetAudio {
                local_id,
                enabled: true,
            },
            TIMEOUT,
        )
        .await
        .unwrap();
    tokio::time::timeout(TIMEOUT, async {
        while !matches!(
            events.recv().await.unwrap(),
            SessionEvent::AudioRequested { enabled: true, .. }
        ) {}
    })
    .await
    .unwrap();
    drop(second);
    tokio::time::timeout(TIMEOUT, async {
        let mut sound_stopped = false;
        loop {
            match events.recv().await.unwrap() {
                SessionEvent::AudioRequested { enabled: false, .. } => sound_stopped = true,
                SessionEvent::VideoStopped { .. } => {
                    assert!(
                        sound_stopped,
                        "last-window teardown must stop sound before the screen"
                    );
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the last viewer leaving must stop remote capture");
    assert!(
        viewer
            .shared
            .manager
            .configure_desktop(
                local_id,
                DesktopConfigure {
                    display: 0,
                    mode: None,
                    restore_mode: false,
                    prevent_sleep: true,
                }
            )
            .await
            .is_err()
    );
    drop((pairing, first));
    viewer.shutdown().await;
    host.shutdown().await;
    let _ = std::fs::remove_dir_all(viewer_dir);
    let _ = std::fs::remove_dir_all(host_dir);
}
