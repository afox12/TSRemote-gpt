//! Integration tests of the session layer over real QUIC connections on the
//! loopback interface.
//!
//! Network outages are produced with a small UDP relay that can be told to
//! drop every packet. This exercises the real detection, reconnect and resume
//! code, but it is still one machine: it does not replace the two-machine
//! tests over Tailscale described in `docs/testing.md`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::net::UdpSocket;
use tsremote_core::config::{NetworkConfig, SessionConfig};
use tsremote_core::{DeviceId, SessionId};
use tsremote_network::{Connector, Listener, NetworkError};
use tsremote_protocol::input::InputEvent;
use tsremote_protocol::message::{SessionPurpose, Text, VideoPacket, VideoRequest};
use tsremote_protocol::types::CloseReason;
use tsremote_protocol::{Message, Permissions, close_code};
use tsremote_security::{
    DeviceIdentity, PairingCode, PairingManager, PairingSecret, TrustStore, TrustedDevice,
};
use tsremote_session::{
    ConnectRequest, Direction, FailureKind, NoNodeVerification, NodeInfo, NodeVerifier,
    SessionEvent, SessionInfo, SessionManager, SessionSettings, SessionState,
};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn settings(name: &str) -> SessionSettings {
    SessionSettings {
        device_name: name.to_owned(),
        network: NetworkConfig {
            connect_timeout_ms: 1_000,
            idle_timeout_ms: 3_000,
            keep_alive_interval_ms: 500,
            auth_timeout_ms: 2_000,
            ..NetworkConfig::default()
        },
        session: SessionConfig {
            heartbeat_interval_ms: 100,
            heartbeat_timeout_ms: 600,
            resume_ttl_ms: 6_000,
            reconnect_initial_delay_ms: 100,
            reconnect_max_delay_ms: 300,
            reconnect_max_attempts: 0,
        },
        require_tailscale_identity: false,
    }
}

/// One TS Remote device: identity, trust store, pairing and a listener.
struct Node {
    identity: Arc<DeviceIdentity>,
    trust: Arc<TrustStore>,
    pairing: Arc<PairingManager>,
    manager: SessionManager,
    listener: Arc<Listener>,
    addr: SocketAddr,
    events: Arc<Mutex<Vec<SessionEvent>>>,
}

impl Node {
    fn start(name: &str) -> Self {
        Self::start_with(settings(name), Arc::new(NoNodeVerification))
    }

    fn start_with(settings: SessionSettings, verifier: Arc<dyn NodeVerifier>) -> Self {
        let identity = Arc::new(DeviceIdentity::generate().unwrap());
        let trust = Arc::new(TrustStore::in_memory());
        let pairing = Arc::new(PairingManager::new());
        let manager = SessionManager::new(
            identity.clone(),
            trust.clone(),
            pairing.clone(),
            verifier,
            settings.clone(),
        );
        let listener = Arc::new(
            Listener::bind(SocketAddr::new(LOOPBACK, 0), &identity, &settings.network).unwrap(),
        );
        let addr = listener.local_addr();
        {
            let (listener, manager) = (listener.clone(), manager.clone());
            tokio::spawn(async move {
                while let Some(incoming) = listener.accept().await {
                    manager.accept(incoming);
                }
            });
        }
        let events = Arc::new(Mutex::new(Vec::new()));
        {
            let (events, mut rx) = (events.clone(), manager.subscribe());
            tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(event) => events.lock().unwrap().push(event),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(_) => break,
                    }
                }
            });
        }
        Self {
            identity,
            trust,
            pairing,
            manager,
            listener,
            addr,
            events,
        }
    }

    fn id(&self) -> DeviceId {
        self.identity.device_id()
    }

    fn start_pairing(&self) -> PairingCode {
        self.pairing.start(Duration::from_secs(60), 3, 8)
    }

    fn request(&self, remote: SocketAddr, expected: Option<DeviceId>) -> ConnectRequest {
        ConnectRequest {
            expected_device: expected,
            ..ConnectRequest::new(remote, LOOPBACK)
        }
    }

    /// Pairs this device (as the connecting side) with `server`.
    async fn pair_with(&self, server: &Node) -> SessionInfo {
        let code = server.start_pairing();
        let request = ConnectRequest {
            pairing_code: Some(code),
            ..self.request(server.addr, None)
        };
        self.manager
            .connect(request)
            .await
            .expect("pairing succeeds")
    }

    fn texts(&self) -> Vec<(DeviceId, u64, String)> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                SessionEvent::Text {
                    peer_device_id,
                    seq,
                    text,
                    ..
                } => Some((*peer_device_id, *seq, text.clone())),
                _ => None,
            })
            .collect()
    }

    fn rejections(&self) -> Vec<FailureKind> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                SessionEvent::Rejected { reason, .. } => Some(reason.kind),
                _ => None,
            })
            .collect()
    }

    /// The reason the session `local_id` was closed with, if it was.
    fn closed_reason(&self, local_id: u64) -> Option<FailureKind> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|e| match e {
                SessionEvent::Updated { session } if session.local_id == local_id => {
                    match &session.state {
                        SessionState::Closed { reason } => Some(reason.kind),
                        _ => None,
                    }
                }
                _ => None,
            })
    }
}

/// Polls `condition` until it holds or `timeout` elapses.
async fn wait_for(what: &str, timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const WAIT: Duration = Duration::from_secs(8);

/// A UDP relay in front of a server address that can drop all traffic.
struct Relay {
    addr: SocketAddr,
    blocked: Arc<AtomicBool>,
}

impl Relay {
    async fn start(server: SocketAddr) -> Self {
        let front = Arc::new(UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap());
        let addr = front.local_addr().unwrap();
        let blocked = Arc::new(AtomicBool::new(false));
        let flag = blocked.clone();
        tokio::spawn(async move {
            let mut upstreams: HashMap<SocketAddr, Arc<UdpSocket>> = HashMap::new();
            let mut buf = vec![0u8; 65_536];
            loop {
                let Ok((len, client)) = front.recv_from(&mut buf).await else {
                    continue;
                };
                if flag.load(Ordering::SeqCst) {
                    continue;
                }
                let upstream = match upstreams.get(&client) {
                    Some(socket) => socket.clone(),
                    None => {
                        let socket =
                            Arc::new(UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap());
                        socket.connect(server).await.unwrap();
                        upstreams.insert(client, socket.clone());
                        let (front, flag, back) = (front.clone(), flag.clone(), socket.clone());
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 65_536];
                            loop {
                                let Ok(len) = back.recv(&mut buf).await else {
                                    continue;
                                };
                                if !flag.load(Ordering::SeqCst) {
                                    let _ = front.send_to(&buf[..len], client).await;
                                }
                            }
                        });
                        socket
                    }
                };
                let _ = upstream.send(&buf[..len]).await;
            }
        });
        Self { addr, blocked }
    }

    fn block(&self) {
        self.blocked.store(true, Ordering::SeqCst);
    }

    fn unblock(&self) {
        self.blocked.store(false, Ordering::SeqCst);
    }
}

// --------------------------------------------------------------------- //
// Pairing and authentication
// --------------------------------------------------------------------- //

#[tokio::test]
async fn pairing_creates_trust_on_both_sides_and_an_active_session() {
    let a = Node::start("accepting");
    let b = Node::start("connecting");
    let session = b.pair_with(&a).await;

    assert!(session.state.is_active());
    assert_eq!(session.direction, Direction::Outgoing);
    assert_eq!(session.peer_device_id, a.id());
    assert_eq!(session.peer_name, "accepting");
    assert!(!session.session_id.is_zero());
    assert!(!session.resumed);

    // The accepting device lets the connecting device open sessions ...
    let at_a = a.trust.get(&b.id()).expect("a trusts b");
    assert_eq!(at_a.permissions, Permissions::granted_by_pairing());
    assert_eq!(at_a.name, "connecting");
    // ... but pairing grants nothing in the other direction.
    let at_b = b.trust.get(&a.id()).expect("b knows a");
    assert_eq!(at_b.permissions, Permissions::NONE);
    assert_eq!(
        at_a.secret, at_b.secret,
        "both sides derived the same secret"
    );

    // The code is single use.
    assert!(!a.pairing.is_active());

    wait_for("the incoming session", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;
    let incoming = &a.manager.sessions()[0];
    assert_eq!(incoming.direction, Direction::Incoming);
    assert_eq!(incoming.peer_device_id, b.id());
    assert_eq!(incoming.session_id, session.session_id);
    assert_eq!(incoming.permissions, Permissions::granted_by_pairing());

    let paired = |node: &Node, direction| {
        node.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SessionEvent::Paired { direction: d, .. } if *d == direction))
    };
    assert!(paired(&a, Direction::Incoming));
    assert!(paired(&b, Direction::Outgoing));
}

#[tokio::test]
async fn paired_devices_authenticate_without_a_code() {
    let a = Node::start("a");
    let b = Node::start("b");
    let first = b.pair_with(&a).await;
    b.manager.close(first.local_id).await.unwrap();
    wait_for("sessions to end", WAIT, || {
        a.manager.sessions().is_empty() && b.manager.sessions().is_empty()
    })
    .await;

    let second = b
        .manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap();
    assert!(second.state.is_active());
    assert_ne!(second.session_id, first.session_id);
    assert!(a.trust.get(&b.id()).unwrap().last_seen_unix > 0);
}

