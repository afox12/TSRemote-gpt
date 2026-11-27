//! End-to-end tests of the QUIC transport over the loopback interface.
//!
//! These exercise real UDP sockets and real TLS handshakes inside one
//! process. They are *not* a substitute for the two-machine tests over
//! Tailscale described in `docs/testing.md`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tsremote_core::SessionId;
use tsremote_core::config::NetworkConfig;
use tsremote_network::{Connector, Listener, NetworkError, PeerConnection, Role};
use tsremote_protocol::datagram::{Datagram, DatagramChannel};
use tsremote_protocol::message::{Heartbeat, Text};
use tsremote_protocol::{Message, ProtocolError, close_code};
use tsremote_security::DeviceIdentity;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const HANDSHAKE: Duration = Duration::from_secs(5);

fn net_config() -> NetworkConfig {
    NetworkConfig {
        connect_timeout_ms: 3_000,
        ..NetworkConfig::default()
    }
}

fn listener(identity: &DeviceIdentity, config: &NetworkConfig) -> Listener {
    Listener::bind(SocketAddr::new(LOOPBACK, 0), identity, config).unwrap()
}

/// Connects `client` to `server` and returns (initiator side, acceptor side).
async fn pair(
    client: &DeviceIdentity,
    server: &DeviceIdentity,
) -> (PeerConnection, PeerConnection, Listener, Connector) {
    let config = net_config();
    let listener = listener(server, &config);
    let connector = Connector::bind(LOOPBACK, &config).unwrap();
    let addr = listener.local_addr();
    let (outgoing, incoming) = tokio::join!(
        connector.connect(client, addr, Some(server.device_id())),
        async { listener.accept().await.unwrap().accept(HANDSHAKE).await }
    );
    (outgoing.unwrap(), incoming.unwrap(), listener, connector)
}

#[tokio::test]
async fn handshake_proves_both_identities_and_shares_a_channel_binding() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let (out, inc, listener, _connector) = pair(&a, &b).await;

    assert_eq!(out.peer_device_id(), b.device_id());
    assert_eq!(inc.peer_device_id(), a.device_id());
    assert_eq!(out.role(), Role::Initiator);
    assert_eq!(inc.role(), Role::Acceptor);
    assert_eq!(out.channel_binding(), inc.channel_binding());
    assert_ne!(out.channel_binding(), &[0u8; 32]);
    assert_eq!(out.remote_address(), listener.local_addr());
    assert_eq!(listener.open_connections(), 1);
    assert!(!format!("{out:?}").contains("channel_binding"));
}

#[tokio::test]
async fn channel_binding_differs_between_connections() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let (first, ..) = pair(&a, &b).await;
    let (second, ..) = pair(&a, &b).await;
    assert_ne!(first.channel_binding(), second.channel_binding());
}

#[tokio::test]
async fn frames_travel_in_both_directions() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let (out, inc, _l, _c) = pair(&a, &b).await;
    let session = SessionId::from_bytes([7; 16]);

    let server = tokio::spawn(async move {
        let (mut tx, mut rx) = inc.accept_control().await.unwrap();
        let mut received = Vec::new();
        for _ in 0..3 {
            received.push(rx.recv().await.unwrap());
        }
        tx.send(
            session,
            &Message::Text(Text {
                seq: 1,
                text: "reply".into(),
            }),
        )
        .await
        .unwrap();
        // The peer finishes its side after the third frame.
        assert!(matches!(rx.recv().await, Err(NetworkError::StreamFinished)));
        tx.finish(Duration::from_secs(2)).await;
        received
    });

    let (mut tx, mut rx) = out.open_control().await.unwrap();
    let big = "x".repeat(16 * 1024);
    let messages = [
        Message::Text(Text {
            seq: 1,
            text: "hello".into(),
        }),
        Message::Heartbeat(Heartbeat {
            seq: 9,
            timestamp_micros: 123,
        }),
        Message::Text(Text { seq: 2, text: big }),
    ];
    for message in &messages {
        tx.send(session, message).await.unwrap();
    }
    let reply = rx.recv().await.unwrap();
    assert_eq!(
        reply.message,
        Message::Text(Text {
            seq: 1,
            text: "reply".into()
        })
    );
    assert_eq!(reply.session_id(), session);
    tx.finish(Duration::from_secs(2)).await;

    let received = server.await.unwrap();
    for (frame, sent) in received.iter().zip(&messages) {
        assert_eq!(&frame.message, sent);
        assert_eq!(frame.session_id(), session);
    }
}

#[tokio::test]
async fn datagrams_travel_in_both_directions() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let (out, inc, _l, _c) = pair(&a, &b).await;
    assert!(
        out.max_datagram_size().unwrap() >= 1100 + 8,
        "{:?}",
        out.max_datagram_size()
    );

    let probe = Datagram::probe(5, 777, 64);
    out.send_datagram(&probe).unwrap();
    let got = tokio::time::timeout(HANDSHAKE, inc.read_datagram())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, probe);

    inc.send_datagram(&got.reply()).unwrap();
    let reply = tokio::time::timeout(HANDSHAKE, out.read_datagram())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.channel, DatagramChannel::ProbeReply);
    assert_eq!(reply.sequence, 5);
    assert_eq!(reply.probe_timestamp_micros(), Some(777));
}

