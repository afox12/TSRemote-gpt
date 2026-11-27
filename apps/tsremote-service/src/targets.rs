//! Turning what the user typed into a connection target.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use async_trait::async_trait;
use tsremote_core::DeviceId;
use tsremote_core::timeutil::format_unix_local;
use tsremote_ipc::IpcError;
use tsremote_session::{NodeInfo, TargetResolver};
use tsremote_tailscale::{Device, TailnetSnapshot, TailscaleProvider};

use crate::state::{Shared, Tailscale};

/// Where to connect and whom to expect there.
pub(crate) struct ResolvedTarget {
    pub remote: SocketAddr,
    pub local_ip: IpAddr,
    /// Tailscale node the address belongs to (none in loopback mode).
    pub node: Option<NodeInfo>,
    /// The device paired on that node, when exactly one is.
    pub expected: Option<DeviceId>,
    /// Number of paired devices bound to the node.
    pub paired_on_node: usize,
    pub display: String,
    pub resolver: Option<Arc<dyn TargetResolver>>,
}

fn unavailable(message: impl Into<String>) -> IpcError {
    IpcError::new("tailscale_unavailable", message)
}

fn same_family(addresses: &[IpAddr], like: IpAddr) -> Option<IpAddr> {
    addresses
        .iter()
        .copied()
        .find(|a| a.is_ipv4() == like.is_ipv4())
}

/// Parses `ip:port`, `[v6]:port` or a bare address.
fn explicit_address(target: &str, default_port: u16) -> Option<SocketAddr> {
    target.parse::<SocketAddr>().ok().or_else(|| {
        target
            .parse::<IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, default_port))
    })
}

fn describe(device: &Device) -> String {
    match device.preferred_address() {
        Some(addr) => format!("{} ({addr})", device.name),
        None => device.name.clone(),
    }
}

fn find_device<'a>(
    shared: &Shared,
    snapshot: &'a TailnetSnapshot,
    target: &str,
    explicit: Option<SocketAddr>,
) -> Result<&'a Device, IpcError> {
    let is_self = |device: &Device| IpcError::invalid(format!("{} is this device", device.name));
    if let Some(addr) = explicit {
        if let Some(me) = snapshot
            .self_device
            .as_ref()
            .filter(|d| d.addresses.contains(&addr.ip()))
        {
            return Err(is_self(me));
        }
        return snapshot
            .peers
            .iter()
            .find(|d| d.addresses.contains(&addr.ip()))
            .ok_or_else(|| {
                IpcError::invalid(format!(
                    "{} is not the Tailscale address of a device in this tailnet",
                    addr.ip()
                ))
            });
    }
    let matches = snapshot.find_peers(target);
    match matches.as_slice() {
        [one] => return Ok(one),
        [] => {}
        many => {
            let list: Vec<String> = many.iter().map(|d| describe(d)).collect();
            return Err(IpcError::invalid(format!(
                "{target:?} matches several devices: {}. Use the Tailscale address instead.",
                list.join(", ")
            )));
        }
    }
    if let Some(me) = snapshot.self_device.as_ref().filter(|d| d.matches(target)) {
        return Err(is_self(me));
    }
    // Maybe the name (or fingerprint) of a paired TS Remote device was given.
    let trusted = shared.trust.find(target);
    if let [device] = trusted.as_slice() {
        if let Some(found) = device
            .tailscale_node_id
            .as_deref()
            .and_then(|id| snapshot.peer_by_stable_id(id))
        {
            return Ok(found);
        }
    }
    Err(IpcError::new(
        "device_not_found",
        format!("no device named {target:?} in this tailnet; see `tsremote devices`"),
    ))
}

