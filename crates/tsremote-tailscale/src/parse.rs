//! Interpretation of Tailscale CLI output.
//!
//! The status JSON "has changed between releases and might change more"
//! (Tailscale's own warning), so parsing is deliberately tolerant:
//!
//! * unknown fields are ignored and missing fields fall back to defaults;
//! * every peer is parsed on its own, so one unexpected entry produces a
//!   warning instead of hiding the whole tailnet;
//! * values are never guessed - a field that cannot be interpreted becomes
//!   "unknown".
//!
//! Field meanings follow `ipn/ipnstate/ipnstate.go` of Tailscale 1.104.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::error::TailscaleError;
use crate::model::{
    BackendState, ConnectionPath, Device, PingReply, PingReport, TailnetSnapshot, WhoisInfo,
};

/// Fields of `ipnstate.PeerStatus` that TS Remote uses.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawPeer {
    #[serde(rename = "ID")]
    id: String,
    public_key: String,
    host_name: String,
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "OS")]
    os: String,
    #[serde(rename = "UserID")]
    user_id: Option<i64>,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<String>>,
    tags: Option<Vec<String>>,
    cur_addr: String,
    relay: String,
    peer_relay: String,
    rx_bytes: i64,
    tx_bytes: i64,
    last_seen: Option<String>,
    online: bool,
    active: bool,
    sharee_node: bool,
    expired: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawTailnet {
    name: String,
    #[serde(rename = "MagicDNSSuffix")]
    magic_dns_suffix: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawUser {
    login_name: String,
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Removes characters that must not reach a terminal or a log line.
fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn string_field(root: &Value, key: &str) -> String {
    root.get(key)
        .and_then(Value::as_str)
        .map(clean)
        .unwrap_or_default()
}

/// Parses a Go `time.Time` in RFC 3339 form. The zero time means "never".
fn parse_time(value: Option<&str>) -> Option<u64> {
    let text = value?.trim();
    let parsed = OffsetDateTime::parse(text, &Rfc3339).ok()?;
    let secs = parsed.unix_timestamp();
    // Go's zero time is year 1; anything before 1970 is treated as "never".
    (secs > 0).then_some(secs as u64)
}

/// Parses addresses, skipping entries that are not IP addresses. An optional
/// prefix length (`100.64.0.1/32`) is ignored. IPv4 addresses are listed first.
fn parse_addresses(raw: &[String]) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = raw
        .iter()
        .filter_map(|text| text.split('/').next())
        .filter_map(|text| text.trim().parse::<IpAddr>().ok())
        .collect();
    out.sort_by_key(|a| !a.is_ipv4());
    out.dedup();
    out
}

/// Derives the path from the peer status exactly like `tailscale status`
/// does (`cmd/tailscale/cli/status.go`): a path is only reported for an
/// *active* peer; `Relay` alone means DERP, `CurAddr` means direct and
/// `PeerRelay` means a peer relay.
pub fn path_from_status(
    active: bool,
    cur_addr: &str,
    relay: &str,
    peer_relay: &str,
) -> ConnectionPath {
    if !active {
        return ConnectionPath::Unknown;
    }
    if !relay.is_empty() && cur_addr.is_empty() && peer_relay.is_empty() {
        ConnectionPath::Derp {
            region: clean(relay),
        }
    } else if !cur_addr.is_empty() {
        ConnectionPath::Direct {
            endpoint: clean(cur_addr),
        }
    } else if !peer_relay.is_empty() {
        ConnectionPath::PeerRelay {
            endpoint: clean(peer_relay),
        }
    } else {
        ConnectionPath::Unknown
    }
}

/// Display name: the first MagicDNS label, or the host name when the node
/// has no DNS name.
fn display_name(dns_name: &str, host_name: &str) -> String {
    let label = dns_name.split('.').next().unwrap_or_default();
    if label.is_empty() {
        host_name.to_owned()
    } else {
        label.to_owned()
    }
}

fn device_from_raw(raw: RawPeer, users: Option<&Value>, is_self: bool) -> Device {
    let dns_name = clean(raw.dns_name.trim_end_matches('.'));
    let host_name = clean(&raw.host_name);
    let user_login = raw
        .user_id
        .and_then(|id| users?.get(id.to_string()))
        .and_then(|user| RawUser::deserialize(user).ok())
        .and_then(|user| non_empty(&clean(&user.login_name)));
    Device {
        stable_id: clean(&raw.id),
        node_key: clean(&raw.public_key),
        name: display_name(&dns_name, &host_name),
        host_name,
        dns_name,
        os: clean(&raw.os),
        addresses: parse_addresses(&raw.tailscale_ips.unwrap_or_default()),
        online: raw.online,
        active: raw.active,
        path: if is_self {
            ConnectionPath::Unknown
        } else {
            path_from_status(raw.active, &raw.cur_addr, &raw.relay, &raw.peer_relay)
        },
        home_derp: clean(&raw.relay),
        last_seen_unix: parse_time(raw.last_seen.as_deref()),
        key_expired: raw.expired,
        user_login,
        tags: raw
            .tags
            .unwrap_or_default()
            .iter()
            .map(|t| clean(t))
            .collect(),
        is_self,
        rx_bytes: raw.rx_bytes.max(0) as u64,
        tx_bytes: raw.tx_bytes.max(0) as u64,
    }
}

/// Parses the output of `tailscale status --json`.
pub fn parse_status(
    json: &str,
    fetched_at_unix_ms: u64,
) -> Result<TailnetSnapshot, TailscaleError> {
    let root: Value = serde_json::from_str(json)
        .map_err(|e| TailscaleError::Parse(format!("status is not valid JSON: {e}")))?;
    if !root.is_object() {
        return Err(TailscaleError::Parse(
            "status is not a JSON object".to_owned(),
        ));
    }
    let Some(backend_raw) = root.get("BackendState").and_then(Value::as_str) else {
        return Err(TailscaleError::Parse(
            "status has no BackendState field; this Tailscale version is not supported".to_owned(),
        ));
    };

    let mut warnings = Vec::new();
    let users = root.get("User");

    let self_device = match root.get("Self") {
        Some(value) if value.is_object() => match RawPeer::deserialize(value) {
            Ok(raw) => {
                let device = device_from_raw(raw, users, true);
                // Before login Tailscale reports an empty placeholder.
                (!device.stable_id.is_empty() || !device.addresses.is_empty()).then_some(device)
            }
            Err(e) => {
                warnings.push(format!("could not interpret the Self entry: {e}"));
                None
            }
        },
        _ => None,
    };

    let mut peers = Vec::new();
    match root.get("Peer") {
        Some(Value::Object(map)) => {
            for (key, value) in map {
                match RawPeer::deserialize(value) {
                    Ok(raw) if raw.sharee_node => {}
                    Ok(raw) => peers.push(device_from_raw(raw, users, false)),
                    Err(e) => {
                        let short: String = key.chars().take(16).collect();
                        warnings.push(format!("skipped peer {short}...: {e}"));
                    }
                }
            }
        }
        Some(Value::Null) | None => {}
        Some(_) => warnings.push("the Peer field has an unexpected type".to_owned()),
    }
    peers.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.stable_id.cmp(&b.stable_id))
    });

    let tailnet = root
        .get("CurrentTailnet")
        .and_then(|v| RawTailnet::deserialize(v).ok());
    let magic_dns_suffix = tailnet
        .as_ref()
        .and_then(|t| non_empty(&clean(&t.magic_dns_suffix)))
        .or_else(|| non_empty(&string_field(&root, "MagicDNSSuffix")));

    let health = match root.get("Health") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(clean)
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    };

    Ok(TailnetSnapshot {
        backend: BackendState::from_tailscale(backend_raw),
        version: string_field(&root, "Version"),
        tailnet_name: tailnet.as_ref().and_then(|t| non_empty(&clean(&t.name))),
        magic_dns_suffix,
        self_device,
        peers,
        health,
        auth_url: non_empty(&string_field(&root, "AuthURL")),
        warnings,
        fetched_at_unix_ms,
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawWhoisNode {
    #[serde(rename = "StableID")]
    stable_id: String,
    key: String,
    name: String,
    computed_name: String,
    addresses: Option<Vec<String>>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawWhois {
    node: Option<RawWhoisNode>,
    user_profile: Option<RawUser>,
}

/// Parses the output of `tailscale whois --json <address>`.
pub fn parse_whois(json: &str) -> Result<WhoisInfo, TailscaleError> {
    let raw: RawWhois = serde_json::from_str(json)
        .map_err(|e| TailscaleError::Parse(format!("whois is not valid JSON: {e}")))?;
    let node = raw
        .node
        .ok_or_else(|| TailscaleError::Parse("whois has no Node field".to_owned()))?;
    let stable_id = clean(&node.stable_id);
    if stable_id.is_empty() {
        return Err(TailscaleError::Parse(
            "whois reports no StableID for the node".to_owned(),
        ));
    }
    let dns_name = clean(node.name.trim_end_matches('.'));
    let computed = clean(&node.computed_name);
    Ok(WhoisInfo {
        stable_id,
        node_key: clean(&node.key),
        name: if computed.is_empty() {
            display_name(&dns_name, "")
        } else {
            computed
        },
        dns_name,
        addresses: parse_addresses(&node.addresses.unwrap_or_default()),
        user_login: raw
            .user_profile
            .and_then(|u| non_empty(&clean(&u.login_name))),
        tags: node
            .tags
            .unwrap_or_default()
            .iter()
            .map(|t| clean(t))
            .collect(),
    })
}

/// Parses a Go duration such as `12ms`, `1.5s`, `1m2s` or `0s`.
pub fn parse_go_duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut total_nanos = 0f64;
    let mut rest = text;
    let mut parts = 0;
    while !rest.is_empty() {
        let number_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if number_len == 0 {
            return None;
        }
        let number: f64 = rest[..number_len].parse().ok()?;
        rest = &rest[number_len..];
        // Longest unit names first so that "ms" is not read as "m".
        let (unit_nanos, unit_len) = if rest.starts_with("ns") {
            (1.0, 2)
        } else if rest.starts_with("us") {
            (1e3, 2)
        } else if rest.starts_with("µs") || rest.starts_with("μs") {
            (1e3, "µs".len())
        } else if rest.starts_with("ms") {
            (1e6, 2)
        } else if rest.starts_with('s') {
            (1e9, 1)
        } else if rest.starts_with('m') {
            (60e9, 1)
        } else if rest.starts_with('h') {
            (3600e9, 1)
        } else {
            return None;
        };
        total_nanos += number * unit_nanos;
        rest = &rest[unit_len..];
        parts += 1;
        if parts > 8 {
            return None;
        }
    }
    (total_nanos.is_finite() && (0.0..1e18).contains(&total_nanos))
        .then(|| Duration::from_nanos(total_nanos as u64))
}

/// Interprets the `via ...` part of a pong line. The forms come from
/// `cmd/tailscale/cli/ping.go`: `DERP(<region>)`, `peer-relay(<endpoint>)`,
/// or a direct `<ip>:<port>` endpoint. Anything else (for example the
/// protocol name printed for TSMP pings) carries no path information.
fn parse_via(via: &str) -> ConnectionPath {
    let via = via.trim();
    if let Some(region) = via.strip_prefix("DERP(").and_then(|r| r.strip_suffix(')')) {
        return ConnectionPath::Derp {
            region: clean(region),
        };
    }
    if let Some(endpoint) = via
        .strip_prefix("peer-relay(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return ConnectionPath::PeerRelay {
            endpoint: clean(endpoint),
        };
    }
    if via.parse::<SocketAddr>().is_ok() {
        return ConnectionPath::Direct {
            endpoint: via.to_owned(),
        };
    }
    ConnectionPath::Unknown
}

/// Parses one `pong from <name> (<ip>) via <path> in <duration>` line.
fn parse_pong(line: &str) -> Option<PingReply> {
    let rest = line.strip_prefix("pong from ")?;
    let via_at = rest.rfind(" via ")?;
    let in_at = rest.rfind(" in ")?;
    if in_at <= via_at {
        return None;
    }
    let via = &rest[via_at + " via ".len()..in_at];
    let latency = parse_go_duration(&rest[in_at + " in ".len()..])?;
    Some(PingReply {
        path: parse_via(via),
        latency_micros: latency.as_micros() as u64,
    })
}

/// Parses the text printed by `tailscale ping`.
///
/// `stdout` and `stderr` are both inspected because Tailscale prints answers
/// to stdout and the final error to stderr.
pub fn parse_ping(stdout: &str, stderr: &str) -> PingReport {
    let mut report = PingReport::default();
    for line in stdout.lines().chain(stderr.lines()) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(reply) = parse_pong(line) {
            report.replies.push(reply);
        } else if line.starts_with("ping ") && line.ends_with("timed out") {
            report.timeouts += 1;
        } else if line.ends_with("is local Tailscale IP") {
            report.is_local = true;
        } else if line != "no reply" && line != "direct connection not established" {
            // Everything else is a reason given by Tailscale ("no matching
            // peer", "peer's node key has expired", ...).
            report.error.get_or_insert_with(|| clean(line));
        }
    }
    report
}

