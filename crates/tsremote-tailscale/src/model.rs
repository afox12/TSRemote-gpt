//! Tailscale information as seen by TS Remote.
//!
//! These types are independent of the Tailscale JSON format; everything that
//! knows about that format lives in [`crate::parse`].

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// State of the local Tailscale back end (`ipn.State`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum BackendState {
    /// Connected to the tailnet.
    Running,
    /// Starting up or reconnecting.
    Starting,
    /// Tailscale is installed but switched off.
    Stopped,
    /// No user is logged in.
    NeedsLogin,
    /// The device waits for approval by a tailnet administrator.
    NeedsMachineAuth,
    /// Tailscale is in use by a different Windows user.
    InUseOtherUser,
    /// The back end has not reported a state yet.
    NoState,
    /// A state this build does not know.
    Unknown(String),
}

impl BackendState {
    /// Interprets the `BackendState` string of the Tailscale status.
    pub fn from_tailscale(value: &str) -> Self {
        match value {
            "Running" => BackendState::Running,
            "Starting" => BackendState::Starting,
            "Stopped" => BackendState::Stopped,
            "NeedsLogin" => BackendState::NeedsLogin,
            "NeedsMachineAuth" => BackendState::NeedsMachineAuth,
            "InUseOtherUser" => BackendState::InUseOtherUser,
            "NoState" | "" => BackendState::NoState,
            other => BackendState::Unknown(other.to_owned()),
        }
    }

    /// `true` only when the tailnet is usable.
    pub fn is_running(&self) -> bool {
        matches!(self, BackendState::Running)
    }

    /// Stable lower-case name.
    pub fn name(&self) -> &str {
        match self {
            BackendState::Running => "running",
            BackendState::Starting => "starting",
            BackendState::Stopped => "stopped",
            BackendState::NeedsLogin => "needs-login",
            BackendState::NeedsMachineAuth => "needs-machine-auth",
            BackendState::InUseOtherUser => "in-use-by-other-user",
            BackendState::NoState => "no-state",
            BackendState::Unknown(_) => "unknown",
        }
    }

    /// What the user should do about a state that is not `Running`.
    pub fn hint(&self) -> &'static str {
        match self {
            BackendState::Running => "",
            BackendState::Starting | BackendState::NoState => {
                "Tailscale is still starting; wait a moment and try again."
            }
            BackendState::Stopped => "Tailscale is switched off; turn it on from its tray icon.",
            BackendState::NeedsLogin => "Log in to Tailscale (`tailscale login`).",
            BackendState::NeedsMachineAuth => "A tailnet administrator has to approve this device.",
            BackendState::InUseOtherUser => {
                "Tailscale is being used by another Windows user on this machine."
            }
            BackendState::Unknown(_) => "Check `tailscale status`.",
        }
    }
}

impl fmt::Display for BackendState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendState::Unknown(raw) => write!(f, "unknown ({raw})"),
            other => f.write_str(other.name()),
        }
    }
}

/// How packets currently travel between this machine and a peer.
///
/// The value always comes from fields Tailscale reports for that purpose; it
/// is never inferred from address types or from the fact that a connection
/// works.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ConnectionPath {
    /// Direct UDP path between the two machines.
    Direct { endpoint: String },
    /// Relayed through a Tailscale DERP server of the given region.
    Derp { region: String },
    /// Relayed through another node of the tailnet acting as a peer relay.
    PeerRelay { endpoint: String },
    /// Tailscale reports no current path (for example: no recent traffic).
    #[default]
    Unknown,
}

impl ConnectionPath {
    /// `direct`, `derp`, `peer-relay` or `unknown`.
    pub fn kind(&self) -> &'static str {
        match self {
            ConnectionPath::Direct { .. } => "direct",
            ConnectionPath::Derp { .. } => "derp",
            ConnectionPath::PeerRelay { .. } => "peer-relay",
            ConnectionPath::Unknown => "unknown",
        }
    }

    pub fn is_direct(&self) -> bool {
        matches!(self, ConnectionPath::Direct { .. })
    }

    pub fn is_relayed(&self) -> bool {
        matches!(
            self,
            ConnectionPath::Derp { .. } | ConnectionPath::PeerRelay { .. }
        )
    }
}

impl fmt::Display for ConnectionPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectionPath::Direct { endpoint } => write!(f, "direct ({endpoint})"),
            ConnectionPath::Derp { region } => write!(f, "DERP ({region})"),
            ConnectionPath::PeerRelay { endpoint } => write!(f, "peer relay ({endpoint})"),
            ConnectionPath::Unknown => f.write_str("unknown"),
        }
    }
}