pub(crate) async fn resolve(shared: &Shared, target: &str) -> Result<ResolvedTarget, IpcError> {
    let target = target.trim();
    if target.is_empty() {
        return Err(IpcError::invalid("no target device given"));
    }
    let port = shared.config.network.port;
    let explicit = explicit_address(target, port);

    if shared.loopback() {
        let addr = explicit.ok_or_else(|| {
            IpcError::invalid(
                "this instance runs in loopback (development) mode; the target must be an \
                 address such as 127.0.0.1:50001",
            )
        })?;
        if !addr.ip().is_loopback() {
            return Err(IpcError::invalid(
                "this instance runs in loopback (development) mode and only connects to \
                 loopback addresses",
            ));
        }
        let local_ip = if addr.is_ipv4() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        };
        return Ok(ResolvedTarget {
            remote: addr,
            local_ip,
            node: None,
            expected: None,
            paired_on_node: 0,
            display: addr.to_string(),
            resolver: None,
        });
    }

    let snapshot = shared
        .tailscale
        .status()
        .await
        .map_err(|e| unavailable(e.to_string()))?;
    if !snapshot.backend.is_running() {
        return Err(unavailable(format!(
            "Tailscale is {}. {}",
            snapshot.backend,
            snapshot.backend.hint()
        )));
    }
    let me = snapshot
        .self_device
        .as_ref()
        .ok_or_else(|| unavailable("Tailscale has not assigned an address to this device yet"))?;
    let device = find_device(shared, &snapshot, target, explicit)?;

    if device.key_expired {
        return Err(IpcError::new(
            "device_offline",
            format!(
                "{}'s Tailscale key has expired; log in to Tailscale on that device again",
                device.name
            ),
        ));
    }
    if !device.online {
        let seen = device
            .last_seen_unix
            .map(format_unix_local)
            .unwrap_or_else(|| "-".to_owned());
        return Err(IpcError::new(
            "device_offline",
            format!(
                "{} is offline according to Tailscale (last seen {seen})",
                device.name
            ),
        ));
    }
    let remote_ip = match explicit {
        Some(addr) => addr.ip(),
        None => device.preferred_address().ok_or_else(|| {
            unavailable(format!("Tailscale reports no address for {}", device.name))
        })?,
    };
    let local_ip = same_family(&me.addresses, remote_ip).ok_or_else(|| {
        unavailable("this device has no Tailscale address of the same family as the target")
    })?;

    let bound: Vec<DeviceId> = shared
        .trust
        .list()
        .into_iter()
        .filter(|d| d.tailscale_node_id.as_deref() == Some(device.stable_id.as_str()))
        .map(|d| d.device_id)
        .collect();
    let remote_port = explicit.map_or(port, |a| a.port());

    Ok(ResolvedTarget {
        remote: SocketAddr::new(remote_ip, remote_port),
        local_ip,
        node: Some(NodeInfo {
            stable_id: device.stable_id.clone(),
            name: device.name.clone(),
        }),
        expected: if bound.len() == 1 {
            Some(bound[0])
        } else {
            None
        },
        paired_on_node: bound.len(),
        display: device.name.clone(),
        resolver: Some(Arc::new(NodeResolver {
            tailscale: shared.tailscale.clone(),
            stable_id: device.stable_id.clone(),
            port: remote_port,
        })),
    })
}

/// Re-resolves the addresses of a Tailscale node before a reconnect.
struct NodeResolver {
    tailscale: Arc<Tailscale>,
    stable_id: String,
    port: u16,
}

#[async_trait]
impl TargetResolver for NodeResolver {
    async fn resolve(&self) -> Option<(SocketAddr, IpAddr)> {
        let snapshot = self.tailscale.status().await.ok()?;
        let remote = snapshot
            .peer_by_stable_id(&self.stable_id)?
            .preferred_address()?;
        let local = same_family(&snapshot.self_device.as_ref()?.addresses, remote)?;
        Some((SocketAddr::new(remote, self.port), local))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_addresses() {
        assert_eq!(
            explicit_address("100.64.0.2", 49321),
            Some("100.64.0.2:49321".parse().unwrap())
        );
        assert_eq!(
            explicit_address("100.64.0.2:5000", 49321),
            Some("100.64.0.2:5000".parse().unwrap())
        );
        assert_eq!(
            explicit_address("[fd7a:115c:a1e0::2]:5000", 49321),
            Some("[fd7a:115c:a1e0::2]:5000".parse().unwrap())
        );
        assert_eq!(
            explicit_address("fd7a:115c:a1e0::2", 1),
            Some("[fd7a:115c:a1e0::2]:1".parse().unwrap())
        );
        assert_eq!(explicit_address("laptop", 49321), None);
        assert_eq!(explicit_address("laptop:5000", 49321), None);
    }

    #[test]
    fn family_matching() {
        let addrs: Vec<IpAddr> = vec!["100.64.0.1".parse().unwrap(), "fd7a::1".parse().unwrap()];
        assert_eq!(
            same_family(&addrs, "100.64.0.9".parse().unwrap()),
            Some(addrs[0])
        );
        assert_eq!(
            same_family(&addrs, "fd7a::9".parse().unwrap()),
            Some(addrs[1])
        );
        assert_eq!(same_family(&addrs[..1], "fd7a::9".parse().unwrap()), None);
    }
}