#[tokio::test]
async fn a_device_that_was_never_paired_is_rejected() {
    let a = Node::start("a");
    let b = Node::start("b");

    // The connecting device itself refuses to talk to an unknown device.
    let error = b
        .manager
        .connect(b.request(a.addr, None))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::NotPaired);

    // A device that *claims* a pairing the accepting device does not have.
    b.trust
        .add(TrustedDevice {
            device_id: a.id(),
            name: "a".into(),
            paired_at_unix: 1,
            last_seen_unix: 0,
            permissions: Permissions::NONE,
            tailscale_node_id: None,
            tailscale_name: None,
            secret: PairingSecret::from_bytes([7; 32]),
        })
        .unwrap();
    let error = b
        .manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::NotPaired, "{error}");
    wait_for("the rejection event", WAIT, || {
        a.rejections().contains(&FailureKind::NotPaired)
    })
    .await;
    assert!(a.manager.sessions().is_empty());
    assert!(b.manager.sessions().is_empty());
}

#[tokio::test]
async fn a_wrong_pairing_secret_fails_authentication() {
    let a = Node::start("a");
    let b = Node::start("b");
    let session = b.pair_with(&a).await;
    b.manager.close(session.local_id).await.unwrap();

    // Corrupt the connecting side's copy of the secret.
    let mut entry = b.trust.get(&a.id()).unwrap();
    entry.secret = PairingSecret::from_bytes([0xEE; 32]);
    b.trust.add(entry).unwrap();

    let error = b
        .manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::AuthFailed, "{error}");
    wait_for("the rejection event", WAIT, || {
        a.rejections().contains(&FailureKind::AuthFailed)
    })
    .await;
}

#[tokio::test]
async fn wrong_pairing_codes_are_counted_and_lock_the_code() {
    let a = Node::start("a");
    let b = Node::start("b");
    let real = a.start_pairing(); // 3 attempts
    let wrong = || {
        // A code that certainly differs from the real one.
        let other = if real == PairingCode::parse("00000000").unwrap() {
            "11111111"
        } else {
            "00000000"
        };
        ConnectRequest {
            pairing_code: Some(PairingCode::parse(other).unwrap()),
            ..b.request(a.addr, None)
        }
    };

    for remaining in [2u32, 1] {
        let error = b.manager.connect(wrong()).await.unwrap_err();
        assert_eq!(error.kind, FailureKind::PairingFailed, "{error}");
        wait_for("the attempt to be counted", WAIT, || {
            a.pairing
                .status()
                .is_some_and(|s| s.attempts_left == remaining)
        })
        .await;
    }
    // Third wrong attempt uses up the code.
    let error = b.manager.connect(wrong()).await.unwrap_err();
    assert_eq!(error.kind, FailureKind::PairingFailed);
    wait_for("the code to be invalidated", WAIT, || {
        !a.pairing.is_active()
    })
    .await;

    // Even the correct code is useless now.
    let request = ConnectRequest {
        pairing_code: Some(real),
        ..b.request(a.addr, None)
    };
    let error = b.manager.connect(request).await.unwrap_err();
    assert_eq!(error.kind, FailureKind::PairingUnavailable, "{error}");
    assert!(a.trust.is_empty() && b.trust.is_empty());
}

#[tokio::test]
async fn pairing_without_an_active_code_is_refused() {
    let a = Node::start("a");
    let b = Node::start("b");
    let request = ConnectRequest {
        pairing_code: Some(PairingCode::parse("12345678").unwrap()),
        ..b.request(a.addr, None)
    };
    let error = b.manager.connect(request).await.unwrap_err();
    assert_eq!(error.kind, FailureKind::PairingUnavailable);
    assert!(a.trust.is_empty());
}

#[tokio::test]
async fn connecting_to_a_different_device_than_expected_fails() {
    let a = Node::start("a");
    let b = Node::start("b");
    let someone_else = DeviceIdentity::generate().unwrap().device_id();
    let error = b
        .manager
        .connect(b.request(a.addr, Some(someone_else)))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::IdentityMismatch, "{error}");
}

// --------------------------------------------------------------------- //
// Authorization and revocation
// --------------------------------------------------------------------- //

#[tokio::test]
async fn revoking_a_device_ends_its_session_and_blocks_reconnects() {
    let a = Node::start("a");
    let b = Node::start("b");
    let session = b.pair_with(&a).await;
    wait_for("the incoming session", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;

    assert!(a.trust.revoke(&b.id()).unwrap().is_some());
    assert_eq!(
        a.manager
            .disconnect_device(b.id(), CloseReason::REVOKED)
            .await,
        1
    );

    wait_for("the session to end on both sides", WAIT, || {
        a.manager.sessions().is_empty() && b.manager.sessions().is_empty()
    })
    .await;
    // The connecting side learns why and does not try to reconnect.
    assert_eq!(
        b.closed_reason(session.local_id),
        Some(FailureKind::Revoked)
    );

    let error = b
        .manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::NotPaired, "{error}");
}

#[tokio::test]
async fn a_paired_device_without_permission_cannot_open_a_session() {
    let a = Node::start("a");
    let b = Node::start("b");
    let session = b.pair_with(&a).await;
    b.manager.close(session.local_id).await.unwrap();
    wait_for("sessions to end", WAIT, || a.manager.sessions().is_empty()).await;

    assert!(a.trust.set_permissions(&b.id(), Permissions::NONE).unwrap());
    let error = b
        .manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::PermissionDenied, "{error}");
    assert!(a.manager.sessions().is_empty());

    // Pairing in one direction does not allow the reverse direction either:
    // `a` holds b's secret but b never granted it anything.
    let error = a
        .manager
        .connect(a.request(b.addr, Some(b.id())))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::PermissionDenied, "{error}");
}

struct MapVerifier(Mutex<HashMap<IpAddr, Result<Option<NodeInfo>, String>>>);

#[async_trait]
impl NodeVerifier for MapVerifier {
    async fn verify(&self, addr: IpAddr) -> Result<Option<NodeInfo>, String> {
        self.0
            .lock()
            .unwrap()
            .get(&addr)
            .cloned()
            .unwrap_or(Ok(None))
    }
}

#[tokio::test]
async fn direct_tailnet_auth_needs_no_code_and_refuses_a_replaced_remote_key() {
    let node = |id: &str| NodeInfo {
        stable_id: id.into(),
        name: id.into(),
    };
    let at_a = Arc::new(MapVerifier(Mutex::new(HashMap::from([(
        LOOPBACK,
        Ok(Some(node("nB"))),
    )]))));
    let at_b = Arc::new(MapVerifier(Mutex::new(HashMap::from([(
        LOOPBACK,
        Ok(Some(node("nA"))),
    )]))));
    let mut strict_a = settings("a");
    strict_a.require_tailscale_identity = true;
    let mut strict_b = settings("b");
    strict_b.require_tailscale_identity = true;
    let a = Node::start_with(strict_a.clone(), at_a.clone());
    let b = Node::start_with(strict_b, at_b.clone());
    let session = b
        .manager
        .connect(ConnectRequest {
            node: Some(node("nA")),
            ..b.request(a.addr, None)
        })
        .await
        .unwrap();
    assert!(!a.pairing.is_active() && !b.pairing.is_active());
    assert!(
        session
            .permissions
            .contains(Permissions::granted_by_pairing())
    );
    b.manager.close(session.local_id).await.unwrap();
    wait_for("the direct view to close", WAIT, || {
        a.manager.sessions().is_empty()
    })
    .await;
    // Same stable Tailscale node, different application key. Owner's decision,
    // 2026-11-29: connect directly and re-record the key instead of refusing
    // it. The node was verified with Tailscale, and the allow/deny decision is
    // kept per node, so one record replaces the other.
    let replacement = Node::start_with(strict_a, at_a);
    let replaced = b
        .manager
        .connect(ConnectRequest {
            node: Some(node("nA")),
            ..b.request(replacement.addr, None)
        })
        .await
        .expect("a device that changed its key connects without pairing");
    assert_eq!(
        b.trust
            .get(&replacement.id())
            .unwrap()
            .tailscale_node_id
            .as_deref(),
        Some("nA")
    );
    assert!(
        b.trust.get(&a.id()).is_none(),
        "the previous application key is replaced by the current one"
    );
    b.manager.close(replaced.local_id).await.unwrap();
    at_b.0
        .lock()
        .unwrap()
        .insert(LOOPBACK, Ok(Some(node("nFORGED"))));
    let error = b
        .manager
        .connect(ConnectRequest {
            node: Some(node("nA")),
            ..b.request(a.addr, Some(a.id()))
        })
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::TailscaleIdentity);
}