/// One node of the tailnet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Device {
    /// Tailscale's stable node id. Survives key rotation and renames; this is
    /// the unique identifier TS Remote binds a pairing to.
    pub stable_id: String,
    /// Current WireGuard public key (`nodekey:...`).
    pub node_key: String,
    /// Display name: the MagicDNS label, or the host name if there is none.
    pub name: String,
    /// Host name reported by the device (not necessarily unique).
    pub host_name: String,
    /// Fully qualified MagicDNS name without the trailing dot.
    pub dns_name: String,
    pub os: String,
    /// Tailscale addresses of the node (IPv4 first when available).
    pub addresses: Vec<IpAddr>,
    /// Connected to the Tailscale control plane.
    pub online: bool,
    /// Traffic was exchanged with this node recently.
    pub active: bool,
    /// Current path to the node. `Unknown` while there is no traffic.
    pub path: ConnectionPath,
    /// DERP region the node is homed to (not necessarily the path in use).
    pub home_derp: String,
    /// Last time the node was seen by the control plane (offline nodes only).
    pub last_seen_unix: Option<u64>,
    /// The node's key has expired; it cannot be reached until it logs in again.
    pub key_expired: bool,
    /// Login name of the owning user, when known.
    pub user_login: Option<String>,
    /// ACL tags of the node.
    pub tags: Vec<String>,
    /// This entry describes the local machine.
    pub is_self: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

impl Device {
    /// First IPv4 Tailscale address.
    pub fn ipv4(&self) -> Option<Ipv4Addr> {
        self.addresses.iter().find_map(|a| match a {
            IpAddr::V4(v4) => Some(*v4),
            IpAddr::V6(_) => None,
        })
    }

    /// Address used to reach the device: IPv4 if it has one, else IPv6.
    pub fn preferred_address(&self) -> Option<IpAddr> {
        self.ipv4()
            .map(IpAddr::V4)
            .or_else(|| self.addresses.first().copied())
    }

    /// Whether `query` designates this device: display name, host name, DNS
    /// name (case-insensitive), a Tailscale address or the stable node id.
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().trim_end_matches('.');
        if query.is_empty() {
            return false;
        }
        if let Ok(ip) = query.parse::<IpAddr>() {
            return self.addresses.contains(&ip);
        }
        self.name.eq_ignore_ascii_case(query)
            || self.host_name.eq_ignore_ascii_case(query)
            || self.dns_name.eq_ignore_ascii_case(query)
            || (!self.stable_id.is_empty() && self.stable_id == query)
    }
}

/// A point-in-time view of the tailnet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailnetSnapshot {
    pub backend: BackendState,
    /// Version of the Tailscale daemon.
    pub version: String,
    pub tailnet_name: Option<String>,
    pub magic_dns_suffix: Option<String>,
    /// The local machine. `None` while Tailscale has no identity yet.
    pub self_device: Option<Device>,
    /// Other nodes, sorted by name.
    pub peers: Vec<Device>,
    /// Problems reported by Tailscale's own health check.
    pub health: Vec<String>,
    /// Login URL offered by Tailscale while it needs a login.
    pub auth_url: Option<String>,
    /// Entries of the status that could not be interpreted.
    pub warnings: Vec<String>,
    pub fetched_at_unix_ms: u64,
}

impl TailnetSnapshot {
    /// First IPv4 Tailscale address of the local machine.
    pub fn self_ipv4(&self) -> Option<Ipv4Addr> {
        self.self_device.as_ref().and_then(Device::ipv4)
    }

    /// Peers designated by `query` (see [`Device::matches`]).
    pub fn find_peers(&self, query: &str) -> Vec<&Device> {
        self.peers.iter().filter(|d| d.matches(query)).collect()
    }

    /// The peer with the given stable node id.
    pub fn peer_by_stable_id(&self, stable_id: &str) -> Option<&Device> {
        if stable_id.is_empty() {
            return None;
        }
        self.peers.iter().find(|d| d.stable_id == stable_id)
    }

    /// The node (peer or self) owning `addr`.
    pub fn device_by_address(&self, addr: IpAddr) -> Option<&Device> {
        self.self_device
            .iter()
            .chain(self.peers.iter())
            .find(|d| d.addresses.contains(&addr))
    }
}

/// Result of asking Tailscale who owns an address.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WhoisInfo {
    pub stable_id: String,
    pub node_key: String,
    /// Display name of the node.
    pub name: String,
    /// Fully qualified MagicDNS name without the trailing dot.
    pub dns_name: String,
    pub addresses: Vec<IpAddr>,
    pub user_login: Option<String>,
    pub tags: Vec<String>,
}

/// Parameters of a Tailscale-level ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingOptions {
    /// Number of pings to send (1..=20).
    pub count: u32,
    /// Time to wait for each answer.
    pub timeout: Duration,
}

impl Default for PingOptions {
    fn default() -> Self {
        Self {
            count: 3,
            timeout: Duration::from_secs(3),
        }
    }
}

/// One answer to a Tailscale-level ping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingReply {
    /// Path the answer took, as reported by Tailscale.
    pub path: ConnectionPath,
    pub latency_micros: u64,
}

