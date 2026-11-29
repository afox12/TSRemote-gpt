//! End-to-end tests of the service daemon through its control pipe.
//!
//! Two kinds of setups are used:
//!
//! * **loopback mode** - the daemon's development mode on 127.0.0.1;
//! * **simulated tailnet** - the daemon in its normal Tailscale mode, but
//!   with an in-memory Tailscale back end whose "nodes" are loopback
//!   addresses (127.0.0.1, 127.0.0.2, ...). This exercises name resolution,
//!   node verification, listener supervision and path monitoring
//!   deterministically.
//!
//! Neither involves a real tailnet or a second machine; see `docs/testing.md`
//! for what still has to be verified on real devices.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tsremote_ipc::ControlClient;
use tsremote_ipc::control::{Event, ListenerView, Request, Response, SessionView};
use tsremote_protocol::Permissions;
use tsremote_session::SessionEvent;
use tsremote_tailscale::testing::{StaticProvider, device, snapshot};
use tsremote_tailscale::{BackendState, ConnectionPath, TailscaleError, TailscaleProvider};
use tsremote_tests::{
    TIMEOUT, TestDaemon, call, eventually, free_udp_port, kind, test_config, unique,
};

async fn sessions(client: &ControlClient) -> Vec<SessionView> {
    match call(client, Request::ListSessions).await.unwrap() {
        Response::Sessions(sessions) => sessions,
        other => panic!("unexpected response {other:?}"),
    }
}

async fn trusted(client: &ControlClient) -> Vec<tsremote_ipc::control::TrustedView> {
    match call(client, Request::ListTrusted).await.unwrap() {
        Response::Trusted(trusted) => trusted,
        other => panic!("unexpected response {other:?}"),
    }
}

async fn start_pairing(client: &ControlClient) -> String {
    match call(client, Request::StartPairing).await.unwrap() {
        Response::Pairing(started) => started.code,
        other => panic!("unexpected response {other:?}"),
    }
}

async fn connect(client: &ControlClient, target: &str, code: Option<String>) -> SessionView {
    let request = Request::Connect {
        target: target.to_owned(),
        pairing_code: code,
    };
    match call(client, request).await.unwrap() {
        Response::Session(view) => *view,
        other => panic!("unexpected response {other:?}"),
    }
}

