//! Tests against the real Tailscale installation of the machine running them.
//!
//! They are `#[ignore]`d because CI runners have no Tailscale. Run them with:
//!
//! ```text
//! cargo test -p tsremote-tailscale --test real_cli -- --ignored --nocapture
//! ```
//!
//! Output is limited to counts and states so that logs can be shared without
//! exposing device names or addresses.

use std::time::Duration;

use tsremote_core::config::TailscaleConfig;
use tsremote_tailscale::{BackendState, CliProvider, PingOptions, TailscaleProvider};

fn provider() -> CliProvider {
    CliProvider::new(&TailscaleConfig::default())
}

#[tokio::test]
#[ignore = "requires a local Tailscale installation"]
async fn real_status_reports_this_machine_and_its_tailnet() {
    let provider = provider();
    println!("provider: {}", provider.describe());
    let snapshot = provider.status().await.expect("tailscale status");
    println!(
        "backend={} version={} peers={} online_peers={} warnings={} health={}",
        snapshot.backend,
        snapshot.version,
        snapshot.peers.len(),
        snapshot.peers.iter().filter(|p| p.online).count(),
        snapshot.warnings.len(),
        snapshot.health.len()
    );
    assert!(
        snapshot.warnings.is_empty(),
        "unparsed entries: {:?}",
        snapshot.warnings
    );
    assert!(!snapshot.version.is_empty());

    if snapshot.backend == BackendState::Running {
        let me = snapshot
            .self_device
            .as_ref()
            .expect("a running node knows itself");
        assert!(me.is_self);
        assert!(!me.stable_id.is_empty(), "self must have a stable node id");
        assert!(!me.name.is_empty());
        assert!(
            me.preferred_address().is_some(),
            "self must have a Tailscale address"
        );
        for peer in &snapshot.peers {
            assert!(
                !peer.stable_id.is_empty(),
                "every peer must have a stable node id"
            );
            assert!(!peer.name.is_empty(), "every peer must have a name");
            assert!(!peer.is_self);
        }
        let unique: std::collections::HashSet<_> =
            snapshot.peers.iter().map(|p| &p.stable_id).collect();
        assert_eq!(
            unique.len(),
            snapshot.peers.len(),
            "stable ids must be unique"
        );
    }
}

#[tokio::test]
#[ignore = "requires a local Tailscale installation that is running"]
async fn real_whois_identifies_this_machine_and_rejects_foreign_addresses() {
    let provider = provider();
    let snapshot = provider.status().await.expect("tailscale status");
    if snapshot.backend != BackendState::Running {
        println!("skipped: backend is {}", snapshot.backend);
        return;
    }
    let me = snapshot.self_device.as_ref().unwrap();
    let addr = me.preferred_address().unwrap();
    let who = provider
        .whois(addr)
        .await
        .expect("whois")
        .expect("own address belongs to the tailnet");
    assert_eq!(
        who.stable_id, me.stable_id,
        "whois and status must agree on the node id"
    );
    assert!(who.addresses.contains(&addr));

    // TEST-NET-1 (RFC 5737) is never a tailnet address.
    let foreign = provider
        .whois("192.0.2.1".parse().unwrap())
        .await
        .expect("whois");
    assert!(
        foreign.is_none(),
        "a non-tailnet address must not resolve to a node"
    );
    println!("whois: self resolved, foreign address rejected");
}

#[tokio::test]
#[ignore = "requires a local Tailscale installation that is running"]
async fn real_ping_reports_local_and_unknown_targets() {
    let provider = provider();
    let snapshot = provider.status().await.expect("tailscale status");
    if snapshot.backend != BackendState::Running {
        println!("skipped: backend is {}", snapshot.backend);
        return;
    }
    let options = PingOptions {
        count: 1,
        timeout: Duration::from_secs(2),
    };
    let own = snapshot
        .self_device
        .as_ref()
        .unwrap()
        .preferred_address()
        .unwrap();
    let local = provider.ping(own, options).await.expect("ping self");
    assert!(
        local.is_local,
        "pinging the own address must be recognised: {local:?}"
    );

    let unknown = provider
        .ping("192.0.2.1".parse().unwrap(), options)
        .await
        .expect("ping foreign");
    assert!(unknown.replies.is_empty());
    assert!(
        unknown.error.is_some(),
        "Tailscale must give a reason: {unknown:?}"
    );
    println!(
        "ping: local target recognised, foreign target refused ({:?})",
        unknown.error
    );
}
