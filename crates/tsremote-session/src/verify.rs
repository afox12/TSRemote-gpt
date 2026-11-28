//! Verification of the Tailscale node behind a connection.
//!
//! The TLS layer proves which *TS Remote device* is on the other end. This
//! module answers a separate question: which *Tailscale node* do the packets
//! come from? Both identities are checked independently, so stealing one of
//! them (a device key, or access to the tailnet) is not enough.

use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tsremote_tailscale::TailscaleProvider;

/// A Tailscale node as far as the session layer cares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    /// Tailscale's stable node id.
    pub stable_id: String,
    /// Display name of the node.
    pub name: String,
}

/// Maps a source address to the Tailscale node that owns it.
#[async_trait]
pub trait NodeVerifier: Send + Sync + 'static {
    /// `Ok(None)` means the address belongs to no node of the tailnet.
    /// `Err` means the question could not be answered (Tailscale stopped...).
    async fn verify(&self, addr: IpAddr) -> Result<Option<NodeInfo>, String>;
}

/// Asks the local Tailscale daemon (`tailscale whois`).
pub struct TailscaleNodeVerifier<P> {
    provider: Arc<P>,
}

impl<P> TailscaleNodeVerifier<P> {
    pub fn new(provider: Arc<P>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl<P: TailscaleProvider> NodeVerifier for TailscaleNodeVerifier<P> {
    async fn verify(&self, addr: IpAddr) -> Result<Option<NodeInfo>, String> {
        match self.provider.whois(addr).await {
            Ok(Some(info)) => {
                // whois alone may describe a shared or stale node. Require
                // its direct address to occur in the current peer map too.
                let snapshot = self
                    .provider
                    .status_for_authorization()
                    .await
                    .map_err(|e| e.to_string())?;
                let current = snapshot.backend.is_running()
                    && !info.stable_id.is_empty()
                    && snapshot.peers.iter().any(|peer| {
                        peer.stable_id == info.stable_id
                            && peer.addresses.contains(&addr)
                            && !peer.key_expired
                    });
                Ok(current.then_some(NodeInfo {
                    stable_id: info.stable_id,
                    name: info.name,
                }))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Performs no verification. Only for loopback development setups, where
/// connections do not travel through Tailscale at all.
pub struct NoNodeVerification;

#[async_trait]
impl NodeVerifier for NoNodeVerification {
    async fn verify(&self, _addr: IpAddr) -> Result<Option<NodeInfo>, String> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use tsremote_tailscale::TailscaleError;
    use tsremote_tailscale::testing::{StaticProvider, device};

    use super::*;

    #[tokio::test]
    async fn tailscale_verifier_maps_addresses_to_nodes() {
        let provider = Arc::new(StaticProvider::running("desk", "100.64.0.1"));
        provider.update(|s| s.peers.push(device("laptop", "nLAP", "100.64.0.2")));
        let verifier = TailscaleNodeVerifier::new(provider.clone());

        let node = verifier
            .verify("100.64.0.2".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            node,
            NodeInfo {
                stable_id: "nLAP".into(),
                name: "laptop".into()
            }
        );
        assert!(
            verifier
                .verify("192.0.2.1".parse().unwrap())
                .await
                .unwrap()
                .is_none()
        );
        provider.update(|snapshot| snapshot.peers[0].key_expired = true);
        assert!(
            verifier
                .verify("100.64.0.2".parse().unwrap())
                .await
                .unwrap()
                .is_none()
        );
        provider.update(|snapshot| snapshot.peers[0].key_expired = false);
        assert!(
            verifier
                .verify("100.64.0.1".parse().unwrap())
                .await
                .unwrap()
                .is_none(),
            "the local node is not a remote tailnet peer"
        );

        provider.set(Err(TailscaleError::ServiceNotRunning("stopped".into())));
        assert!(
            verifier
                .verify("100.64.0.2".parse().unwrap())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn no_verification_knows_nobody() {
        assert!(
            NoNodeVerification
                .verify("127.0.0.1".parse().unwrap())
                .await
                .unwrap()
                .is_none()
        );
    }
}