/// Outcome of a Tailscale-level ping.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PingReport {
    pub replies: Vec<PingReply>,
    /// Pings that received no answer in time.
    pub timeouts: u32,
    /// The target is the local machine.
    pub is_local: bool,
    /// Reason given by Tailscale when the ping could not be performed.
    pub error: Option<String>,
}

impl PingReport {
    /// Path of the most recent answer. Tailscale usually starts on DERP and
    /// upgrades to a direct path, so the last answer is the most meaningful.
    pub fn final_path(&self) -> ConnectionPath {
        self.replies
            .last()
            .map(|r| r.path.clone())
            .unwrap_or_default()
    }

    /// Lowest latency among the answers.
    pub fn best_latency(&self) -> Option<Duration> {
        self.replies
            .iter()
            .map(|r| r.latency_micros)
            .min()
            .map(Duration::from_micros)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Device {
        Device {
            stable_id: "nAbc123CNTRL".into(),
            name: "office-pc".into(),
            host_name: "OFFICE-PC".into(),
            dns_name: "office-pc.example.ts.net".into(),
            addresses: vec![
                "fd7a:115c:a1e0::1".parse().unwrap(),
                "100.64.0.5".parse().unwrap(),
            ],
            ..Device::default()
        }
    }

    #[test]
    fn backend_state_mapping() {
        assert_eq!(
            BackendState::from_tailscale("Running"),
            BackendState::Running
        );
        assert_eq!(BackendState::from_tailscale(""), BackendState::NoState);
        assert_eq!(
            BackendState::from_tailscale("NeedsLogin").name(),
            "needs-login"
        );
        let unknown = BackendState::from_tailscale("Hibernating");
        assert_eq!(unknown, BackendState::Unknown("Hibernating".into()));
        assert_eq!(unknown.to_string(), "unknown (Hibernating)");
        assert!(!unknown.is_running());
        assert!(BackendState::Running.hint().is_empty());
        assert!(!BackendState::Stopped.hint().is_empty());
    }

    #[test]
    fn preferred_address_is_ipv4() {
        let d = device();
        assert_eq!(d.ipv4(), Some("100.64.0.5".parse().unwrap()));
        assert_eq!(d.preferred_address(), Some("100.64.0.5".parse().unwrap()));
        let v6_only = Device {
            addresses: vec!["fd7a:115c:a1e0::1".parse().unwrap()],
            ..device()
        };
        assert_eq!(
            v6_only.preferred_address(),
            Some("fd7a:115c:a1e0::1".parse().unwrap())
        );
        assert_eq!(Device::default().preferred_address(), None);
    }

    #[test]
    fn device_matching() {
        let d = device();
        for query in [
            "office-pc",
            "OFFICE-PC",
            "office-pc.example.ts.net",
            "office-pc.example.ts.net.",
            "100.64.0.5",
            "fd7a:115c:a1e0::1",
            "nAbc123CNTRL",
            "  office-pc ",
        ] {
            assert!(d.matches(query), "{query:?} should match");
        }
        for query in ["", "office", "100.64.0.6", "nabc123cntrl", "other"] {
            assert!(!d.matches(query), "{query:?} should not match");
        }
    }

    #[test]
    fn path_labels() {
        assert_eq!(ConnectionPath::default(), ConnectionPath::Unknown);
        let direct = ConnectionPath::Direct {
            endpoint: "192.0.2.1:41641".into(),
        };
        assert!(direct.is_direct() && !direct.is_relayed());
        assert_eq!(direct.kind(), "direct");
        let derp = ConnectionPath::Derp {
            region: "tok".into(),
        };
        assert!(derp.is_relayed());
        assert_eq!(derp.to_string(), "DERP (tok)");
        assert_eq!(
            ConnectionPath::PeerRelay {
                endpoint: "x".into()
            }
            .kind(),
            "peer-relay"
        );
    }

    #[test]
    fn path_serialises_with_a_kind_tag() {
        let json = serde_json::to_string(&ConnectionPath::Derp {
            region: "tok".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"kind":"derp","region":"tok"}"#);
        assert_eq!(
            serde_json::to_string(&ConnectionPath::Unknown).unwrap(),
            r#"{"kind":"unknown"}"#
        );
        let back: ConnectionPath = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back,
            ConnectionPath::Derp {
                region: "tok".into()
            }
        );
    }

    #[test]
    fn ping_report_summary() {
        let report = PingReport {
            replies: vec![
                PingReply {
                    path: ConnectionPath::Derp {
                        region: "tok".into(),
                    },
                    latency_micros: 90_000,
                },
                PingReply {
                    path: ConnectionPath::Direct {
                        endpoint: "192.0.2.1:1".into(),
                    },
                    latency_micros: 4_000,
                },
            ],
            ..PingReport::default()
        };
        assert!(report.final_path().is_direct());
        assert_eq!(report.best_latency(), Some(Duration::from_millis(4)));
        assert_eq!(PingReport::default().final_path(), ConnectionPath::Unknown);
        assert_eq!(PingReport::default().best_latency(), None);
    }
}