#[tokio::test]
async fn the_tailscale_node_of_a_connection_is_verified() {
    let node = |id: &str| NodeInfo {
        stable_id: id.into(),
        name: format!("node-{id}"),
    };
    let verifier = Arc::new(MapVerifier(Mutex::new(HashMap::new())));
    let mut strict = settings("a");
    strict.require_tailscale_identity = true;
    let a = Node::start_with(strict, verifier.clone());
    let b = Node::start("b");
    let pair_request = |code| ConnectRequest {
        pairing_code: Some(code),
        ..b.request(a.addr, None)
    };

    // 1. The source address belongs to no tailnet node: refused before pairing.
    let error = b
        .manager
        .connect(pair_request(a.start_pairing()))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::TailscaleIdentity, "{error}");
    assert!(a.trust.is_empty());
    assert_eq!(
        a.pairing.status().unwrap().attempts_left,
        3,
        "no pairing attempt was consumed"
    );

    // 2. Tailscale cannot be asked at all: refused as well (fail closed).
    verifier
        .0
        .lock()
        .unwrap()
        .insert(LOOPBACK, Err("tailscale is stopped".into()));
    let error = b
        .manager
        .connect(pair_request(a.start_pairing()))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::TailscaleIdentity, "{error}");

    // 3. A known node may pair; the pairing is bound to that node.
    verifier
        .0
        .lock()
        .unwrap()
        .insert(LOOPBACK, Ok(Some(node("n1"))));
    let session = b
        .manager
        .connect(pair_request(a.start_pairing()))
        .await
        .unwrap();
    assert_eq!(
        a.trust.get(&b.id()).unwrap().tailscale_node_id.as_deref(),
        Some("n1")
    );
    wait_for("the incoming session", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;
    assert_eq!(
        a.manager.sessions()[0].tailscale_node_id.as_deref(),
        Some("n1")
    );
    b.manager.close(session.local_id).await.unwrap();
    wait_for("sessions to end", WAIT, || a.manager.sessions().is_empty()).await;

    // 4. The same device key arriving from another node is refused.
    verifier
        .0
        .lock()
        .unwrap()
        .insert(LOOPBACK, Ok(Some(node("n2"))));
    let error = b
        .manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::TailscaleIdentity, "{error}");

    // 5. Back on the original node it works again.
    verifier
        .0
        .lock()
        .unwrap()
        .insert(LOOPBACK, Ok(Some(node("n1"))));
    b.manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap();
}

// --------------------------------------------------------------------- //
// Messages, heartbeats, statistics
// --------------------------------------------------------------------- //

#[tokio::test]
async fn text_messages_flow_in_both_directions() {
    let a = Node::start("a");
    let b = Node::start("b");
    let outgoing = b.pair_with(&a).await;
    wait_for("the incoming session", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;
    let incoming = a.manager.sessions()[0].clone();

    assert_eq!(
        b.manager
            .send_text(outgoing.local_id, "hello from b".into())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        b.manager
            .send_text(outgoing.local_id, "second".into())
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        a.manager
            .send_text(incoming.local_id, "hello from a, 你好".into())
            .await
            .unwrap(),
        1
    );

    wait_for("texts to arrive", WAIT, || {
        a.texts().len() == 2 && b.texts().len() == 1
    })
    .await;
    assert_eq!(
        a.texts(),
        [
            (b.id(), 1, "hello from b".to_owned()),
            (b.id(), 2, "second".to_owned())
        ]
    );
    assert_eq!(b.texts(), [(a.id(), 1, "hello from a, 你好".to_owned())]);

    let info = b.manager.session(outgoing.local_id).unwrap();
    assert_eq!((info.texts_sent, info.texts_received), (2, 1));

    // Oversized and misaddressed messages are refused locally.
    let error = b
        .manager
        .send_text(outgoing.local_id, "x".repeat(20_000))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::InvalidRequest);
    let error = b.manager.send_text(9_999, "x".into()).await.unwrap_err();
    assert_eq!(error.kind, FailureKind::InvalidRequest);
    assert!(
        b.manager
            .session(outgoing.local_id)
            .unwrap()
            .state
            .is_active()
    );
}

#[tokio::test]
async fn heartbeats_measure_round_trip_time_on_both_sides() {
    let a = Node::start("a");
    let b = Node::start("b");
    let outgoing = b.pair_with(&a).await;
    wait_for("round-trip samples", WAIT, || {
        let out = b.manager.session(outgoing.local_id).unwrap();
        let inc = a.manager.sessions().first().cloned();
        out.rtt.samples >= 3
            && out.probes_acked >= 2
            && inc.is_some_and(|i| i.rtt.samples >= 3 && i.probes_acked >= 2)
    })
    .await;

    for info in [
        b.manager.session(outgoing.local_id).unwrap(),
        a.manager.sessions()[0].clone(),
    ] {
        let rtt = info.rtt;
        let (last, min, max, avg) = (
            rtt.last_micros.unwrap(),
            rtt.min_micros.unwrap(),
            rtt.max_micros.unwrap(),
            rtt.avg_micros.unwrap(),
        );
        assert!(
            min <= last && last <= max && min <= avg && avg <= max,
            "{rtt:?}"
        );
        assert!(
            max < 2_000_000,
            "loopback round trips take far less than 2 s: {rtt:?}"
        );
        assert!(info.heartbeats_acked <= info.heartbeats_sent);
        assert!(info.probes_acked <= info.probes_sent);
        assert!(info.quic_rtt_micros > 0);
    }
}