/// Whether CLI error text means that the local Tailscale service cannot be
/// reached. The phrases are those of `cmd/tailscale/cli/diag.go`.
pub fn is_service_unreachable(stderr: &str) -> bool {
    stderr
        .to_ascii_lowercase()
        .contains("failed to connect to local tailscale")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A status document with the structure produced by Tailscale 1.104.
    /// All names, keys and addresses are made up (documentation ranges).
    const STATUS: &str = r#"{
      "Version": "1.104.7-tabc-gdef",
      "TUN": true,
      "BackendState": "Running",
      "HaveNodeKey": true,
      "AuthURL": "",
      "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"],
      "Self": {
        "ID": "nSELF11CNTRL", "PublicKey": "nodekey:aa", "HostName": "DESK", "DNSName": "desk.example.ts.net.",
        "OS": "windows", "UserID": 42, "TailscaleIPs": ["fd7a:115c:a1e0::1", "100.64.0.1"],
        "CurAddr": "", "Relay": "tok", "PeerRelay": "", "RxBytes": 0, "TxBytes": 0,
        "LastSeen": "0001-01-01T00:00:00Z", "Online": true, "Active": false,
        "CapMap": {"x": null}, "KeyExpiry": "2027-01-01T00:00:00Z"
      },
      "Health": [],
      "MagicDNSSuffix": "example.ts.net",
      "CurrentTailnet": {"Name": "user@example.com", "MagicDNSSuffix": "example.ts.net", "MagicDNSEnabled": true},
      "Peer": {
        "nodekey:01": {
          "ID": "nDIRECT1CNTRL", "PublicKey": "nodekey:01", "HostName": "Laptop", "DNSName": "laptop.example.ts.net.",
          "OS": "windows", "UserID": 42, "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"],
          "CurAddr": "192.0.2.10:41641", "Relay": "tok", "PeerRelay": "", "RxBytes": 10, "TxBytes": 20,
          "LastSeen": "0001-01-01T00:00:00Z", "Online": true, "Active": true
        },
        "nodekey:02": {
          "ID": "nDERP111CNTRL", "PublicKey": "nodekey:02", "HostName": "phone", "DNSName": "phone.example.ts.net.",
          "OS": "android", "UserID": 42, "TailscaleIPs": ["100.64.0.3"],
          "CurAddr": "", "Relay": "sfo", "PeerRelay": "", "Online": true, "Active": true
        },
        "nodekey:03": {
          "ID": "nRELAY11CNTRL", "PublicKey": "nodekey:03", "HostName": "nas", "DNSName": "nas.example.ts.net.",
          "OS": "linux", "UserID": 7, "TailscaleIPs": ["100.64.0.4"], "Tags": ["tag:server"],
          "CurAddr": "", "Relay": "sfo", "PeerRelay": "198.51.100.7:40000:vni:5", "Online": true, "Active": true
        },
        "nodekey:04": {
          "ID": "nIDLE111CNTRL", "PublicKey": "nodekey:04", "HostName": "idle", "DNSName": "idle.example.ts.net.",
          "OS": "windows", "UserID": 42, "TailscaleIPs": ["100.64.0.5"],
          "CurAddr": "", "Relay": "tok", "PeerRelay": "", "Online": true, "Active": false
        },
        "nodekey:05": {
          "ID": "nOFF1111CNTRL", "PublicKey": "nodekey:05", "HostName": "old", "DNSName": "old.example.ts.net.",
          "OS": "iOS", "UserID": 42, "TailscaleIPs": ["100.64.0.6"],
          "CurAddr": "", "Relay": "", "PeerRelay": "", "LastSeen": "2026-06-01T10:20:30.123456789+08:00",
          "Online": false, "Active": false, "Expired": true
        },
        "nodekey:06": {
          "ID": "nSHARE11CNTRL", "HostName": "shared", "DNSName": "shared.other.ts.net.",
          "TailscaleIPs": ["100.64.0.7"], "Online": true, "ShareeNode": true
        }
      },
      "User": {
        "42": {"ID": 42, "LoginName": "user@example.com", "DisplayName": "User"},
        "7": {"ID": 7, "LoginName": "tagged-devices", "DisplayName": "Tagged Devices"}
      },
      "ClientVersion": null,
      "SomeFutureField": {"anything": [1, 2, 3]}
    }"#;

    fn status() -> TailnetSnapshot {
        parse_status(STATUS, 1234).unwrap()
    }

    #[test]
    fn parses_top_level_fields() {
        let snapshot = status();
        assert_eq!(snapshot.backend, BackendState::Running);
        assert_eq!(snapshot.version, "1.104.7-tabc-gdef");
        assert_eq!(snapshot.tailnet_name.as_deref(), Some("user@example.com"));
        assert_eq!(snapshot.magic_dns_suffix.as_deref(), Some("example.ts.net"));
        assert_eq!(snapshot.auth_url, None);
        assert!(snapshot.health.is_empty());
        assert!(snapshot.warnings.is_empty(), "{:?}", snapshot.warnings);
        assert_eq!(snapshot.fetched_at_unix_ms, 1234);
    }

    #[test]
    fn parses_self() {
        let snapshot = status();
        let me = snapshot.self_device.as_ref().unwrap();
        assert!(me.is_self);
        assert_eq!(me.stable_id, "nSELF11CNTRL");
        assert_eq!(me.name, "desk");
        assert_eq!(me.dns_name, "desk.example.ts.net");
        assert_eq!(me.user_login.as_deref(), Some("user@example.com"));
        // IPv4 is listed first regardless of the order in the JSON.
        assert_eq!(me.addresses[0], "100.64.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(snapshot.self_ipv4(), Some("100.64.0.1".parse().unwrap()));
        assert_eq!(me.path, ConnectionPath::Unknown);
        assert_eq!(me.last_seen_unix, None);
    }

    #[test]
    fn parses_peers_and_hides_sharee_nodes() {
        let snapshot = status();
        let names: Vec<&str> = snapshot.peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["idle", "laptop", "nas", "old", "phone"]);
        assert!(snapshot.peer_by_stable_id("nSHARE11CNTRL").is_none());
        assert!(snapshot.peer_by_stable_id("").is_none());
    }

    #[test]
    fn connection_paths_follow_the_official_rules() {
        let snapshot = status();
        let path = |id: &str| snapshot.peer_by_stable_id(id).unwrap().path.clone();
        assert_eq!(
            path("nDIRECT1CNTRL"),
            ConnectionPath::Direct {
                endpoint: "192.0.2.10:41641".into()
            }
        );
        assert_eq!(
            path("nDERP111CNTRL"),
            ConnectionPath::Derp {
                region: "sfo".into()
            }
        );
        assert_eq!(
            path("nRELAY11CNTRL"),
            ConnectionPath::PeerRelay {
                endpoint: "198.51.100.7:40000:vni:5".into()
            }
        );
        // An idle peer has a home DERP region but no current path.
        assert_eq!(path("nIDLE111CNTRL"), ConnectionPath::Unknown);
        assert_eq!(
            snapshot
                .peer_by_stable_id("nIDLE111CNTRL")
                .unwrap()
                .home_derp,
            "tok"
        );
        assert_eq!(path("nOFF1111CNTRL"), ConnectionPath::Unknown);
    }

    #[test]
    fn path_rule_table() {
        use ConnectionPath::*;
        assert_eq!(path_from_status(false, "1.2.3.4:5", "tok", ""), Unknown);
        assert_eq!(path_from_status(true, "", "", ""), Unknown);
        assert_eq!(
            path_from_status(true, "", "tok", ""),
            Derp {
                region: "tok".into()
            }
        );
        assert_eq!(
            path_from_status(true, "1.2.3.4:5", "tok", ""),
            Direct {
                endpoint: "1.2.3.4:5".into()
            }
        );
        assert_eq!(
            path_from_status(true, "", "tok", "r:1:vni:2"),
            PeerRelay {
                endpoint: "r:1:vni:2".into()
            }
        );
        // A direct address wins over a peer relay, as in the official CLI.
        assert_eq!(
            path_from_status(true, "1.2.3.4:5", "", "r:1:vni:2"),
            Direct {
                endpoint: "1.2.3.4:5".into()
            }
        );
    }

    #[test]
    fn offline_peer_details() {
        let snapshot = status();
        let old = snapshot.peer_by_stable_id("nOFF1111CNTRL").unwrap();
        assert!(!old.online);
        assert!(old.key_expired);
        // 2026-06-01T10:20:30+08:00
        assert_eq!(old.last_seen_unix, Some(1_780_280_430));
        let nas = snapshot.peer_by_stable_id("nRELAY11CNTRL").unwrap();
        assert_eq!(nas.tags, ["tag:server"]);
        assert_eq!(nas.user_login.as_deref(), Some("tagged-devices"));
    }

    #[test]
    fn lookup_helpers() {
        let snapshot = status();
        assert_eq!(snapshot.find_peers("LAPTOP").len(), 1);
        assert_eq!(snapshot.find_peers("100.64.0.3")[0].name, "phone");
        assert!(snapshot.find_peers("desk").is_empty(), "self is not a peer");
        let owner = snapshot
            .device_by_address("100.64.0.1".parse().unwrap())
            .unwrap();
        assert!(owner.is_self);
        assert!(
            snapshot
                .device_by_address("192.0.2.1".parse().unwrap())
                .is_none()
        );
    }

    #[test]
    fn logged_out_status() {
        let json = r#"{"Version":"1.104.7","BackendState":"NeedsLogin","AuthURL":"https://login.tailscale.com/a/abc",
            "TailscaleIPs":null,"Self":{"ID":"","HostName":"DESK","TailscaleIPs":null,"Online":false},
            "Health":["not logged in"],"CurrentTailnet":null,"Peer":null,"User":null}"#;
        let snapshot = parse_status(json, 0).unwrap();
        assert_eq!(snapshot.backend, BackendState::NeedsLogin);
        assert!(snapshot.self_device.is_none());
        assert!(snapshot.peers.is_empty());
        assert_eq!(snapshot.health, ["not logged in"]);
        assert_eq!(
            snapshot.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/abc")
        );
        assert_eq!(snapshot.tailnet_name, None);
        assert!(snapshot.warnings.is_empty());
    }

    #[test]
    fn starting_status_with_placeholder_self() {
        let json = r#"{"BackendState":"NoState","Self":{"ID":"","NodeID":0,"TailscaleIPs":null},"Peer":{}}"#;
        let snapshot = parse_status(json, 0).unwrap();
        assert_eq!(snapshot.backend, BackendState::NoState);
        assert!(snapshot.self_device.is_none());
    }

    #[test]
    fn unknown_backend_state_is_preserved() {
        let snapshot = parse_status(r#"{"BackendState":"Hibernating"}"#, 0).unwrap();
        assert_eq!(
            snapshot.backend,
            BackendState::Unknown("Hibernating".into())
        );
    }

    #[test]
    fn a_broken_peer_does_not_hide_the_others() {
        let json = r#"{"BackendState":"Running","Peer":{
            "nodekey:bad1": {"ID": 12345},
            "nodekey:bad2": "not an object",
            "nodekey:good": {"ID":"nGOOD","HostName":"ok","TailscaleIPs":["100.64.0.9","garbage","100.64.0.9/32"]}
        }}"#;
        let snapshot = parse_status(json, 0).unwrap();
        assert_eq!(snapshot.peers.len(), 1);
        assert_eq!(snapshot.peers[0].name, "ok");
        assert_eq!(
            snapshot.peers[0].addresses,
            ["100.64.0.9".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(snapshot.warnings.len(), 2, "{:?}", snapshot.warnings);
    }

    #[test]
    fn rejects_output_that_is_not_a_status() {
        assert!(matches!(parse_status("", 0), Err(TailscaleError::Parse(_))));
        assert!(matches!(
            parse_status("Tailscale is stopped.", 0),
            Err(TailscaleError::Parse(_))
        ));
        assert!(matches!(
            parse_status("[1,2]", 0),
            Err(TailscaleError::Parse(_))
        ));
        assert!(matches!(
            parse_status(r#"{"Peer":{}}"#, 0),
            Err(TailscaleError::Parse(_))
        ));
    }

    #[test]
    fn control_characters_are_removed_from_names() {
        let json = r#"{"BackendState":"Running","Peer":{"k":{"ID":"n1","HostName":"evil\u001b[31m\nname","DNSName":""}}}"#;
        let snapshot = parse_status(json, 0).unwrap();
        assert_eq!(snapshot.peers[0].name, "evil[31mname");
    }

    #[test]
    fn whois_output() {
        let json = r#"{"Node":{"ID":123,"StableID":"nDIRECT1CNTRL","Name":"laptop.example.ts.net.",
            "User":42,"Key":"nodekey:01","Addresses":["100.64.0.2/32","fd7a:115c:a1e0::2/128"],
            "ComputedName":"laptop","Hostinfo":{"Hostname":"Laptop"}},
            "UserProfile":{"ID":42,"LoginName":"user@example.com","DisplayName":"User"},"CapMap":null}"#;
        let info = parse_whois(json).unwrap();
        assert_eq!(info.stable_id, "nDIRECT1CNTRL");
        assert_eq!(info.name, "laptop");
        assert_eq!(info.dns_name, "laptop.example.ts.net");
        assert_eq!(info.addresses.len(), 2);
        assert_eq!(info.addresses[0], "100.64.0.2".parse::<IpAddr>().unwrap());
        assert_eq!(info.user_login.as_deref(), Some("user@example.com"));

        assert!(parse_whois("peer not found").is_err());
        assert!(parse_whois(r#"{"UserProfile":{}}"#).is_err());
        assert!(parse_whois(r#"{"Node":{"StableID":""}}"#).is_err());
    }

    #[test]
    fn go_durations() {
        let ms = Duration::from_millis;
        assert_eq!(parse_go_duration("12ms"), Some(ms(12)));
        assert_eq!(parse_go_duration("0s"), Some(Duration::ZERO));
        assert_eq!(parse_go_duration("1.5s"), Some(ms(1500)));
        assert_eq!(parse_go_duration("1m2s"), Some(ms(62_000)));
        assert_eq!(parse_go_duration("1h0m0.5s"), Some(ms(3_600_500)));
        assert_eq!(parse_go_duration("250µs"), Some(Duration::from_micros(250)));
        assert_eq!(parse_go_duration("250us"), Some(Duration::from_micros(250)));
        assert_eq!(parse_go_duration("80ns"), Some(Duration::from_nanos(80)));
        for bad in ["", "ms", "12", "12 ms", "abc", "1x", "-5ms", "1e9s"] {
            assert_eq!(parse_go_duration(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn ping_output_with_path_upgrade() {
        let stdout = "pong from laptop (100.64.0.2) via DERP(tok) in 87ms\n\
                      pong from laptop (100.64.0.2) via DERP(tok) in 85ms\n\
                      pong from laptop (100.64.0.2) via 192.0.2.10:41641 in 4ms\n";
        let report = parse_ping(stdout, "");
        assert_eq!(report.replies.len(), 3);
        assert_eq!(
            report.replies[0].path,
            ConnectionPath::Derp {
                region: "tok".into()
            }
        );
        assert_eq!(report.replies[0].latency_micros, 87_000);
        assert_eq!(
            report.final_path(),
            ConnectionPath::Direct {
                endpoint: "192.0.2.10:41641".into()
            }
        );
        assert_eq!(report.timeouts, 0);
        assert!(report.error.is_none());
    }

    #[test]
    fn ping_output_variants() {
        let relay = parse_ping(
            "pong from nas (100.64.0.4) via peer-relay(198.51.100.7:40000:vni:5) in 31ms",
            "",
        );
        assert_eq!(
            relay.final_path(),
            ConnectionPath::PeerRelay {
                endpoint: "198.51.100.7:40000:vni:5".into()
            }
        );

        let v6 = parse_ping(
            "pong from nas (fd7a:115c:a1e0::4) via [2001:db8::1]:41641 in 9ms",
            "",
        );
        assert_eq!(
            v6.final_path(),
            ConnectionPath::Direct {
                endpoint: "[2001:db8::1]:41641".into()
            }
        );

        // A PeerAPI port in the pong line does not disturb parsing.
        let extra = parse_ping(
            "pong from nas (100.64.0.4, 53211) via DERP(sfo) in 40ms",
            "",
        );
        assert_eq!(
            extra.final_path(),
            ConnectionPath::Derp {
                region: "sfo".into()
            }
        );

        // TSMP pings print the protocol name, which says nothing about the path.
        let tsmp = parse_ping("pong from nas (100.64.0.4) via TSMP in 12ms", "");
        assert_eq!(tsmp.replies.len(), 1);
        assert_eq!(tsmp.final_path(), ConnectionPath::Unknown);
    }

    #[test]
    fn ping_failures() {
        let timeouts = parse_ping(
            "ping \"100.64.0.5\" timed out\nping \"100.64.0.5\" timed out\n",
            "no reply\n",
        );
        assert_eq!(timeouts.timeouts, 2);
        assert!(timeouts.replies.is_empty());
        assert!(timeouts.error.is_none());

        let expired = parse_ping("", "peer's node key has expired\n");
        assert_eq!(
            expired.error.as_deref(),
            Some("peer's node key has expired")
        );

        let unknown = parse_ping("", "no matching peer\n");
        assert_eq!(unknown.error.as_deref(), Some("no matching peer"));

        let local = parse_ping("100.64.0.1 is local Tailscale IP\n", "");
        assert!(local.is_local);
        assert!(local.error.is_none());

        let mixed = parse_ping(
            "pong from laptop (100.64.0.2) via DERP(tok) in 87ms\n",
            "direct connection not established\n",
        );
        assert_eq!(mixed.replies.len(), 1);
        assert!(mixed.error.is_none());
    }

    #[test]
    fn service_unreachable_detection() {
        for text in [
            "failed to connect to local tailscaled process; is the Tailscale service running?",
            "failed to connect to local Tailscale service; is Tailscale running?",
            "Failed to connect to local Tailscaled process and failed to enumerate processes",
        ] {
            assert!(is_service_unreachable(text), "{text}");
        }
        assert!(!is_service_unreachable("no matching peer"));
        assert!(!is_service_unreachable(""));
    }
}