#[tokio::test]
async fn pinned_connect_rejects_a_different_device() {
    let a = DeviceIdentity::generate().unwrap();
    let real = DeviceIdentity::generate().unwrap();
    let impostor = DeviceIdentity::generate().unwrap();
    let config = net_config();
    let listener = listener(&impostor, &config);
    let connector = Connector::bind(LOOPBACK, &config).unwrap();
    let addr = listener.local_addr();

    let (outgoing, incoming) =
        tokio::join!(connector.connect(&a, addr, Some(real.device_id())), async {
            listener.accept().await.unwrap().accept(HANDSHAKE).await
        });
    assert!(
        matches!(outgoing, Err(NetworkError::IdentityMismatch)),
        "{outgoing:?}"
    );
    // The impostor never gets an established connection either.
    assert!(incoming.is_err(), "{incoming:?}");
}

#[tokio::test]
async fn unpinned_connect_reports_the_actual_identity() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let config = net_config();
    let listener = listener(&b, &config);
    let connector = Connector::bind(LOOPBACK, &config).unwrap();
    let addr = listener.local_addr();
    let (outgoing, incoming) = tokio::join!(connector.connect(&a, addr, None), async {
        listener.accept().await.unwrap().accept(HANDSHAKE).await
    });
    assert_eq!(outgoing.unwrap().peer_device_id(), b.device_id());
    assert_eq!(incoming.unwrap().peer_device_id(), a.device_id());
}

#[tokio::test]
async fn wildcard_addresses_are_refused() {
    let identity = DeviceIdentity::generate().unwrap();
    for addr in ["0.0.0.0:0", "[::]:0"] {
        let result = Listener::bind(addr.parse().unwrap(), &identity, &net_config());
        assert!(matches!(result, Err(NetworkError::Config(_))), "{addr}");
    }
    assert!(matches!(
        Connector::bind(IpAddr::V4(Ipv4Addr::UNSPECIFIED), &net_config()),
        Err(NetworkError::Config(_))
    ));
}

#[tokio::test]
async fn a_port_in_use_is_reported() {
    let identity = DeviceIdentity::generate().unwrap();
    let first = listener(&identity, &net_config());
    let second = Listener::bind(first.local_addr(), &identity, &net_config());
    assert!(matches!(second, Err(NetworkError::Bind { .. })));
}

#[tokio::test]
async fn connecting_to_a_silent_port_times_out() {
    let identity = DeviceIdentity::generate().unwrap();
    // A plain UDP socket that never answers.
    let silent = std::net::UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).unwrap();
    let config = NetworkConfig {
        connect_timeout_ms: 600,
        ..NetworkConfig::default()
    };
    let connector = Connector::bind(LOOPBACK, &config).unwrap();
    let started = std::time::Instant::now();
    let result = connector
        .connect(&identity, silent.local_addr().unwrap(), None)
        .await;
    assert!(
        matches!(result, Err(NetworkError::ConnectTimeout { .. })),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(result.unwrap_err().is_transient());
}

#[tokio::test]
async fn refused_connection_is_reported() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let config = net_config();
    let listener = listener(&b, &config);
    let connector = Connector::bind(LOOPBACK, &config).unwrap();
    let addr = listener.local_addr();
    let (outgoing, ()) = tokio::join!(connector.connect(&a, addr, None), async {
        listener.accept().await.unwrap().refuse();
    });
    assert!(outgoing.is_err(), "{outgoing:?}");
}