#[tokio::test]
async fn sessions_of_different_devices_are_isolated() {
    let a = Node::start("a");
    let b = Node::start("b");
    let c = Node::start("c");
    let from_b = b.pair_with(&a).await;
    let from_c = c.pair_with(&a).await;
    wait_for("both incoming sessions", WAIT, || {
        a.manager.sessions().len() == 2
    })
    .await;
    assert_ne!(from_b.session_id, from_c.session_id);

    b.manager
        .send_text(from_b.local_id, "from b".into())
        .await
        .unwrap();
    c.manager
        .send_text(from_c.local_id, "from c".into())
        .await
        .unwrap();
    wait_for("both texts", WAIT, || a.texts().len() == 2).await;
    let mut texts = a.texts();
    texts.sort_by_key(|t| t.2.clone());
    // Each text is attributed to the device whose key authenticated the connection.
    assert_eq!(
        texts,
        [
            (b.id(), 1, "from b".to_owned()),
            (c.id(), 1, "from c".to_owned())
        ]
    );

    // A reply on b's session reaches b only.
    let to_b = a
        .manager
        .sessions()
        .into_iter()
        .find(|s| s.peer_device_id == b.id())
        .unwrap();
    a.manager
        .send_text(to_b.local_id, "only for b".into())
        .await
        .unwrap();
    wait_for("the reply", WAIT, || b.texts().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(c.texts().is_empty());

    // Ending b's session leaves c's untouched.
    b.manager.close(from_b.local_id).await.unwrap();
    wait_for("b's session to end", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;
    assert_eq!(a.manager.sessions()[0].peer_device_id, c.id());
    assert!(
        c.manager
            .session(from_c.local_id)
            .unwrap()
            .state
            .is_active()
    );
    c.manager
        .send_text(from_c.local_id, "still here".into())
        .await
        .unwrap();
    wait_for("c's text", WAIT, || a.texts().len() == 3).await;
}

#[tokio::test]
async fn the_number_of_incoming_sessions_is_limited() {
    let mut limited = settings("a");
    limited.network.max_connections = 1;
    let a = Node::start_with(limited, Arc::new(NoNodeVerification));
    let b = Node::start("b");
    let c = Node::start("c");
    b.pair_with(&a).await;
    let request = ConnectRequest {
        pairing_code: Some(a.start_pairing()),
        ..c.request(a.addr, None)
    };
    let error = c.manager.connect(request).await.unwrap_err();
    assert_eq!(error.kind, FailureKind::LimitReached, "{error}");
    assert_eq!(a.manager.sessions().len(), 1);
}

#[tokio::test]
async fn a_probe_session_ends_without_reconnecting() {
    let a = Node::start("a");
    let b = Node::start("b");
    let first = b.pair_with(&a).await;
    b.manager.close(first.local_id).await.unwrap();

    let request = ConnectRequest {
        purpose: SessionPurpose::PROBE,
        auto_reconnect: false,
        heartbeat_interval: Some(Duration::from_millis(50)),
        ..b.request(a.addr, Some(a.id()))
    };
    let probe = b.manager.connect(request).await.unwrap();
    assert_eq!(probe.purpose, "probe");
    wait_for("probe samples", WAIT, || {
        b.manager
            .session(probe.local_id)
            .is_some_and(|s| s.rtt.samples >= 5)
    })
    .await;
    b.manager.close(probe.local_id).await.unwrap();
    wait_for("the probe to end", WAIT, || {
        b.manager.sessions().is_empty() && a.manager.sessions().is_empty()
    })
    .await;
}

// --------------------------------------------------------------------- //
// Connection loss, reconnect, resume
// --------------------------------------------------------------------- //

#[tokio::test]
async fn an_outage_is_detected_and_the_session_resumes_afterwards() {
    let a = Node::start("a");
    let b = Node::start("b");
    let relay = Relay::start(a.addr).await;
    let code = a.start_pairing();
    let request = ConnectRequest {
        pairing_code: Some(code),
        ..b.request(relay.addr, None)
    };
    let session = b.manager.connect(request).await.unwrap();
    wait_for("the incoming session", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;
    let incoming_id = a.manager.sessions()[0].local_id;
    b.manager
        .send_text(session.local_id, "before".into())
        .await
        .unwrap();
    wait_for("the first text", WAIT, || a.texts().len() == 1).await;

    // ---- the network disappears
    relay.block();
    let started = Instant::now();
    wait_for("the connecting side to notice", WAIT, || {
        matches!(
            b.manager.session(session.local_id).unwrap().state,
            SessionState::Reconnecting { .. }
        )
    })
    .await;
    wait_for("the accepting side to notice", WAIT, || {
        matches!(
            a.manager.session(incoming_id).unwrap().state,
            SessionState::AwaitingPeer { .. }
        )
    })
    .await;
    // Detection is driven by the heartbeat timeout (600 ms), not by luck.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    // While disconnected, sending fails cleanly instead of hanging.
    let error = b
        .manager
        .send_text(session.local_id, "lost".into())
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::Network);
    // Several reconnect attempts fail while the network is down.
    wait_for("repeated reconnect attempts", WAIT, || {
        matches!(
            b.manager.session(session.local_id).unwrap().state,
            SessionState::Reconnecting { attempt, .. } if attempt >= 2
        )
    })
    .await;

    // ---- the network comes back
    relay.unblock();
    wait_for("the session to resume", WAIT, || {
        b.manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
            && a.manager
                .session(incoming_id)
                .is_some_and(|s| s.state.is_active())
    })
    .await;

    let resumed = b.manager.session(session.local_id).unwrap();
    assert!(resumed.resumed, "the same session continues");
    assert_eq!(resumed.session_id, session.session_id);
    assert_eq!(resumed.reconnects, 1);
    // No duplicate session and no leaked entry on the accepting side.
    assert_eq!(a.manager.sessions().len(), 1);
    let incoming = a.manager.session(incoming_id).unwrap();
    assert_eq!(incoming.session_id, session.session_id);
    assert_eq!(incoming.reconnects, 1);
    assert!(incoming.resumed);

    // The session keeps working and message numbering continues.
    assert_eq!(
        b.manager
            .send_text(session.local_id, "after".into())
            .await
            .unwrap(),
        2
    );
    wait_for("the text after the outage", WAIT, || a.texts().len() == 2).await;
    assert_eq!(a.texts()[1], (b.id(), 2, "after".to_owned()));
    let samples = resumed.rtt.samples;
    wait_for("heartbeats to continue", WAIT, || {
        b.manager.session(session.local_id).unwrap().rtt.samples > samples
    })
    .await;
}

#[tokio::test]
async fn an_outage_longer_than_the_resume_window_starts_a_new_session() {
    let mut short = settings("a");
    short.session.resume_ttl_ms = 500;
    let a = Node::start_with(short, Arc::new(NoNodeVerification));
    let b = Node::start("b");
    let relay = Relay::start(a.addr).await;
    let request = ConnectRequest {
        pairing_code: Some(a.start_pairing()),
        ..b.request(relay.addr, None)
    };
    let session = b.manager.connect(request).await.unwrap();
    wait_for("the incoming session", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;

    relay.block();
    // The accepting side gives the session up and frees it.
    wait_for("the accepting side to clean up", WAIT, || {
        a.manager.sessions().is_empty()
    })
    .await;
    relay.unblock();

    wait_for("a new session", WAIT, || {
        b.manager
            .session(session.local_id)
            .is_some_and(|s| s.state.is_active())
            && a.manager.sessions().len() == 1
    })
    .await;
    let renewed = b.manager.session(session.local_id).unwrap();
    assert!(!renewed.resumed);
    assert_ne!(renewed.session_id, session.session_id);
    assert_eq!(renewed.reconnects, 1);
    assert_eq!(a.manager.sessions()[0].session_id, renewed.session_id);
    // Re-authentication used the stored pairing; no pairing code was needed.
    assert!(!a.pairing.is_active());
}

#[tokio::test]
async fn closing_a_session_while_it_reconnects_stops_the_retries() {
    let a = Node::start("a");
    let b = Node::start("b");
    let relay = Relay::start(a.addr).await;
    let request = ConnectRequest {
        pairing_code: Some(a.start_pairing()),
        ..b.request(relay.addr, None)
    };
    let session = b.manager.connect(request).await.unwrap();

    relay.block();
    wait_for("reconnecting", WAIT, || {
        matches!(
            b.manager.session(session.local_id).unwrap().state,
            SessionState::Reconnecting { .. }
        )
    })
    .await;
    b.manager.close(session.local_id).await.unwrap();
    wait_for("the session to be removed", WAIT, || {
        b.manager.sessions().is_empty()
    })
    .await;
    assert_eq!(
        b.closed_reason(session.local_id),
        Some(FailureKind::ClosedByUser)
    );

    // Nothing reconnects after the network returns.
    relay.unblock();
    wait_for(
        "the accepting side to give up",
        Duration::from_secs(10),
        || a.manager.sessions().is_empty(),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(a.manager.sessions().is_empty() && b.manager.sessions().is_empty());
}

#[tokio::test]
async fn reconnect_attempts_can_be_limited() {
    let a = Node::start("a");
    let mut limited = settings("b");
    limited.session.reconnect_max_attempts = 2;
    let b = Node::start_with(limited, Arc::new(NoNodeVerification));
    let relay = Relay::start(a.addr).await;
    let request = ConnectRequest {
        pairing_code: Some(a.start_pairing()),
        ..b.request(relay.addr, None)
    };
    let session = b.manager.connect(request).await.unwrap();

    relay.block();
    wait_for(
        "the session to be given up",
        Duration::from_secs(15),
        || b.manager.sessions().is_empty(),
    )
    .await;
    let reason = b.closed_reason(session.local_id).unwrap();
    assert!(
        matches!(reason, FailureKind::Timeout | FailureKind::Network),
        "{reason:?}"
    );
}

#[tokio::test]
async fn shutdown_closes_sessions_and_refuses_new_ones() {
    let a = Node::start("a");
    let b = Node::start("b");
    let mut no_retry = b.request(a.addr, None);
    no_retry.pairing_code = Some(a.start_pairing());
    no_retry.auto_reconnect = false;
    let session = b.manager.connect(no_retry).await.unwrap();
    wait_for("the incoming session", WAIT, || {
        a.manager.sessions().len() == 1
    })
    .await;

    a.manager.shutdown(Duration::from_secs(2)).await;
    assert!(a.manager.sessions().is_empty());
    wait_for("the peer to be told", WAIT, || {
        b.manager.sessions().is_empty()
    })
    .await;
    assert_eq!(
        b.closed_reason(session.local_id),
        Some(FailureKind::ShuttingDown)
    );

    // New connections are turned away, incoming and outgoing.
    let error = b
        .manager
        .connect(b.request(a.addr, Some(a.id())))
        .await
        .unwrap_err();
    assert!(
        error.is_retryable() || error.kind == FailureKind::ClosedByPeer,
        "{error:?}"
    );
    let error = a
        .manager
        .connect(a.request(b.addr, Some(b.id())))
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::ShuttingDown);
    a.listener.close(close_code::SHUTDOWN, "shutdown");
}

// --------------------------------------------------------------------- //
// Misbehaving peers (raw QUIC clients)
// --------------------------------------------------------------------- //

#[tokio::test]
async fn a_peer_that_skips_the_handshake_is_rejected() {
    let a = Node::start("a");
    let raw = DeviceIdentity::generate().unwrap();
    let connector = Connector::bind(LOOPBACK, &settings("raw").network).unwrap();
    let connection = connector.connect(&raw, a.addr, Some(a.id())).await.unwrap();
    let (mut tx, mut rx) = connection.open_control().await.unwrap();

    // A session message before any hello.
    tx.send(
        SessionId::ZERO,
        &Message::Text(Text {
            seq: 1,
            text: "let me in".into(),
        }),
    )
    .await
    .unwrap();
    match rx.recv().await.unwrap().message {
        Message::Error(error) => {
            assert!(error.fatal);
            assert_eq!(error.code, tsremote_protocol::ErrorCode::UNEXPECTED_MESSAGE);
        }
        other => panic!("expected an error, got {other:?}"),
    }
    let closed = tokio::time::timeout(WAIT, connection.closed())
        .await
        .unwrap();
    assert_eq!(
        closed.peer_close_code(),
        Some(close_code::PROTOCOL_ERROR),
        "{closed:?}"
    );
    wait_for("the rejection event", WAIT, || {
        a.rejections().contains(&FailureKind::Protocol)
    })
    .await;
    assert!(a.manager.sessions().is_empty());
}

#[tokio::test]
async fn garbage_instead_of_a_handshake_is_rejected() {
    let a = Node::start("a");
    let raw = DeviceIdentity::generate().unwrap();
    let connector = Connector::bind(LOOPBACK, &settings("raw").network).unwrap();
    let connection = connector.connect(&raw, a.addr, Some(a.id())).await.unwrap();
    let (mut tx, _rx) = connection.open_control().await.unwrap();
    tx.write_raw(&[0x5A; 200]).await.unwrap();
    let closed = tokio::time::timeout(WAIT, connection.closed())
        .await
        .unwrap();
    assert!(
        matches!(
            closed,
            NetworkError::ClosedByPeer { .. } | NetworkError::ClosedLocally
        ),
        "{closed:?}"
    );
    wait_for("the rejection event", WAIT, || {
        a.rejections().contains(&FailureKind::Protocol)
    })
    .await;
    assert!(a.manager.sessions().is_empty());
}

#[tokio::test]
async fn a_silent_peer_is_disconnected_after_the_authentication_deadline() {
    let mut quick = settings("a");
    quick.network.auth_timeout_ms = 500;
    let a = Node::start_with(quick, Arc::new(NoNodeVerification));
    let raw = DeviceIdentity::generate().unwrap();
    let connector = Connector::bind(LOOPBACK, &settings("raw").network).unwrap();
    let connection = connector.connect(&raw, a.addr, Some(a.id())).await.unwrap();
    // Connected at the TLS level, but never says a word.
    let started = Instant::now();
    let closed = tokio::time::timeout(WAIT, connection.closed())
        .await
        .unwrap();
    assert_eq!(
        closed.peer_close_code(),
        Some(close_code::TIMEOUT),
        "{closed:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    wait_for("the rejection event", WAIT, || {
        a.rejections().contains(&FailureKind::Timeout)
    })
    .await;
}

#[tokio::test]
async fn pending_handshakes_are_limited() {
    let mut tight = settings("a");
    tight.network.max_unauthenticated = 2;
    tight.network.auth_timeout_ms = 1_500;
    let a = Node::start_with(tight, Arc::new(NoNodeVerification));
    let raw = DeviceIdentity::generate().unwrap();
    let net = settings("raw").network;

    // Two silent connections occupy every pending slot.
    let mut held = Vec::new();
    for _ in 0..2 {
        let connector = Connector::bind(LOOPBACK, &net).unwrap();
        let connection = connector.connect(&raw, a.addr, Some(a.id())).await.unwrap();
        held.push((connector, connection));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The third is refused outright.
    let connector = Connector::bind(LOOPBACK, &net).unwrap();
    assert!(connector.connect(&raw, a.addr, Some(a.id())).await.is_err());

    // Once the silent ones time out, the device serves peers again.
    let b = Node::start("b");
    wait_for("slots to free up", WAIT, || {
        held.iter().all(|(_, c)| c.close_reason().is_some())
    })
    .await;
    b.pair_with(&a).await;
}

// --------------------------------------------------------------------- //
// Screen sharing and input
// --------------------------------------------------------------------- //

fn picture(n: u8, keyframe: bool) -> VideoPacket {
    VideoPacket {
        width: 640,
        height: 360,
        timestamp_us: u64::from(n) * 33_333,
        keyframe,
        data: vec![n; 20_000 + usize::from(n) * 1000],
    }
}

fn video_request() -> VideoRequest {
    VideoRequest {
        display: 0,
        max_width: 1920,
        fps: 30,
        bitrate_kbps: 4000,
        keyframe: true,
    }
}

impl Node {
    fn has_event(&self, check: impl Fn(&SessionEvent) -> bool) -> bool {
        self.events.lock().unwrap().iter().any(check)
    }

    fn count_events(&self, check: impl Fn(&SessionEvent) -> bool) -> usize {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| check(event))
            .count()
    }
}

#[tokio::test]
async fn notices_are_bounded_non_fatal_and_isolated_to_one_peer() {
    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let other = Node::start("other peer, not controlling this screen");
    let session = viewer.pair_with(&host).await;
    let other_session = other.pair_with(&host).await;
    wait_for("both incoming sessions", WAIT, || {
        host.manager.sessions().len() == 2
    })
    .await;
    let incoming = host
        .manager
        .sessions()
        .into_iter()
        .find(|info| info.peer_device_id == viewer.id())
        .unwrap()
        .local_id;
    let message = "Windows rejected input to a higher-privilege foreground window.".to_owned();
    host.manager
        .send_notice(incoming, message.clone())
        .await
        .unwrap();
    wait_for("the targeted input diagnostic", WAIT, || {
        viewer.has_event(|event| {
            matches!(event, SessionEvent::Notice { local_id, message: got }
            if *local_id == session.local_id && *got == message)
        })
    })
    .await;
    // A non-fatal notice must leave the same control stream usable.
    host.manager
        .send_text(incoming, "after the diagnostic".into())
        .await
        .unwrap();
    wait_for("text after the notice", WAIT, || {
        viewer
            .texts()
            .iter()
            .any(|(_, _, text)| text == "after the diagnostic")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!other.has_event(|event| matches!(event, SessionEvent::Notice { .. })));
    assert!(!host.has_event(|event| matches!(event, SessionEvent::Notice { .. })));
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );
    assert!(
        other
            .manager
            .session(other_session.local_id)
            .unwrap()
            .state
            .is_active()
    );
    assert!(host.manager.session(incoming).unwrap().state.is_active());
    // Bound UTF-8 bytes before any network write and reject unknown IDs.
    let oversized = "你".repeat(tsremote_protocol::limits::MAX_REASON_BYTES);
    assert_eq!(
        host.manager
            .send_notice(incoming, oversized)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    assert!(host.manager.send_notice(u64::MAX, message).await.is_err());
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );
}

#[tokio::test]
async fn pictures_and_input_flow_between_paired_devices() {
    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let session = viewer.pair_with(&host).await;
    assert!(
        session
            .permissions
            .contains(Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT)
    );
    wait_for("the incoming session", WAIT, || {
        host.manager.sessions().len() == 1
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;
    assert!(!host.manager.is_video_active(incoming));
    assert!(!viewer.manager.is_video_active(session.local_id));

    // The viewer asks; the host application learns about it.
    let mut pictures = viewer.manager.subscribe_video(session.local_id).unwrap();
    viewer
        .manager
        .request_video(session.local_id, video_request())
        .await
        .unwrap();
    wait_for("the request to arrive", WAIT, || {
        host.has_event(|e| {
            matches!(e, SessionEvent::VideoRequested { local_id, request }
            if *local_id == incoming && *request == video_request())
        })
    })
    .await;
    assert!(host.manager.is_video_active(incoming));
    assert!(viewer.manager.is_video_active(session.local_id));

    // The host application sends pictures; they arrive complete and in order,
    // while heartbeats keep flowing on the control stream.
    let sender = host
        .manager
        .video_sender(incoming)
        .expect("the session is connected");
    for n in 0..12u8 {
        sender.send(picture(n, n == 0)).await.unwrap();
    }
    for n in 0..12u8 {
        let got = tokio::time::timeout(WAIT, pictures.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*got, picture(n, n == 0), "picture {n}");
    }
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );

    // Input goes the other way.
    let input = vec![
        InputEvent::MouseMove { x: 100, y: 200 },
        InputEvent::Key {
            vk: 0x41,
            down: true,
        },
        InputEvent::Text {
            text: "你好".into(),
        },
    ];
    viewer
        .manager
        .send_input(session.local_id, input.clone())
        .await
        .unwrap();
    wait_for("the input to arrive", WAIT, || {
        host.has_event(|e| {
            matches!(e, SessionEvent::Input { local_id, events }
            if *local_id == incoming && *events == input)
        })
    })
    .await;

    // Malformed input is refused locally and does not end the session.
    let error = viewer
        .manager
        .send_input(
            session.local_id,
            vec![InputEvent::Key { vk: 0, down: true }],
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::InvalidRequest);
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );

    // Stopping is announced to the host.
    viewer.manager.stop_video(session.local_id).await.unwrap();
    assert!(!viewer.manager.is_video_active(session.local_id));
    wait_for("the stop to arrive", WAIT, || {
        host.has_event(
            |e| matches!(e, SessionEvent::VideoStopped { local_id } if *local_id == incoming),
        )
    })
    .await;
    assert!(!host.manager.is_video_active(incoming));
}

#[tokio::test]
async fn large_video_frames_exceeding_the_send_window_keep_control_responsive() {
    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let session = viewer.pair_with(&host).await;
    wait_for("incoming video host", WAIT, || {
        !host.manager.sessions().is_empty()
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;
    let mut pictures = viewer.manager.subscribe_video(session.local_id).unwrap();
    viewer
        .manager
        .request_video(session.local_id, video_request())
        .await
        .unwrap();
    let sender = host.manager.video_sender(incoming).unwrap();
    let expected = VideoPacket {
        width: 3840,
        height: 2160,
        timestamp_us: 1,
        keyframe: true,
        data: vec![0x6d; 4 * 1024 * 1024],
    };
    sender.send(expected.clone()).await.unwrap();
    viewer
        .manager
        .send_input(
            session.local_id,
            vec![InputEvent::MouseMove { x: 17, y: 23 }],
        )
        .await
        .unwrap();
    let received = tokio::time::timeout(Duration::from_secs(10), pictures.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*received, expected);
    wait_for("input alongside a large video frame", WAIT, || {
        host.has_event(|event| {
            matches!(event, SessionEvent::Input { local_id, events }
            if *local_id == incoming && events == &[InputEvent::MouseMove { x: 17, y: 23 }])
        })
    })
    .await;
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );
}

#[tokio::test]
async fn screen_and_input_need_their_own_permissions() {
    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let first = viewer.pair_with(&host).await;
    viewer.manager.close(first.local_id).await.unwrap();
    wait_for("sessions to end", WAIT, || {
        host.manager.sessions().is_empty()
    })
    .await;

    // The device may still connect, but neither see nor control.
    assert!(
        host.trust
            .set_permissions(&viewer.id(), Permissions::INCOMING_SESSION)
            .unwrap()
    );
    let session = viewer
        .manager
        .connect(viewer.request(host.addr, Some(host.id())))
        .await
        .unwrap();
    assert!(!session.permissions.contains(Permissions::VIEW_SCREEN));
    wait_for("the incoming session", WAIT, || {
        host.manager.sessions().len() == 1
    })
    .await;

    viewer
        .manager
        .request_video(session.local_id, video_request())
        .await
        .unwrap();
    viewer
        .manager
        .send_input(session.local_id, vec![InputEvent::MouseMove { x: 1, y: 1 }])
        .await
        .unwrap();
    // The viewer is told that sharing was refused.
    wait_for("the refusal", WAIT, || {
        viewer.has_event(|e| matches!(e, SessionEvent::Notice { message, .. } if message.contains("view its screen")))
            && viewer.has_event(|e| matches!(e, SessionEvent::VideoStopped { local_id } if *local_id == session.local_id))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The host application never saw a request or an input event.
    assert!(!host.has_event(|e| matches!(
        e,
        SessionEvent::VideoRequested { .. } | SessionEvent::Input { .. }
    )));
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );

    // A controlled device cannot push pictures or input to its controller.
    let incoming = host.manager.sessions()[0].local_id;
    host.manager
        .request_video(incoming, video_request())
        .await
        .unwrap();
    host.manager
        .send_input(incoming, vec![InputEvent::MouseMove { x: 1, y: 1 }])
        .await
        .unwrap();
    wait_for("the refusal for the reverse direction", WAIT, || {
        host.has_event(|e| matches!(e, SessionEvent::Notice { .. }))
    })
    .await;
    assert!(!viewer.has_event(|e| matches!(
        e,
        SessionEvent::VideoRequested { .. } | SessionEvent::Input { .. }
    )));
}

#[tokio::test]
async fn clipboard_text_flows_both_ways_and_needs_its_permission() {
    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let session = viewer.pair_with(&host).await;
    wait_for("the incoming session", WAIT, || {
        host.manager.sessions().len() == 1
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;

    // Controller -> controlled device.
    viewer
        .manager
        .send_clipboard(session.local_id, "copied on the viewer 文本".into())
        .await
        .unwrap();
    wait_for("the text at the host", WAIT, || {
        host.has_event(|e| {
            matches!(e, SessionEvent::Clipboard { local_id, from_controller: true, text }
                if *local_id == incoming && text == "copied on the viewer 文本")
        })
    })
    .await;

    // Controlled device -> controller.
    host.manager
        .send_clipboard(incoming, "copied on the host".into())
        .await
        .unwrap();
    wait_for("the text at the viewer", WAIT, || {
        viewer.has_event(|e| {
            matches!(e, SessionEvent::Clipboard { local_id, from_controller: false, text }
                if *local_id == session.local_id && text == "copied on the host")
        })
    })
    .await;

    // Malformed text is refused before it is sent; the session survives.
    assert!(
        viewer
            .manager
            .send_clipboard(session.local_id, String::new())
            .await
            .is_err()
    );
    assert!(
        viewer
            .manager
            .send_clipboard(session.local_id, "a\0b".into())
            .await
            .is_err()
    );
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );

    // Without the permission the host ignores what the viewer sends.
    viewer.manager.close(session.local_id).await.unwrap();
    wait_for("sessions to end", WAIT, || {
        host.manager.sessions().is_empty()
    })
    .await;
    assert!(
        host.trust
            .set_permissions(
                &viewer.id(),
                Permissions::INCOMING_SESSION | Permissions::VIEW_SCREEN
            )
            .unwrap()
    );
    let second = viewer
        .manager
        .connect(viewer.request(host.addr, Some(host.id())))
        .await
        .unwrap();
    assert!(!second.permissions.contains(Permissions::CLIPBOARD));
    viewer
        .manager
        .send_clipboard(second.local_id, "must not arrive".into())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!host.has_event(
        |e| matches!(e, SessionEvent::Clipboard { text, .. } if text == "must not arrive")
    ));
    assert!(
        viewer
            .manager
            .session(second.local_id)
            .unwrap()
            .state
            .is_active()
    );
}

#[tokio::test]
async fn microphone_tunnel_requires_an_active_authorized_view_and_stops_with_video() {
    use tsremote_protocol::message::{AudioOutput, MicrophoneCommand, MicrophoneState};
    let host = Node::start("microphone-host");
    let viewer = Node::start("microphone-viewer");
    let session = viewer.pair_with(&host).await;
    wait_for("incoming microphone session", WAIT, || {
        !host.manager.sessions().is_empty()
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;
    viewer
        .manager
        .configure_microphone(session.local_id, MicrophoneCommand::ListOutputs)
        .await
        .unwrap();
    wait_for("microphone refusal before viewing", WAIT, || viewer.has_event(|event| matches!(event, SessionEvent::MicrophoneState { state, .. } if state.error.is_some()))).await;
    assert!(!host.has_event(|event| matches!(event, SessionEvent::MicrophoneConfigure { .. })));

    viewer
        .manager
        .request_video(session.local_id, video_request())
        .await
        .unwrap();
    wait_for("active remote view", WAIT, || {
        host.has_event(|event| matches!(event, SessionEvent::VideoRequested { .. }))
    })
    .await;
    let command = MicrophoneCommand::Start {
        output_device: "existing-virtual-cable".into(),
    };
    viewer
        .manager
        .configure_microphone(session.local_id, command.clone())
        .await
        .unwrap();
    wait_for("explicit selected microphone output", WAIT, || host.has_event(|event| matches!(event, SessionEvent::MicrophoneConfigure { local_id, command: received } if *local_id == incoming && *received == command))).await;
    let state = MicrophoneState {
        outputs: vec![AudioOutput {
            id: "existing-virtual-cable".into(),
            name: "Existing virtual cable".into(),
        }],
        active_output: Some("existing-virtual-cable".into()),
        error: None,
    };
    host.manager
        .send_microphone_state(incoming, state.clone())
        .await
        .unwrap();
    wait_for("microphone route confirmation", WAIT, || viewer.has_event(|event| matches!(event, SessionEvent::MicrophoneState { state: received, .. } if *received == state))).await;
    let sender = viewer.manager.microphone_sender(session.local_id).unwrap();
    sender.send(vec![1, 2, 3]).await.unwrap();
    wait_for("microphone datagram at the host", WAIT, || host.has_event(|event| matches!(event, SessionEvent::MicrophoneFrame { local_id, data, .. } if *local_id == incoming && data == &[1, 2, 3]))).await;
    // The host cannot use this channel to send microphone data back to its controller.
    host.manager
        .microphone_sender(incoming)
        .unwrap()
        .send(vec![7, 8, 9])
        .await
        .unwrap();
    viewer.manager.stop_video(session.local_id).await.unwrap();
    wait_for("video stopped before late voice packet", WAIT, || {
        host.has_event(|event| matches!(event, SessionEvent::VideoStopped { .. }))
    })
    .await;
    sender.send(vec![4, 5, 6]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!host.has_event(
        |event| matches!(event, SessionEvent::MicrophoneFrame { data, .. } if data == &[4, 5, 6])
    ));
    assert!(!viewer.has_event(|event| matches!(event, SessionEvent::MicrophoneFrame { .. })));

    viewer.manager.close(session.local_id).await.unwrap();
    wait_for("closed microphone session", WAIT, || {
        host.manager.sessions().is_empty()
    })
    .await;
    host.trust
        .set_permissions(
            &viewer.id(),
            Permissions::INCOMING_SESSION | Permissions::VIEW_SCREEN | Permissions::CONTROL_INPUT,
        )
        .unwrap();
    let restricted = viewer
        .manager
        .connect(viewer.request(host.addr, Some(host.id())))
        .await
        .unwrap();
    viewer
        .manager
        .request_video(restricted.local_id, video_request())
        .await
        .unwrap();
    viewer
        .manager
        .configure_microphone(restricted.local_id, MicrophoneCommand::ListOutputs)
        .await
        .unwrap();
    wait_for("microphone refusal without audio permission", WAIT, || viewer.has_event(|event| matches!(event, SessionEvent::MicrophoneState { local_id, state } if *local_id == restricted.local_id && state.error.is_some()))).await;
}

/// Collects one incoming file the way an application would.
async fn collect_file(mut file: tsremote_session::IncomingFile) -> (Vec<u8>, bool) {
    use tsremote_session::FileEvent;
    let mut content = Vec::new();
    let mut complete = false;
    while let Some(event) = file.events.recv().await {
        match event {
            FileEvent::Data(data) => content.extend_from_slice(&data),
            FileEvent::End => complete = true,
        }
    }
    let verdict = if complete {
        Ok(format!("saved {} ({} bytes)", file.name, content.len()))
    } else {
        Err("incomplete".to_owned())
    };
    let _ = file.verdict.send(verdict);
    (content, complete)
}

#[tokio::test]
async fn files_travel_from_the_controller_to_the_controlled_device() {
    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let session = viewer.pair_with(&host).await;
    let mut incoming = host.manager.take_incoming_files().unwrap();
    assert!(host.manager.take_incoming_files().is_none(), "taken once");

    // 1. A file of several chunks arrives complete and unchanged.
    let content: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
    let mut sender = viewer
        .manager
        .send_file(
            session.local_id,
            "报告 final.bin".into(),
            content.len() as u64,
        )
        .await
        .unwrap();
    let receiving = tokio::spawn(async move {
        let file = incoming.recv().await.unwrap();
        let info = (file.name.clone(), file.size, file.peer_name.clone());
        let (content, complete) = collect_file(file).await;
        (info, content, complete, incoming)
    });
    for chunk in content.chunks(200_000) {
        sender.send(chunk.to_vec()).await.unwrap();
    }
    assert_eq!(sender.remaining(), 0);
    let answer = sender.finish().await.unwrap();
    assert_eq!(answer, "saved 报告 final.bin (700000 bytes)");
    let ((name, size, peer), received, complete, mut incoming) = receiving.await.unwrap();
    assert_eq!((name.as_str(), size), ("报告 final.bin", 700_000));
    assert_eq!(peer, "viewer");
    assert!(complete);
    assert!(received == content, "the content changed on the way");

    // 2. An empty file is a file too.
    let sender = viewer
        .manager
        .send_file(session.local_id, "empty.txt".into(), 0)
        .await
        .unwrap();
    let receiving = tokio::spawn(async move {
        let file = incoming.recv().await.unwrap();
        let outcome = collect_file(file).await;
        (outcome, incoming)
    });
    assert_eq!(sender.finish().await.unwrap(), "saved empty.txt (0 bytes)");
    let ((received, complete), mut incoming) = receiving.await.unwrap();
    assert!(received.is_empty() && complete);

    // 3. Names that could leave the download folder never leave this device.
    for name in [r"..\evil.exe", "a/b", "NUL", ""] {
        let error = viewer
            .manager
            .send_file(session.local_id, name.into(), 1)
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, FailureKind::InvalidRequest, "{name:?}");
    }

    // 4. More or fewer bytes than announced are refused on the sending side.
    let mut sender = viewer
        .manager
        .send_file(session.local_id, "short.bin".into(), 10)
        .await
        .unwrap();
    assert!(sender.send(vec![0; 11]).await.is_err());
    sender.send(vec![0; 4]).await.unwrap();
    assert_eq!(
        sender.finish().await.unwrap_err().kind,
        FailureKind::InvalidRequest
    );
    // The receiver sees a transfer that was cut short and discards it.
    let file = incoming.recv().await.unwrap();
    let (received, complete) = collect_file(file).await;
    assert_eq!((received.len(), complete), (4, false));

    // 5. The application refuses a file: the sender learns why.
    let mut sender = viewer
        .manager
        .send_file(session.local_id, "unwanted.bin".into(), 3)
        .await
        .unwrap();
    let file = incoming.recv().await.unwrap();
    let _ = file.verdict.send(Err("the disk is full".to_owned()));
    drop(file.events);
    sender.send(vec![1, 2, 3]).await.ok();
    let error = sender.finish().await.unwrap_err();
    assert!(error.message.contains("the disk is full"), "{error:?}");

    // 6. The controlled device cannot push files to its controller.
    let reverse = host.manager.sessions()[0].local_id;
    let sender = host
        .manager
        .send_file(reverse, "pushed.bin".into(), 0)
        .await
        .unwrap();
    let error = sender.finish().await.unwrap_err();
    assert!(error.message.contains("does not accept files"), "{error:?}");

    // 7. Without the permission nothing reaches the application.
    viewer.manager.close(session.local_id).await.unwrap();
    wait_for("sessions to end", WAIT, || {
        host.manager.sessions().is_empty()
    })
    .await;
    assert!(
        host.trust
            .set_permissions(
                &viewer.id(),
                Permissions::INCOMING_SESSION | Permissions::VIEW_SCREEN
            )
            .unwrap()
    );
    let second = viewer
        .manager
        .connect(viewer.request(host.addr, Some(host.id())))
        .await
        .unwrap();
    let sender = viewer
        .manager
        .send_file(second.local_id, "denied.bin".into(), 0)
        .await
        .unwrap();
    let error = sender.finish().await.unwrap_err();
    assert_eq!(error.kind, FailureKind::PermissionDenied);
    assert!(incoming.try_recv().is_err());
    // The session survives all of this.
    assert!(
        viewer
            .manager
            .session(second.local_id)
            .unwrap()
            .state
            .is_active()
    );
}

#[tokio::test]
async fn sound_flows_from_the_controlled_device_to_its_controller() {
    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let session = viewer.pair_with(&host).await;
    wait_for("the incoming session", WAIT, || {
        host.manager.sessions().len() == 1
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;

    // The viewer asks; the host application is told.
    let mut sound = viewer.manager.subscribe_audio(session.local_id).unwrap();
    viewer
        .manager
        .request_audio(session.local_id, true)
        .await
        .unwrap();
    wait_for("the request", WAIT, || {
        host.has_event(|e| {
            matches!(e, SessionEvent::AudioRequested { local_id, enabled: true } if *local_id == incoming)
        })
    })
    .await;

    // Frames arrive numbered and unchanged. Datagrams may be lost, even on
    // one machine, so not every frame is required.
    let out = host.manager.audio_sender(incoming).unwrap();
    for n in 0..40u8 {
        out.try_send(vec![n; 300 + usize::from(n)]).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut received = Vec::new();
    while let Ok(Ok(frame)) = tokio::time::timeout(Duration::from_millis(500), sound.recv()).await {
        received.push(frame);
    }
    assert!(received.len() >= 30, "only {} of 40 frames", received.len());
    assert!(
        received.windows(2).all(|w| w[0].sequence < w[1].sequence),
        "frames out of order"
    );
    for frame in &received {
        let n = (frame.sequence - 1) as u8;
        assert_eq!(frame.data, vec![n; 300 + usize::from(n)]);
    }

    // A frame that does not fit a datagram is dropped; nothing breaks.
    out.try_send(vec![0; 5000]).unwrap();
    out.try_send(vec![7; 10]).unwrap();
    let frame = tokio::time::timeout(WAIT, sound.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(frame.data, vec![7; 10]);

    // Sound never flows towards the controlled device, and that device
    // cannot ask for the sound of its controller.
    let mut reverse = host.manager.subscribe_audio(incoming).unwrap();
    let back = viewer.manager.audio_sender(session.local_id).unwrap();
    back.try_send(vec![1; 100]).unwrap();
    host.manager.request_audio(incoming, true).await.unwrap();
    wait_for("the refusal", WAIT, || {
        host.has_event(
            |e| matches!(e, SessionEvent::Notice { message, .. } if message.contains("hear its sound")),
        )
    })
    .await;
    assert!(reverse.try_recv().is_err());
    assert!(!viewer.has_event(|e| matches!(e, SessionEvent::AudioRequested { .. })));

    // Switching it off is passed on too.
    viewer
        .manager
        .request_audio(session.local_id, false)
        .await
        .unwrap();
    wait_for("the end of the request", WAIT, || {
        host.has_event(|e| matches!(e, SessionEvent::AudioRequested { enabled: false, .. }))
    })
    .await;

    // Without the permission the request is refused and never reaches the
    // host application.
    viewer.manager.close(session.local_id).await.unwrap();
    wait_for("sessions to end", WAIT, || {
        host.manager.sessions().is_empty()
    })
    .await;
    assert!(
        host.trust
            .set_permissions(
                &viewer.id(),
                Permissions::INCOMING_SESSION | Permissions::VIEW_SCREEN
            )
            .unwrap()
    );
    let second = viewer
        .manager
        .connect(viewer.request(host.addr, Some(host.id())))
        .await
        .unwrap();
    let requests = |node: &Node| {
        node.count_events(|e| matches!(e, SessionEvent::AudioRequested { enabled: true, .. }))
    };
    let before = requests(&host);
    viewer
        .manager
        .request_audio(second.local_id, true)
        .await
        .unwrap();
    wait_for("the refusal without permission", WAIT, || {
        viewer.has_event(
            |e| matches!(e, SessionEvent::Notice { message, .. } if message.contains("hear its sound")),
        )
    })
    .await;
    assert_eq!(requests(&host), before);
    assert!(
        viewer
            .manager
            .session(second.local_id)
            .unwrap()
            .state
            .is_active()
    );
}

#[tokio::test]
async fn only_the_viewer_is_told_about_the_screen() {
    use tsremote_protocol::message::{DisplayDesc, ScreenInfo};

    let host = Node::start("host");
    let viewer = Node::start("viewer");
    let session = viewer.pair_with(&host).await;
    wait_for("the incoming session", WAIT, || {
        host.manager.sessions().len() == 1
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;
    let info = ScreenInfo {
        display: 1,
        displays: vec![
            DisplayDesc {
                width: 2560,
                height: 1440,
                primary: true,
            },
            DisplayDesc {
                width: 1920,
                height: 1080,
                primary: false,
            },
        ],
        cursor: tsremote_protocol::input::cursor::HAND,
    };

    host.manager
        .send_screen_info(incoming, info.clone())
        .await
        .unwrap();
    wait_for("the description", WAIT, || {
        viewer.has_event(|e| {
            matches!(e, SessionEvent::ScreenInfo { local_id, info: got }
                if *local_id == session.local_id && *got == info)
        })
    })
    .await;

    // The other way round it is ignored: a controlled device is not told
    // anything about the screen of its controller.
    viewer
        .manager
        .send_screen_info(session.local_id, info.clone())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!host.has_event(|e| matches!(e, SessionEvent::ScreenInfo { .. })));

    // More displays than the protocol allows are refused before sending.
    let too_many = ScreenInfo {
        displays: vec![info.displays[0]; 17],
        ..info
    };
    assert!(
        host.manager
            .send_screen_info(incoming, too_many)
            .await
            .is_err()
    );
    assert!(
        viewer
            .manager
            .session(session.local_id)
            .unwrap()
            .state
            .is_active()
    );
}

#[tokio::test]
async fn desktop_settings_require_an_active_authorized_remote_view() {
    use tsremote_protocol::message::{DesktopConfigure, DesktopMode, DesktopState};
    let host = Node::start("desktop-host");
    let viewer = Node::start("desktop-viewer");
    let session = viewer.pair_with(&host).await;
    wait_for("the incoming desktop session", WAIT, || {
        host.manager.sessions().len() == 1
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;
    assert_eq!(
        viewer
            .manager
            .install_virtual_display(session.local_id)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    let security = tsremote_protocol::message::SecurityConfigure { lock_on_end: true };
    let host_devices = tsremote_protocol::message::HostDevicesConfigure {
        mute_speakers: Some(true),
        virtual_display: None,
        disable_virtual_display: false,
    };
    assert_eq!(
        viewer
            .manager
            .configure_host_devices(session.local_id, host_devices.clone())
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    assert_eq!(
        viewer
            .manager
            .configure_security(session.local_id, security)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    let request = DesktopConfigure {
        display: 0,
        restore_mode: false,
        mode: Some(DesktopMode {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
        }),
        prevent_sleep: true,
    };
    assert_eq!(
        viewer
            .manager
            .configure_desktop(session.local_id, request.clone())
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    viewer
        .manager
        .request_video(
            session.local_id,
            VideoRequest {
                display: 0,
                max_width: 1280,
                fps: 30,
                bitrate_kbps: 4000,
                keyframe: true,
            },
        )
        .await
        .unwrap();
    viewer
        .manager
        .configure_desktop(session.local_id, request.clone())
        .await
        .unwrap();
    viewer
        .manager
        .configure_security(session.local_id, security)
        .await
        .unwrap();
    wait_for("the authorized security policy", WAIT, || {
        host.has_event(|e| matches!(e, SessionEvent::SecurityConfigure { local_id, request } if *local_id == incoming && *request == security))
    }).await;
    let security_state = tsremote_protocol::message::SecurityState { lock_on_end: true };
    viewer
        .manager
        .install_virtual_display(session.local_id)
        .await
        .unwrap();
    wait_for("the authorized host driver installer request", WAIT, || {
        host.has_event(|event| matches!(event, SessionEvent::VirtualDisplayInstall { local_id } if *local_id == incoming))
    }).await;
    let installed = tsremote_protocol::message::VirtualDisplayInstallResult {
        ok: true,
        reason: "host driver installed".into(),
    };
    host.manager
        .send_virtual_display_install_result(incoming, installed.clone())
        .await
        .unwrap();
    wait_for("the driver installer result", WAIT, || {
        viewer.has_event(|event| matches!(event, SessionEvent::VirtualDisplayInstallResult { local_id, result } if *local_id == session.local_id && *result == installed))
    }).await;
    assert_eq!(
        host.manager
            .install_virtual_display(incoming)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    assert_eq!(
        viewer
            .manager
            .send_virtual_display_install_result(session.local_id, installed)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    host.manager
        .send_security_state(incoming, security_state)
        .await
        .unwrap();
    wait_for("the security policy read-back", WAIT, || {
        viewer.has_event(|e| matches!(e, SessionEvent::SecurityState { local_id, state } if *local_id == session.local_id && *state == security_state))
    }).await;
    viewer
        .manager
        .configure_host_devices(session.local_id, host_devices.clone())
        .await
        .unwrap();
    wait_for("the authorized host devices request", WAIT, || {
        host.has_event(|e| matches!(e, SessionEvent::HostDevicesConfigure { local_id, request } if *local_id == incoming && *request == host_devices))
    }).await;
    let devices_state = tsremote_protocol::message::HostDevicesState {
        speakers_muted: true,
        mute_active: true,
        virtual_display: None,
        virtual_display_available: false,
        virtual_display_reason: Some("Signed driver required".into()),
    };
    host.manager
        .send_host_devices_state(incoming, devices_state.clone())
        .await
        .unwrap();
    wait_for("the host devices read-back", WAIT, || {
        viewer.has_event(|e| matches!(e, SessionEvent::HostDevicesState { local_id, state } if *local_id == session.local_id && *state == devices_state))
    }).await;
    assert_eq!(
        host.manager
            .configure_host_devices(incoming, host_devices.clone())
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    assert_eq!(
        host.manager
            .configure_security(incoming, security)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    wait_for("the authorized desktop request", WAIT, || {
        host.has_event(|e| matches!(e, SessionEvent::DesktopConfigure { local_id, request: got } if *local_id == incoming && *got == request))
    }).await;
    let state = DesktopState {
        display: 0,
        current: request.mode.unwrap(),
        supported: vec![request.mode.unwrap()],
        changed: true,
        prevent_sleep: true,
    };
    host.manager
        .send_desktop_state(incoming, state.clone())
        .await
        .unwrap();
    wait_for("the desktop state read-back", WAIT, || {
        viewer.has_event(|e| matches!(e, SessionEvent::DesktopState { local_id, state: got } if *local_id == session.local_id && *got == state))
    }).await;
    // The controlled device cannot change its controller's display.
    assert!(
        host.manager
            .configure_desktop(incoming, request.clone())
            .await
            .is_err()
    );
    viewer
        .manager
        .send_desktop_state(session.local_id, state)
        .await
        .unwrap();
    viewer.manager.stop_video(session.local_id).await.unwrap();
    assert_eq!(
        viewer
            .manager
            .install_virtual_display(session.local_id)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    assert_eq!(
        viewer
            .manager
            .configure_host_devices(session.local_id, host_devices.clone())
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    assert_eq!(
        viewer
            .manager
            .configure_security(session.local_id, security)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    assert!(
        viewer
            .manager
            .configure_desktop(session.local_id, request)
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!host.has_event(|e| matches!(e, SessionEvent::DesktopState { .. })));

    viewer.manager.close(session.local_id).await.unwrap();
    wait_for("the desktop session to close", WAIT, || {
        host.manager.sessions().is_empty()
    })
    .await;
    host.trust
        .set_permissions(
            &viewer.id(),
            Permissions::INCOMING_SESSION | Permissions::VIEW_SCREEN,
        )
        .unwrap();
    let limited = viewer
        .manager
        .connect(viewer.request(host.addr, Some(host.id())))
        .await
        .unwrap();
    viewer
        .manager
        .request_video(
            limited.local_id,
            VideoRequest {
                display: 0,
                max_width: 1280,
                fps: 30,
                bitrate_kbps: 4000,
                keyframe: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        viewer
            .manager
            .install_virtual_display(limited.local_id)
            .await
            .unwrap_err()
            .kind,
        FailureKind::PermissionDenied
    );
    assert_eq!(
        viewer
            .manager
            .configure_desktop(
                limited.local_id,
                DesktopConfigure {
                    display: 0,
                    mode: None,
                    restore_mode: false,
                    prevent_sleep: true
                }
            )
            .await
            .unwrap_err()
            .kind,
        FailureKind::PermissionDenied
    );
    assert_eq!(
        viewer
            .manager
            .configure_security(limited.local_id, security)
            .await
            .unwrap_err()
            .kind,
        FailureKind::PermissionDenied
    );
    assert_eq!(
        viewer
            .manager
            .configure_host_devices(limited.local_id, host_devices)
            .await
            .unwrap_err()
            .kind,
        FailureKind::PermissionDenied
    );
}

#[tokio::test]
async fn host_display_settings_require_an_active_authorized_remote_view() {
    use tsremote_protocol::message::{
        HostDisplayAction, HostDisplayConfigure, HostDisplayState, HostDisplayTarget,
    };
    let host = Node::start("display-host");
    let viewer = Node::start("display-viewer");
    let session = viewer.pair_with(&host).await;
    wait_for("the incoming display session", WAIT, || {
        host.manager.sessions().len() == 1
    })
    .await;
    let incoming = host.manager.sessions()[0].local_id;
    let request = HostDisplayConfigure {
        action: HostDisplayAction::OnlyVirtual { enabled: true },
    };
    let video = VideoRequest {
        display: 0,
        max_width: 1280,
        fps: 30,
        bitrate_kbps: 4000,
        keyframe: true,
    };
    assert_eq!(
        viewer
            .manager
            .configure_host_display(session.local_id, request.clone())
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    viewer
        .manager
        .request_video(session.local_id, video)
        .await
        .unwrap();
    viewer
        .manager
        .configure_host_display(session.local_id, request.clone())
        .await
        .unwrap();
    wait_for("the authorized host display request", WAIT, || {
        host.has_event(|event| matches!(event, SessionEvent::HostDisplayConfigure { local_id, request: got } if *local_id == incoming && *got == request))
    }).await;
    let state = HostDisplayState {
        targets: vec![HostDisplayTarget {
            device: r"\\.\DISPLAY2".into(),
            name: "Virtual Display".into(),
            active: true,
            is_virtual: true,
            scale_percent: Some(125),
            index: Some(1),
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
        }],
        only_virtual: true,
        virtual_limit: 4,
    };
    host.manager
        .send_host_display_state(incoming, state.clone())
        .await
        .unwrap();
    wait_for("the host display state read-back", WAIT, || {
        viewer.has_event(|event| matches!(event, SessionEvent::HostDisplayState { local_id, state: got } if *local_id == session.local_id && *got == state))
    }).await;
    assert_eq!(
        host.manager
            .configure_host_display(incoming, request.clone())
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    viewer.manager.stop_video(session.local_id).await.unwrap();
    assert_eq!(
        viewer
            .manager
            .configure_host_display(session.local_id, request.clone())
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidRequest
    );
    viewer.manager.close(session.local_id).await.unwrap();
    wait_for("the display session to close", WAIT, || {
        host.manager.sessions().is_empty()
    })
    .await;
    host.trust
        .set_permissions(
            &viewer.id(),
            Permissions::INCOMING_SESSION | Permissions::VIEW_SCREEN,
        )
        .unwrap();
    let limited = viewer
        .manager
        .connect(viewer.request(host.addr, Some(host.id())))
        .await
        .unwrap();
    viewer
        .manager
        .request_video(limited.local_id, video)
        .await
        .unwrap();
    assert_eq!(
        viewer
            .manager
            .configure_host_display(limited.local_id, request)
            .await
            .unwrap_err()
            .kind,
        FailureKind::PermissionDenied
    );
}
