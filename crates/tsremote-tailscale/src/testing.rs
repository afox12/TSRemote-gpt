//! Test doubles for the Tailscale provider.
//!
//! [`StaticProvider`] serves a snapshot held in memory. It exists so that
//! code depending on Tailscale can be tested on machines without a tailnet
//! and so that failure states (stopped, logged out, address change) can be
//! reproduced deterministically. **It is never used by the product binaries:**
//! they always talk to the real Tailscale through [`crate::CliProvider`].

use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;

use crate::error::TailscaleError;
use crate::model::{
    BackendState, ConnectionPath, Device, PingOptions, PingReply, PingReport, TailnetSnapshot,
    WhoisInfo,
};
use crate::provider::TailscaleProvider;

/// Builds a device entry for tests.
pub fn device(name: &str, stable_id: &str, addr: &str) -> Device {
    Device {
        stable_id: stable_id.to_owned(),
        node_key: format!("nodekey:{stable_id}"),
        name: name.to_owned(),
        host_name: name.to_uppercase(),
        dns_name: format!("{name}.example.ts.net"),
        os: "windows".to_owned(),
        addresses: vec![addr.parse().expect("valid test address")],
        online: true,
        ..Device::default()
    }
}

/// Builds a running snapshot for tests.
pub fn snapshot(self_device: Device, peers: Vec<Device>) -> TailnetSnapshot {
    TailnetSnapshot {
        backend: BackendState::Running,
        version: "test".to_owned(),
        tailnet_name: Some("example.ts.net".to_owned()),
        magic_dns_suffix: Some("example.ts.net".to_owned()),
        self_device: Some(Device {
            is_self: true,
            ..self_device
        }),
        peers,
        health: Vec::new(),
        auth_url: None,
        warnings: Vec::new(),
        fetched_at_unix_ms: 0,
    }
}

/// In-memory provider with call counters.
pub struct StaticProvider {
    state: Mutex<Result<TailnetSnapshot, TailscaleError>>,
    status_calls: AtomicU32,
    whois_calls: AtomicU32,
}

impl StaticProvider {
    pub fn new(state: Result<TailnetSnapshot, TailscaleError>) -> Self {
        Self {
            state: Mutex::new(state),
            status_calls: AtomicU32::new(0),
            whois_calls: AtomicU32::new(0),
        }
    }

    /// A running tailnet that only contains the local machine.
    pub fn running(self_name: &str, self_addr: &str) -> Self {
        Self::new(Ok(snapshot(
            device(self_name, "nSELF", self_addr),
            Vec::new(),
        )))
    }

    /// A provider whose every call fails with `error`.
    pub fn failing(error: TailscaleError) -> Self {
        Self::new(Err(error))
    }

    /// Replaces the served state.
    pub fn set(&self, state: Result<TailnetSnapshot, TailscaleError>) {
        *self.state.lock().expect("static provider lock") = state;
    }

    /// Applies `edit` to the served snapshot (no-op while an error is served).
    pub fn update(&self, edit: impl FnOnce(&mut TailnetSnapshot)) {
        if let Ok(snapshot) = self.state.lock().expect("static provider lock").as_mut() {
            edit(snapshot);
        }
    }

    pub fn status_calls(&self) -> u32 {
        self.status_calls.load(Ordering::SeqCst)
    }

    pub fn whois_calls(&self) -> u32 {
        self.whois_calls.load(Ordering::SeqCst)
    }

    fn current(&self) -> Result<TailnetSnapshot, TailscaleError> {
        self.state.lock().expect("static provider lock").clone()
    }
}

#[async_trait]
impl TailscaleProvider for StaticProvider {
    async fn status(&self) -> Result<TailnetSnapshot, TailscaleError> {
        self.status_calls.fetch_add(1, Ordering::SeqCst);
        self.current()
    }

    async fn whois(&self, addr: IpAddr) -> Result<Option<WhoisInfo>, TailscaleError> {
        self.whois_calls.fetch_add(1, Ordering::SeqCst);
        let snapshot = self.current()?;
        Ok(snapshot.device_by_address(addr).map(|d| WhoisInfo {
            stable_id: d.stable_id.clone(),
            node_key: d.node_key.clone(),
            name: d.name.clone(),
            dns_name: d.dns_name.clone(),
            addresses: d.addresses.clone(),
            user_login: d.user_login.clone(),
            tags: d.tags.clone(),
        }))
    }

    async fn ping(&self, addr: IpAddr, options: PingOptions) -> Result<PingReport, TailscaleError> {
        let snapshot = self.current()?;
        let Some(target) = snapshot.device_by_address(addr) else {
            return Ok(PingReport {
                error: Some("no matching peer".to_owned()),
                ..PingReport::default()
            });
        };
        if target.is_self {
            return Ok(PingReport {
                is_local: true,
                ..PingReport::default()
            });
        }
        if !target.online {
            return Ok(PingReport {
                timeouts: options.count,
                ..PingReport::default()
            });
        }
        let path = match &target.path {
            ConnectionPath::Unknown => ConnectionPath::Derp {
                region: "test".to_owned(),
            },
            other => other.clone(),
        };
        Ok(PingReport {
            replies: (0..options.count)
                .map(|_| PingReply {
                    path: path.clone(),
                    latency_micros: 1_000,
                })
                .collect(),
            ..PingReport::default()
        })
    }

    fn describe(&self) -> String {
        "static test provider".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_and_updates_the_snapshot() {
        let provider = StaticProvider::running("desk", "100.64.0.1");
        provider.update(|s| s.peers.push(device("laptop", "nLAP", "100.64.0.2")));
        let snapshot = provider.status().await.unwrap();
        assert_eq!(snapshot.peers.len(), 1);

        let who = provider
            .whois("100.64.0.2".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(who.stable_id, "nLAP");
        assert!(
            provider
                .whois("192.0.2.1".parse().unwrap())
                .await
                .unwrap()
                .is_none()
        );

        provider.set(Err(TailscaleError::ServiceNotRunning("stopped".into())));
        assert!(provider.status().await.is_err());
        assert!(provider.whois("100.64.0.2".parse().unwrap()).await.is_err());
    }

    #[tokio::test]
    async fn ping_behaviour() {
        let provider = StaticProvider::running("desk", "100.64.0.1");
        provider.update(|s| {
            s.peers.push(device("laptop", "nLAP", "100.64.0.2"));
            let mut off = device("old", "nOLD", "100.64.0.3");
            off.online = false;
            s.peers.push(off);
        });
        let options = PingOptions::default();
        let ok = provider
            .ping("100.64.0.2".parse().unwrap(), options)
            .await
            .unwrap();
        assert_eq!(ok.replies.len(), 3);
        let local = provider
            .ping("100.64.0.1".parse().unwrap(), options)
            .await
            .unwrap();
        assert!(local.is_local);
        let off = provider
            .ping("100.64.0.3".parse().unwrap(), options)
            .await
            .unwrap();
        assert_eq!(off.timeouts, 3);
        let none = provider
            .ping("192.0.2.1".parse().unwrap(), options)
            .await
            .unwrap();
        assert!(none.error.is_some());
    }
}