async fn no_sessions(clients: &[&ControlClient]) {
    eventually("all sessions to end", || async {
        for client in clients {
            if !sessions(client).await.is_empty() {
                return false;
            }
        }
        true
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_an_unknown_view_reports_the_remote_cleanup_error() {
    let node = TestDaemon::loopback("stop-unknown-view").await;
    let client = node.client().await;
    let error = call(&client, Request::StopVideo { local_id: u64::MAX })
        .await
        .expect_err("a failed remote stop must not be acknowledged as restored");
    assert_eq!(error.service_kind(), Some("invalid_request"));
    assert!(error.to_string().contains("there is no session"));
    drop(client);
    node.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_subscriptions_reject_legacy_clients_without_hiding_upgrade_status() {
    let node = TestDaemon::loopback("versioned-subscription").await;
    let client = node.client().await;
    for request in [
        Request::Subscribe,
        Request::SubscribeVersioned { ipc_version: 1 },
        Request::SubscribeVersioned {
            ipc_version: tsremote_ipc::IPC_VERSION + 1,
        },
    ] {
        let error = call(&client, request).await.unwrap_err();
        assert_eq!(error.service_kind(), Some("incompatible_version"));
        let Response::Status(status) = call(&client, Request::GetStatus).await.unwrap() else {
            panic!("upgrade detection must remain available");
        };
        assert_eq!(status.ipc_version, tsremote_ipc::IPC_VERSION);
    }
    let mut events = client.subscribe(TIMEOUT).await.unwrap();
    let _code = start_pairing(&client).await;
    let event = tokio::time::timeout(TIMEOUT, events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(event, Event::PairingChanged { active: true }));
    drop(client);
    node.cleanup().await;
}

// ------------------------------------------------------------------------- //
// Loopback mode
// ------------------------------------------------------------------------- //

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_connect_message_ping_and_revoke_through_the_control_pipe() {
    let a = TestDaemon::loopback("flow-a").await;
    let b = TestDaemon::loopback("flow-b").await;
    let (ca, cb) = (a.client().await, b.client().await);
    let target = a.listener_addr().await.to_string();
    // The subscription lives as long as its client.
    let watcher_a = a.client().await;
    let mut events_a = watcher_a.subscribe(TIMEOUT).await.unwrap();

    // Not paired yet.
    let request = Request::Connect {
        target: target.clone(),
        pairing_code: None,
    };
    assert_eq!(kind(call(&cb, request).await), "not_paired");
    // Malformed and wrong pairing codes.
    let request = Request::Connect {
        target: target.clone(),
        pairing_code: Some("abc".into()),
    };
    assert_eq!(kind(call(&cb, request).await), "invalid_request");
    let code = start_pairing(&ca).await;
    let wrong = if code.starts_with('0') {
        "11111111"
    } else {
        "00000000"
    };
    let request = Request::Connect {
        target: target.clone(),
        pairing_code: Some(wrong.into()),
    };
    assert_eq!(kind(call(&cb, request).await), "pairing_failed");

    // Pair and connect. The grouped form of the code ("1234 5678") works.
    let session = connect(&cb, &target, Some(code)).await;
    assert!(session.session.state.is_active());
    assert_eq!(session.session.peer_device_id, a.daemon().device_id());
    eventually("the incoming session", || async {
        sessions(&ca).await.len() == 1
    })
    .await;
    let incoming = sessions(&ca).await.remove(0);
    assert_eq!(incoming.session.peer_device_id, b.daemon().device_id());

    // Messages in both directions, observed through the event stream.
    let request = Request::SendText {
        local_id: session.session.local_id,
        text: "ping?".into(),
    };
    assert_eq!(
        call(&cb, request).await.unwrap(),
        Response::TextSent { seq: 1 }
    );
    let received = tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Event::Session(SessionEvent::Text {
                text,
                peer_device_id,
                ..
            }) = events_a.recv().await.expect("the event stream stays open")
            {
                break (text, peer_device_id);
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(received, ("ping?".to_owned(), b.daemon().device_id()));
    let request = Request::SendText {
        local_id: incoming.session.local_id,
        text: "pong!".into(),
    };
    assert_eq!(
        call(&ca, request).await.unwrap(),
        Response::TextSent { seq: 1 }
    );
    eventually("the reply to be counted", || async {
        sessions(&cb)
            .await
            .first()
            .is_some_and(|s| s.session.texts_received == 1)
    })
    .await;

    // A second interactive connection to the same device is refused.
    let request = Request::Connect {
        target: target.clone(),
        pairing_code: None,
    };
    assert_eq!(kind(call(&cb, request).await), "already_connected");

    // Ping runs next to the interactive session and leaves nothing behind.
    match call(
        &cb,
        Request::Ping {
            target: target.clone(),
            count: 4,
        },
    )
    .await
    .unwrap()
    {
        Response::Ping(result) => {
            assert!(result.rtt.samples >= 4, "{result:?}");
            assert!(result.rtt.max_micros.unwrap() < 1_000_000);
            assert_eq!(result.peer_device_id, a.daemon().device_id());
        }
        other => panic!("unexpected response {other:?}"),
    }
    eventually("the probe session to end", || async {
        sessions(&cb).await.len() == 1 && sessions(&ca).await.len() == 1
    })
    .await;

    // The reverse direction was never granted.
    let reverse = b.listener_addr().await.to_string();
    let request = Request::Connect {
        target: reverse,
        pairing_code: None,
    };
    assert_eq!(kind(call(&ca, request).await), "permission_denied");

    // Deny / allow incoming connections without unpairing.
    let b_id = b.daemon().device_id().to_hex();
    let request = Request::SetIncomingAllowed {
        device: b_id.clone(),
        allowed: false,
    };
    call(&ca, request).await.unwrap();
    no_sessions(&[&ca, &cb]).await;
    let request = Request::Connect {
        target: target.clone(),
        pairing_code: None,
    };
    assert_eq!(kind(call(&cb, request).await), "permission_denied");
    let request = Request::SetIncomingAllowed {
        device: b_id.clone(),
        allowed: true,
    };
    call(&ca, request).await.unwrap();
    connect(&cb, &target, None).await;
    eventually("the session to return", || async {
        sessions(&ca).await.len() == 1
    })
    .await;

    // Revocation ends the session and the pairing.
    match call(&ca, Request::Revoke { device: b_id }).await.unwrap() {
        Response::Revoked {
            device_id,
            sessions_closed,
            ..
        } => {
            assert_eq!(device_id, b.daemon().device_id());
            assert_eq!(sessions_closed, 1);
        }
        other => panic!("unexpected response {other:?}"),
    }
    no_sessions(&[&ca, &cb]).await;
    let request = Request::Connect {
        target,
        pairing_code: None,
    };
    assert_eq!(kind(call(&cb, request).await), "not_paired");
    assert_eq!(
        kind(
            call(
                &ca,
                Request::Revoke {
                    device: "nobody".into()
                }
            )
            .await
        ),
        "device_not_found"
    );
    match call(&ca, Request::ListTrusted).await.unwrap() {
        Response::Trusted(trusted) => assert!(trusted.is_empty()),
        other => panic!("unexpected response {other:?}"),
    }

    drop((ca, cb, watcher_a));
    a.cleanup().await;
    b.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_local_permission_enables_remote_control_without_dropping_outgoing_sessions() {
    let a = TestDaemon::loopback("grant-a").await;
    let b = TestDaemon::loopback("grant-b").await;
    let (ca, cb) = (a.client().await, b.client().await);
    let target_a = a.listener_addr().await.to_string();
    let target_b = b.listener_addr().await.to_string();
    let a_id = a.daemon().device_id();
    let b_id = b.daemon().device_id();

    // B uses A's code, so A authorizes B while B initially authorizes nothing.
    let original = connect(&cb, &target_a, Some(start_pairing(&ca).await)).await;
    assert_eq!(
        original.session.permissions,
        Permissions::granted_by_pairing()
    );
    let at_b = trusted(&cb).await;
    assert_eq!(at_b.len(), 1);
    assert_eq!(at_b[0].device_id, a_id);
    assert_eq!(at_b[0].permissions, Permissions::NONE);
    assert!(!at_b[0].incoming_allowed);
    let reverse = || Request::Connect {
        target: target_b.clone(),
        pairing_code: None,
    };
    assert_eq!(kind(call(&ca, reverse()).await), "permission_denied");

    // An explicit local grant on B must authorize screen, input and the other
    // paired-device capabilities, rather than merely allow an empty session.
    assert_eq!(
        call(
            &cb,
            Request::SetIncomingAllowed {
                device: a_id.to_hex(),
                allowed: true,
            },
        )
        .await
        .unwrap(),
        Response::Ok
    );
    let at_b = trusted(&cb).await;
    assert_eq!(at_b[0].permissions, Permissions::granted_by_pairing());
    assert!(at_b[0].incoming_allowed);
    let reversed = connect(&ca, &target_b, None).await;
    assert_eq!(reversed.session.peer_device_id, b_id);
    assert_eq!(
        reversed.session.permissions,
        Permissions::granted_by_pairing()
    );
    eventually("both directions to be active", || async {
        sessions(&cb).await.len() == 2 && sessions(&ca).await.len() == 2
    })
    .await;

    // Withdrawing incoming permission on B closes A -> B, keeping B -> A.
    assert_eq!(
        call(
            &cb,
            Request::SetIncomingAllowed {
                device: a_id.to_hex(),
                allowed: false,
            },
        )
        .await
        .unwrap(),
        Response::Ok
    );
    eventually("only the original outgoing session to remain", || async {
        let at_b = sessions(&cb).await;
        let at_a = sessions(&ca).await;
        at_b.len() == 1
            && at_a.len() == 1
            && at_b[0].session.local_id == original.session.local_id
            && at_b[0].session.state.is_active()
            && at_a[0].session.session_id == original.session.session_id
            && at_a[0].session.state.is_active()
    })
    .await;
    assert_eq!(kind(call(&ca, reverse()).await), "permission_denied");
    let at_b = trusted(&cb).await;
    assert_eq!(at_b.len(), 1, "denial keeps the pairing");
    assert_eq!(
        at_b[0].permissions,
        Permissions::granted_by_pairing().without(Permissions::INCOMING_SESSION)
    );
    assert!(!at_b[0].incoming_allowed);

    call(
        &cb,
        Request::SendText {
            local_id: original.session.local_id,
            text: "the original outgoing session still works".into(),
        },
    )
    .await
    .unwrap();
    eventually(
        "the original session to deliver text after denial",
        || async {
            sessions(&ca).await.iter().any(|session| {
                session.session.session_id == original.session.session_id
                    && session.session.texts_received == 1
            })
        },
    )
    .await;

    drop((ca, cb));
    a.cleanup().await;
    b.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identity_and_pairings_survive_a_restart_and_sessions_reconnect() {
    let mut a = TestDaemon::loopback("restart-a").await;
    let b = TestDaemon::loopback("restart-b").await;
    let cb = b.client().await;
    let target = a.listener_addr().await.to_string();
    let a_id = a.daemon().device_id();
    let code = start_pairing(&a.client().await).await;
    let session = connect(&cb, &target, Some(code)).await;

    // The accepting service goes away: the connecting side keeps retrying.
    a.stop().await;
    eventually("the session to start reconnecting", || async {
        sessions(&cb)
            .await
            .first()
            .is_some_and(|s| s.session.state.name() == "reconnecting")
    })
    .await;

    // It comes back with the same data directory.
    a.daemon = Some(
        TestDaemon::try_start(&a.instance, &a.dir, a.config.clone(), None)
            .await
            .unwrap(),
    );
    assert_eq!(
        a.daemon().device_id(),
        a_id,
        "the device identity is persistent"
    );
    match call(&a.client().await, Request::ListTrusted).await.unwrap() {
        Response::Trusted(trusted) => {
            assert_eq!(trusted.len(), 1);
            assert_eq!(trusted[0].device_id, b.daemon().device_id());
        }
        other => panic!("unexpected response {other:?}"),
    }
    // No new pairing is needed; the stored secret authenticates the device.
    eventually("the session to be active again", || async {
        sessions(&cb)
            .await
            .first()
            .is_some_and(|s| s.session.state.is_active())
    })
    .await;
    let again = sessions(&cb).await.remove(0);
    assert_eq!(again.session.local_id, session.session.local_id);
    assert_eq!(again.session.reconnects, 1);
    // The restarted service has no memory of the old session.
    assert!(!again.session.resumed);

    drop(cb);
    a.cleanup().await;
    b.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_daemon_for_the_same_instance_is_refused() {
    let a = TestDaemon::loopback("single").await;
    let result = TestDaemon::try_start(&a.instance, &a.dir, a.config.clone(), None).await;
    assert!(
        matches!(
            result,
            Err(tsremote_service::DaemonError::AlreadyRunning(_))
        ),
        "{:?}",
        result.err()
    );
    // The first one is unaffected.
    assert!(matches!(
        call(&a.client().await, Request::GetStatus).await,
        Ok(Response::Status(_))
    ));
    a.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_control_input_is_answered_and_does_not_disturb_other_clients() {
    let a = TestDaemon::loopback("badipc").await;
    let pipe_name = a.daemon().control_pipe_name();
    let well_behaved = a.client().await;

    for garbage in [
        &b"this is not json\n"[..],
        b"{\"id\":1,\"request\":{\"method\":\"format_disk\"}}\n",
        &[0xFF, 0xFE, b'\n'],
    ] {
        let mut raw = tsremote_platform::pipe::connect(&pipe_name, Duration::from_secs(5))
            .await
            .unwrap();
        raw.write_all(garbage).await.unwrap();
        let mut answer = Vec::new();
        tokio::time::timeout(TIMEOUT, raw.read_to_end(&mut answer))
            .await
            .unwrap()
            .unwrap();
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.contains("invalid_request"), "{answer}");
    }
    // A client that connects and says nothing, then leaves.
    drop(
        tsremote_platform::pipe::connect(&pipe_name, Duration::from_secs(5))
            .await
            .unwrap(),
    );

    assert!(matches!(
        call(&well_behaved, Request::GetStatus).await,
        Ok(Response::Status(_))
    ));
    // Requests for things that do not exist fail cleanly.
    assert_eq!(
        kind(call(&well_behaved, Request::Disconnect { local_id: 99 }).await),
        "invalid_request"
    );
    let request = Request::SendText {
        local_id: 99,
        text: "x".into(),
    };
    assert_eq!(kind(call(&well_behaved, request).await), "invalid_request");
    let request = Request::Connect {
        target: "not-an-address".into(),
        pairing_code: None,
    };
    assert_eq!(kind(call(&well_behaved, request).await), "invalid_request");
    let request = Request::Connect {
        target: "8.8.8.8:53".into(),
        pairing_code: None,
    };
    assert_eq!(
        kind(call(&well_behaved, request).await),
        "invalid_request",
        "loopback mode never leaves the machine"
    );
    drop(well_behaved);
    a.cleanup().await;
}

// ------------------------------------------------------------------------- //
// Simulated tailnet
// ------------------------------------------------------------------------- //

struct SimNode {
    daemon: TestDaemon,
    tailscale: Arc<StaticProvider>,
}

/// Two daemons in Tailscale mode whose tailnet is simulated: node "a" owns
/// 127.0.0.1 and node "b" owns 127.0.0.2.
async fn simulated_pair() -> (SimNode, SimNode) {
    let port = free_udp_port("127.0.0.1");
    let config = test_config(port);
    let ts_a = Arc::new(StaticProvider::new(Ok(snapshot(
        device("a", "nA", "127.0.0.1"),
        vec![device("b", "nB", "127.0.0.2")],
    ))));
    let ts_b = Arc::new(StaticProvider::new(Ok(snapshot(
        device("b", "nB", "127.0.0.2"),
        vec![device("a", "nA", "127.0.0.1")],
    ))));
    let a = TestDaemon::start(
        &unique("sim-a"),
        config.clone(),
        Some(ts_a.clone() as Arc<dyn TailscaleProvider>),
    )
    .await;
    let b = TestDaemon::start(
        &unique("sim-b"),
        config,
        Some(ts_b.clone() as Arc<dyn TailscaleProvider>),
    )
    .await;
    assert_eq!(a.listener_addr().await.ip().to_string(), "127.0.0.1");
    assert_eq!(b.listener_addr().await.ip().to_string(), "127.0.0.2");
    (
        SimNode {
            daemon: a,
            tailscale: ts_a,
        },
        SimNode {
            daemon: b,
            tailscale: ts_b,
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tailnet_policy_applies_before_first_contact_and_survives_removal_and_restart() {
    let (mut a, b) = simulated_pair().await;
    let ca = a.daemon.client().await;
    let cb = b.daemon.client().await;
    let change = |allowed| Request::SetIncomingAllowed {
        device: "nB".into(),
        allowed,
    };
    call(&ca, change(false)).await.unwrap();
    assert!(trusted(&ca).await.is_empty());
    assert_eq!(
        kind(
            call(
                &cb,
                Request::Connect {
                    target: "a".into(),
                    pairing_code: None
                }
            )
            .await
        ),
        "permission_denied"
    );
    call(&ca, change(true)).await.unwrap();
    let view = connect(&cb, "a", None).await;
    assert!(
        view.session
            .permissions
            .contains(Permissions::granted_by_pairing())
    );
    call(
        &ca,
        Request::Revoke {
            device: b.daemon.daemon().device_id().to_hex(),
        },
    )
    .await
    .unwrap();
    no_sessions(&[&ca, &cb]).await;
    assert!(trusted(&ca).await.is_empty());
    let devices = call(&ca, Request::ListDevices { refresh: true })
        .await
        .unwrap();
    assert!(
        matches!(devices, Response::Devices(ref devices) if devices.iter()
        .any(|device| device.device.stable_id == "nB" && !device.incoming_allowed))
    );
    drop(ca);
    a.daemon.stop().await;
    a.daemon.daemon = Some(
        TestDaemon::try_start(
            &a.daemon.instance,
            &a.daemon.dir,
            a.daemon.config.clone(),
            Some(a.tailscale.clone() as Arc<dyn TailscaleProvider>),
        )
        .await
        .unwrap(),
    );
    a.daemon.listener_addr().await;
    let ca = a.daemon.client().await;
    assert_eq!(
        kind(
            call(
                &cb,
                Request::Connect {
                    target: "a".into(),
                    pairing_code: None
                }
            )
            .await
        ),
        "permission_denied"
    );
    call(&ca, change(true)).await.unwrap();
    connect(&cb, "a", None).await;
    // Deleting the Tailscale node while connected closes the active session.
    a.tailscale.update(|snapshot| snapshot.peers.clear());
    no_sessions(&[&ca, &cb]).await;
    drop(ca);
    drop(cb);
    a.daemon.cleanup().await;
    b.daemon.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn devices_connect_without_pairing_and_keys_are_bound_to_tailscale_nodes() {
    let (a, b) = simulated_pair().await;
    let (ca, cb) = (a.daemon.client().await, b.daemon.client().await);
    let by_name = |code: Option<String>| Request::Connect {
        target: "a".into(),
        pairing_code: code,
    };

    // Target resolution errors.
    let request = Request::Connect {
        target: "nobody".into(),
        pairing_code: None,
    };
    assert_eq!(kind(call(&cb, request).await), "device_not_found");
    let request = Request::Connect {
        target: "b".into(),
        pairing_code: None,
    };
    assert_eq!(
        kind(call(&cb, request).await),
        "invalid_request",
        "a device cannot connect to itself"
    );
    let request = Request::Connect {
        target: "127.0.0.9".into(),
        pairing_code: None,
    };
    assert_eq!(
        kind(call(&cb, request).await),
        "invalid_request",
        "not an address of the tailnet"
    );

    // No pairing code or pairing mode: current tailnet identities suffice.
    let session = connect(&cb, "a", None).await;
    assert_eq!(session.session.tailscale_node_id.as_deref(), Some("nA"));
    assert_eq!(
        session.session.remote_addr.unwrap().ip().to_string(),
        "127.0.0.1"
    );
    assert_eq!(
        trusted(&ca).await[0].tailscale_node_id.as_deref(),
        Some("nB")
    );
    assert_eq!(
        trusted(&cb).await[0].tailscale_node_id.as_deref(),
        Some("nA")
    );
    eventually("the incoming session", || async {
        sessions(&ca)
            .await
            .first()
            .is_some_and(|s| s.session.tailscale_node_name.as_deref() == Some("b"))
    })
    .await;

    // The device list joins tailnet, pairing and session information.
    let devices = match call(&cb, Request::ListDevices { refresh: true })
        .await
        .unwrap()
    {
        Response::Devices(devices) => devices,
        other => panic!("unexpected response {other:?}"),
    };
    assert_eq!(devices.len(), 2);
    let me = devices.iter().find(|d| d.device.is_self).unwrap();
    assert_eq!((me.device.name.as_str(), me.paired), ("b", false));
    let peer = devices.iter().find(|d| !d.device.is_self).unwrap();
    assert!(peer.paired && peer.incoming_allowed);
    assert_eq!(peer.paired_device_id, Some(a.daemon.daemon().device_id()));
    assert_eq!(peer.session_local_id, Some(session.session.local_id));
    assert_eq!(peer.session_state.as_deref(), Some("active"));

    // Reconnecting by name, by node id and by the paired device's name works.
    for target in ["a", "nA", "A.example.ts.net"] {
        call(
            &cb,
            Request::Disconnect {
                local_id: sessions(&cb).await[0].session.local_id,
            },
        )
        .await
        .unwrap();
        no_sessions(&[&ca, &cb]).await;
        connect(&cb, target, None).await;
    }
    call(
        &cb,
        Request::Disconnect {
            local_id: sessions(&cb).await[0].session.local_id,
        },
    )
    .await
    .unwrap();
    no_sessions(&[&ca, &cb]).await;

    // The same device key arriving from a different Tailscale node is refused.
    a.tailscale
        .update(|s| s.peers[0].stable_id = "nIMPOSTOR".into());
    assert_eq!(kind(call(&cb, by_name(None)).await), "tailscale_identity");
    // ... and so is a source address that belongs to no node of the tailnet.
    a.tailscale.update(|s| s.peers.clear());
    assert_eq!(kind(call(&cb, by_name(None)).await), "tailscale_identity");
    // ... and a connection while Tailscale cannot be asked (fail closed).
    a.tailscale
        .set(Err(TailscaleError::ServiceNotRunning("simulated".into())));
    let result = kind(call(&cb, by_name(None)).await);
    assert!(
        result != "unexpectedly ok" && !result.starts_with("unexpectedly"),
        "{result}"
    );
    a.tailscale.set(Ok(snapshot(
        device("a", "nA", "127.0.0.1"),
        vec![device("b", "nB", "127.0.0.2")],
    )));
    eventually("the listener to return", || async {
        a.daemon.daemon().listener_addr().is_some()
    })
    .await;
    connect(&cb, "a", None).await;
    call(
        &cb,
        Request::Disconnect {
            local_id: sessions(&cb).await[0].session.local_id,
        },
    )
    .await
    .unwrap();
    no_sessions(&[&ca, &cb]).await;

    // What the connecting side's Tailscale says about the target matters too.
    b.tailscale.update(|s| s.peers[0].online = false);
    assert_eq!(kind(call(&cb, by_name(None)).await), "device_offline");
    b.tailscale.update(|s| {
        s.peers[0].online = true;
        s.peers[0].key_expired = true;
    });
    assert_eq!(kind(call(&cb, by_name(None)).await), "device_offline");
    b.tailscale.update(|s| s.backend = BackendState::Stopped);
    assert_eq!(
        kind(call(&cb, by_name(None)).await),
        "tailscale_unavailable"
    );

    drop((ca, cb));
    a.daemon.cleanup().await;
    b.daemon.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tailscale_path_changes_are_reported_for_active_sessions() {
    let (a, b) = simulated_pair().await;
    let (ca, cb) = (a.daemon.client().await, b.daemon.client().await);
    let watcher = b.daemon.client().await;
    let mut events = watcher.subscribe(TIMEOUT).await.unwrap();
    let session = connect(&cb, "a", Some(start_pairing(&ca).await)).await;
    assert_eq!(session.path, ConnectionPath::Unknown);

    let mut next_change = async |expected_new: &ConnectionPath| {
        tokio::time::timeout(TIMEOUT, async {
            loop {
                if let Event::PathChanged {
                    local_id, old, new, ..
                } = events.recv().await.expect("the event stream stays open")
                {
                    assert_eq!(local_id, session.session.local_id);
                    assert_eq!(&new, expected_new);
                    break old;
                }
            }
        })
        .await
        .expect("a path change event")
    };

    // Tailscale relays through DERP first ...
    let derp = ConnectionPath::Derp {
        region: "tok".into(),
    };
    b.tailscale.update(|s| {
        s.peers[0].active = true;
        s.peers[0].path = derp.clone();
    });
    assert_eq!(next_change(&derp).await, ConnectionPath::Unknown);
    // ... then finds a direct path. The session itself is not interrupted.
    let direct = ConnectionPath::Direct {
        endpoint: "192.0.2.10:41641".into(),
    };
    b.tailscale.update(|s| s.peers[0].path = direct.clone());
    assert_eq!(next_change(&direct).await, derp);

    let current = sessions(&cb).await.remove(0);
    assert_eq!(current.path, direct);
    assert!(current.session.state.is_active());
    assert_eq!(
        current.session.reconnects, 0,
        "a path change must not drop the session"
    );
    assert_eq!(current.session.session_id, session.session.session_id);

    drop((ca, cb));
    a.daemon.cleanup().await;
    b.daemon.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_listener_follows_the_state_and_address_of_tailscale() {
    let port = free_udp_port("127.0.0.1");
    let tailscale = Arc::new(StaticProvider::failing(TailscaleError::ServiceNotRunning(
        "simulated".into(),
    )));
    let node = TestDaemon::start(
        &unique("follow"),
        test_config(port),
        Some(tailscale.clone() as Arc<dyn TailscaleProvider>),
    )
    .await;
    let client = node.client().await;
    let listener = || async {
        match call(&client, Request::GetStatus).await.unwrap() {
            Response::Status(status) => (status.listener.clone(), status.tailscale.available),
            other => panic!("unexpected response {other:?}"),
        }
    };

    // Tailscale is not running: the service is up but does not listen.
    eventually("the waiting state", || async {
        matches!(listener().await.0, ListenerView::Waiting { .. })
    })
    .await;
    assert!(!listener().await.1);

    // Tailscale starts: the listener binds to the Tailscale address.
    tailscale.set(Ok(snapshot(device("a", "nA", "127.0.0.1"), vec![])));
    let expect = |ip: &'static str| {
        let listener = &listener;
        async move {
            eventually(ip, || async {
                matches!(listener().await.0, ListenerView::Listening { addr } if addr.ip().to_string() == ip && addr.port() == port)
            })
            .await;
        }
    };
    expect("127.0.0.1").await;

    // The Tailscale address changes: the listener moves with it.
    tailscale
        .update(|s| s.self_device.as_mut().unwrap().addresses = vec!["127.0.0.3".parse().unwrap()]);
    expect("127.0.0.3").await;

    // Tailscale is switched off: the listener closes and says why.
    tailscale.update(|s| s.backend = BackendState::Stopped);
    eventually("the listener to close", || async {
        matches!(listener().await.0, ListenerView::Waiting { reason } if reason.contains("stopped"))
    })
    .await;

    // Logged out, then running again.
    tailscale.update(|s| s.backend = BackendState::NeedsLogin);
    eventually("the login hint", || async {
        matches!(listener().await.0, ListenerView::Waiting { reason } if reason.contains("needs-login"))
    })
    .await;
    tailscale.update(|s| s.backend = BackendState::Running);
    expect("127.0.0.3").await;

    drop(client);
    node.cleanup().await;
}
