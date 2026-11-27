//! Tests on the real Tailscale interface of the machine running them.
//!
//! `#[ignore]`d because they need a running Tailscale. Run with:
//!
//! ```text
//! cargo test -p tsremote-tests --test network -- --ignored --nocapture
//! ```
//!
//! They use one machine only: the listener is reached through this machine's
//! own Tailscale address. That proves the listener works on the Tailscale
//! interface and nowhere else; it says nothing about NAT traversal, DERP or
//! a second device. See `docs/testing.md` for the two-machine procedure.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tsremote_core::config::{BindMode, NetworkConfig, TailscaleConfig};
use tsremote_ipc::control::{ListenerView, Request, Response};
use tsremote_network::{Connector, Listener, NetworkError};
use tsremote_security::DeviceIdentity;
use tsremote_tailscale::{CliProvider, TailscaleProvider};
use tsremote_tests::{TestDaemon, call, free_udp_port, test_config, unique};

async fn tailscale_ip() -> Option<IpAddr> {
    let snapshot = CliProvider::new(&TailscaleConfig::default())
        .status()
        .await
        .ok()?;
    if !snapshot.backend.is_running() {
        println!("skipped: Tailscale is {}", snapshot.backend);
        return None;
    }
    snapshot.self_device?.preferred_address()
}

#[tokio::test]
#[ignore = "requires a running Tailscale"]
async fn the_listener_is_reachable_on_the_tailscale_address_only() {
    let Some(ip) = tailscale_ip().await else {
        return;
    };
    let config = NetworkConfig {
        connect_timeout_ms: 1_500,
        ..NetworkConfig::default()
    };
    let server = DeviceIdentity::generate().unwrap();
    let client = DeviceIdentity::generate().unwrap();
    let listener = Listener::bind(SocketAddr::new(ip, 0), &server, &config).unwrap();
    let port = listener.local_addr().port();
    assert_eq!(listener.local_addr().ip(), ip);

    // Reachable through the Tailscale address.
    let connector = Connector::bind(ip, &config).unwrap();
    let (outgoing, incoming) = tokio::join!(
        connector.connect(&client, SocketAddr::new(ip, port), Some(server.device_id())),
        async {
            listener
                .accept()
                .await
                .unwrap()
                .accept(Duration::from_secs(5))
                .await
        }
    );
    let (outgoing, incoming) = (outgoing.unwrap(), incoming.unwrap());
    assert_eq!(outgoing.peer_device_id(), server.device_id());
    assert_eq!(
        incoming.remote_address().ip(),
        ip,
        "the source address is the Tailscale address"
    );
    println!(
        "QUIC handshake over the Tailscale address: ok (rtt {:?})",
        outgoing.rtt()
    );

    // Not reachable through the loopback interface on the same port.
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let connector = Connector::bind(loopback, &config).unwrap();
    let result = connector
        .connect(&client, SocketAddr::new(loopback, port), None)
        .await;
    assert!(
        matches!(result, Err(NetworkError::ConnectTimeout { .. })),
        "the listener must not answer on 127.0.0.1: {result:?}"
    );
    println!("same port on 127.0.0.1: no answer, as intended");
}

#[tokio::test]
#[ignore = "requires a running Tailscale"]
async fn the_daemon_binds_to_the_real_tailscale_address_and_lists_the_real_tailnet() {
    let Some(ip) = tailscale_ip().await else {
        return;
    };
    let mut config = test_config(free_udp_port(&ip.to_string()));
    config.network.bind = BindMode::Tailscale;
    config.tailscale.status_cache_ms = 2_000;
    let node = TestDaemon::start(&unique("real-ts"), config, None).await;

    assert_eq!(node.listener_addr().await.ip(), ip);
    let client = node.client().await;
    let Response::Status(status) = call(&client, Request::GetStatus).await.unwrap() else {
        panic!("unexpected response")
    };
    assert!(matches!(status.listener, ListenerView::Listening { addr } if addr.ip() == ip));
    assert!(status.tailscale.available);
    assert_eq!(status.tailscale.backend, "running");
    assert!(status.require_tailscale_identity);

    let Response::Devices(devices) = call(&client, Request::ListDevices { refresh: true })
        .await
        .unwrap()
    else {
        panic!("unexpected response")
    };
    let direct = CliProvider::new(&TailscaleConfig::default())
        .status()
        .await
        .unwrap();
    assert_eq!(
        devices.len(),
        direct.peers.len() + 1,
        "self plus every peer of the tailnet"
    );
    assert_eq!(devices.iter().filter(|d| d.device.is_self).count(), 1);
    println!(
        "daemon lists {} tailnet devices ({} online)",
        devices.len(),
        devices.iter().filter(|d| d.device.online).count()
    );
    drop(client);
    node.cleanup().await;
}