#[tokio::test]
async fn close_code_and_reason_reach_the_peer() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let (out, inc, _l, _c) = pair(&a, &b).await;
    assert!(out.close_reason().is_none());
    inc.close(close_code::UNAUTHORIZED, "not paired\nwith this device");
    match tokio::time::timeout(HANDSHAKE, out.closed()).await.unwrap() {
        NetworkError::ClosedByPeer { code, reason } => {
            assert_eq!(code, close_code::UNAUTHORIZED);
            assert_eq!(
                reason, "not pairedwith this device",
                "control characters are removed"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(inc.closed().await, NetworkError::ClosedLocally));
    assert_eq!(
        out.close_reason().unwrap().peer_close_code(),
        Some(close_code::UNAUTHORIZED)
    );
}

#[tokio::test]
async fn keep_alive_holds_an_idle_connection_open() {
    // The detection of a peer that vanished without a close frame needs a
    // controllable network; it is covered by `tests/network` with a UDP relay.
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let config = NetworkConfig {
        idle_timeout_ms: 2_000,
        keep_alive_interval_ms: 500,
        connect_timeout_ms: 3_000,
        ..NetworkConfig::default()
    };
    let listener = listener(&b, &config);
    let connector = Connector::bind(LOOPBACK, &config).unwrap();
    let addr = listener.local_addr();
    let (outgoing, incoming) =
        tokio::join!(connector.connect(&a, addr, Some(b.device_id())), async {
            listener.accept().await.unwrap().accept(HANDSHAKE).await
        });
    let (out, inc) = (outgoing.unwrap(), incoming.unwrap());

    // No application traffic for longer than the idle timeout.
    tokio::time::sleep(Duration::from_millis(3_000)).await;
    assert!(
        out.close_reason().is_none(),
        "keep-alive must keep the connection alive"
    );
    assert!(inc.close_reason().is_none());
    assert!(out.stats().sent_packets > 0);
}

#[tokio::test]
async fn oversized_frame_is_rejected_before_its_payload_is_read() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();
    let (out, inc, _l, _c) = pair(&a, &b).await;

    let server = tokio::spawn(async move {
        let (_tx, mut rx) = inc.accept_control().await.unwrap();
        rx.recv().await
    });

    let (mut tx, _rx) = out.open_control().await.unwrap();
    // A valid Heartbeat header that announces a 4 GiB payload; no payload
    // bytes follow, so the receiver must decide from the header alone.
    let mut header = tsremote_protocol::FrameHeader {
        version: tsremote_protocol::Version::CURRENT,
        message_type: tsremote_protocol::MessageType::Heartbeat.code(),
        flags: tsremote_protocol::FrameFlags::NONE,
        session_id: SessionId::ZERO,
        payload_len: 0,
    }
    .encode();
    header[28..32].copy_from_slice(&u32::MAX.to_be_bytes());
    tx.write_raw(&header).await.unwrap();

    let result = tokio::time::timeout(HANDSHAKE, server)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            result,
            Err(NetworkError::Protocol(
                ProtocolError::PayloadTooLarge { .. }
            ))
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn garbage_and_truncated_frames_are_protocol_errors() {
    let a = DeviceIdentity::generate().unwrap();
    let b = DeviceIdentity::generate().unwrap();

    // Garbage instead of a frame.
    let (out, inc, _l, _c) = pair(&a, &b).await;
    let server = tokio::spawn(async move {
        let (_tx, mut rx) = inc.accept_control().await.unwrap();
        rx.recv().await
    });
    let (mut tx, _rx) = out.open_control().await.unwrap();
    tx.write_raw(&[0xAB; 64]).await.unwrap();
    let result = tokio::time::timeout(HANDSHAKE, server)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            result,
            Err(NetworkError::Protocol(ProtocolError::BadMagic(_)))
        ),
        "{result:?}"
    );

    // A stream that ends in the middle of a header.
    let (out, inc, _l2, _c2) = pair(&a, &b).await;
    let server = tokio::spawn(async move {
        let (_tx, mut rx) = inc.accept_control().await.unwrap();
        rx.recv().await
    });
    let (mut tx, _rx) = out.open_control().await.unwrap();
    tx.write_raw(b"TSRP\x01\x00").await.unwrap();
    tx.finish(Duration::from_secs(2)).await;
    let result = tokio::time::timeout(HANDSHAKE, server)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            result,
            Err(NetworkError::Protocol(ProtocolError::Truncated { .. }))
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn many_connections_are_served_concurrently() {
    let server = DeviceIdentity::generate().unwrap();
    let config = net_config();
    let listener = std::sync::Arc::new(listener(&server, &config));
    let addr = listener.local_addr();
    let server_id = server.device_id();

    let accept = {
        let listener = listener.clone();
        tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..8 {
                let incoming = listener.accept().await.unwrap();
                tasks.push(tokio::spawn(async move {
                    let connection = incoming.accept(HANDSHAKE).await.unwrap();
                    let (mut tx, mut rx) = connection.accept_control().await.unwrap();
                    let frame = rx.recv().await.unwrap();
                    tx.send(SessionId::ZERO, &frame.message).await.unwrap();
                    tx.finish(Duration::from_secs(2)).await;
                    connection.peer_device_id()
                }));
            }
            let mut ids = Vec::new();
            for task in tasks {
                ids.push(task.await.unwrap());
            }
            ids
        })
    };

    let mut clients = Vec::new();
    for i in 0..8u64 {
        clients.push(tokio::spawn(async move {
            let identity = DeviceIdentity::generate().unwrap();
            let connector = Connector::bind(LOOPBACK, &net_config()).unwrap();
            let connection = connector
                .connect(&identity, addr, Some(server_id))
                .await
                .unwrap();
            let (mut tx, mut rx) = connection.open_control().await.unwrap();
            let message = Message::Text(Text {
                seq: i + 1,
                text: format!("client {i}"),
            });
            tx.send(SessionId::ZERO, &message).await.unwrap();
            assert_eq!(rx.recv().await.unwrap().message, message);
            identity.device_id()
        }));
    }
    let mut client_ids = Vec::new();
    for client in clients {
        client_ids.push(client.await.unwrap());
    }
    let mut seen = accept.await.unwrap();
    seen.sort();
    client_ids.sort();
    assert_eq!(
        seen, client_ids,
        "every client was identified by its own key"
    );
}
