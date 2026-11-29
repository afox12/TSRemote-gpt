//! Plain-text rendering for the command line.

use std::time::Duration;

use tsremote_core::timeutil::{format_duration, format_unix_local};
use tsremote_ipc::control::{
    AgentView, DeviceView, ListenerView, PingResult, SessionView, StatusInfo, TrustedView,
};
use tsremote_session::{Direction, RttStats, SessionEvent, SessionState};

/// Formats microseconds as milliseconds with a sensible precision.
pub fn millis(micros: u64) -> String {
    let ms = micros as f64 / 1000.0;
    if ms < 10.0 {
        format!("{ms:.2} ms")
    } else {
        format!("{ms:.1} ms")
    }
}

pub fn opt_millis(micros: Option<u64>) -> String {
    micros.map(millis).unwrap_or_else(|| "-".to_owned())
}

/// Renders rows as a left-aligned table. Width is counted in characters.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            out.push_str(cell);
            if i + 1 < cells.len() {
                out.extend(std::iter::repeat_n(' ', widths[i] - cell.chars().count()));
            }
        }
        out.trim_end().to_owned()
    };
    let mut out = vec![line(headers.to_vec())];
    out.extend(
        rows.iter()
            .map(|row| line(row.iter().map(String::as_str).collect())),
    );
    out.join("\n")
}

fn listener_text(listener: &ListenerView) -> String {
    match listener {
        ListenerView::Starting => "starting".to_owned(),
        ListenerView::Listening { addr } => format!("listening on {addr} (QUIC/UDP)"),
        ListenerView::Waiting { reason } => format!("NOT listening - {reason}"),
    }
}

fn agent_text(agent: &AgentView) -> String {
    match agent {
        AgentView::Disabled => "disabled".to_owned(),
        AgentView::NoInteractiveSession => {
            "waiting - no user is logged on at the console".to_owned()
        }
        AgentView::Starting { windows_session } => {
            format!("starting in Windows session {windows_session}")
        }
        AgentView::Connected {
            windows_session,
            process_id,
            user,
            version,
            desktop,
            ..
        } => format!(
            "connected (pid {process_id}, Windows session {windows_session}, user {user}, v{version}); \
             desktop {}x{}, {} monitor(s){}",
            desktop.primary_width,
            desktop.primary_height,
            desktop.monitor_count,
            if desktop.remote_session {
                ", Remote Desktop session"
            } else {
                ""
            }
        ),
        AgentView::Failed { reason } => format!("FAILED - {reason}"),
    }
}

pub fn status(status: &StatusInfo) -> String {
    let ts = &status.tailscale;
    let mut out = Vec::new();
    let mut row = |label: &str, value: String| out.push(format!("{label:<17}{value}"));
    row(
        "TS Remote",
        format!(
            "{} ({} mode, pid {})",
            status.app_version, status.mode, status.process_id
        ),
    );
    if let Some(instance) = &status.instance {
        row("Instance", instance.clone());
    }
    row("Device name", status.device_name.clone());
    row("Device id", status.fingerprint.clone());
    row(
        "Uptime",
        format_duration(Duration::from_secs(status.uptime_secs)),
    );
    row("Data directory", status.data_dir.clone());
    row("Listener", listener_text(&status.listener));
    row(
        "Network policy",
        if status.bind == "loopback" {
            "loopback only (development mode; Tailscale is not used for connections)".to_owned()
        } else if status.require_tailscale_identity {
            "Tailscale address only; peers must be nodes of this tailnet".to_owned()
        } else {
            "Tailscale address only; Tailscale node check DISABLED by configuration".to_owned()
        },
    );
    if ts.available {
        row(
            "Tailscale",
            format!(
                "{} (v{}){}",
                ts.backend,
                ts.version,
                if ts.hint.is_empty() {
                    String::new()
                } else {
                    format!(" - {}", ts.hint)
                }
            ),
        );
        if let (Some(name), Some(addr)) = (&ts.self_name, &ts.self_address) {
            row("Tailscale node", format!("{name} ({addr})"));
        }
        if let Some(tailnet) = &ts.tailnet {
            row(
                "Tailnet",
                format!(
                    "{tailnet} - {} devices, {} online",
                    ts.peers_total, ts.peers_online
                ),
            );
        }
        for problem in &ts.health {
            row("Tailscale health", problem.clone());
        }
    } else {
        row(
            "Tailscale",
            format!("UNAVAILABLE - {}", ts.error.clone().unwrap_or_default()),
        );
    }
    row("Desktop agent", agent_text(&status.agent));
    row(
        "Pairing",
        match status.pairing {
            Some(p) => format!(
                "ACTIVE - expires in {}, {} attempt(s) left",
                format_duration(Duration::from_secs(p.expires_in_secs)),
                p.attempts_left
            ),
            None => "not active".to_owned(),
        },
    );
    row("Sessions", status.sessions.to_string());
    row("Paired devices", status.trusted_devices.to_string());
    out.join("\n")
}

pub fn devices(devices: &[DeviceView]) -> String {
    if devices.is_empty() {
        return "Tailscale reports no devices.".to_owned();
    }
    let rows: Vec<Vec<String>> = devices
        .iter()
        .map(|view| {
            let d = &view.device;
            let state = if d.is_self {
                "this device".to_owned()
            } else if d.key_expired {
                "key expired".to_owned()
            } else if d.online {
                "online".to_owned()
            } else {
                match d.last_seen_unix {
                    Some(seen) => format!("offline since {}", format_unix_local(seen)),
                    None => "offline".to_owned(),
                }
            };
            let paired = match (d.is_self, view.paired, view.incoming_allowed) {
                (true, _, _) => "-",
                (_, false, _) => "no",
                (_, true, true) => "yes (may connect here)",
                (_, true, false) => "yes",
            };
            vec![
                d.name.clone(),
                d.preferred_address()
                    .map(|a| a.to_string())
                    .unwrap_or_else(|| "-".to_owned()),
                d.os.clone(),
                state,
                if d.is_self {
                    "-".to_owned()
                } else {
                    d.path.to_string()
                },
                paired.to_owned(),
                view.session_state.clone().unwrap_or_else(|| "-".to_owned()),
            ]
        })
        .collect();
    table(
        &[
            "NAME",
            "ADDRESS",
            "OS",
            "STATE",
            "TAILSCALE PATH",
            "PAIRED",
            "SESSION",
        ],
        &rows,
    )
}

fn state_text(state: &SessionState) -> String {
    match state {
        SessionState::Connecting => "connecting".to_owned(),
        SessionState::Active => "active".to_owned(),
        SessionState::Reconnecting {
            attempt,
            retry_in_ms,
        } => {
            format!("reconnecting (attempt {attempt}, next in {retry_in_ms} ms)")
        }
        SessionState::AwaitingPeer { remaining_ms } => {
            format!(
                "peer disconnected (kept {} more)",
                format_duration(Duration::from_millis(*remaining_ms))
            )
        }
        SessionState::Closed { reason } => format!("closed: {reason}"),
    }
}

fn direction_text(direction: Direction) -> &'static str {
    match direction {
        Direction::Incoming => "incoming",
        Direction::Outgoing => "outgoing",
    }
}

pub fn sessions(sessions: &[SessionView]) -> String {
    if sessions.is_empty() {
        return "No sessions.".to_owned();
    }
    let rows: Vec<Vec<String>> = sessions
        .iter()
        .map(|view| {
            let s = &view.session;
            vec![
                s.local_id.to_string(),
                if s.peer_name.is_empty() {
                    s.peer_device_id.short()
                } else {
                    s.peer_name.clone()
                },
                direction_text(s.direction).to_owned(),
                state_text(&s.state),
                opt_millis(s.rtt.last_micros),
                opt_millis(s.rtt.avg_micros),
                view.path.to_string(),
                s.reconnects.to_string(),
                s.remote_addr
                    .map(|a| a.to_string())
                    .unwrap_or_else(|| "-".to_owned()),
            ]
        })
        .collect();
    table(
        &[
            "ID",
            "PEER",
            "DIRECTION",
            "STATE",
            "RTT",
            "RTT AVG",
            "TAILSCALE PATH",
            "RECONNECTS",
            "REMOTE",
        ],
        &rows,
    )
}

pub fn session_details(view: &SessionView) -> String {
    let s = &view.session;
    let mut out = Vec::new();
    let mut row = |label: &str, value: String| out.push(format!("{label:<17}{value}"));
    row(
        "Session",
        format!(
            "{} ({}, {})",
            s.local_id,
            direction_text(s.direction),
            s.purpose
        ),
    );
    row("Session id", s.session_id.to_hex());
    row(
        "Peer",
        format!("{} (TS Remote {})", s.peer_name, s.peer_app_version),
    );
    row("Peer device id", s.peer_device_id.fingerprint());
    row(
        "State",
        format!(
            "{}{}",
            state_text(&s.state),
            if s.resumed { " (resumed)" } else { "" }
        ),
    );
    row(
        "Remote address",
        s.remote_addr
            .map(|a| a.to_string())
            .unwrap_or_else(|| "-".to_owned()),
    );
    if let Some(node) = &s.tailscale_node_name {
        row("Tailscale node", node.clone());
    }
    row("Tailscale path", view.path.to_string());
    row("Round trip", rtt(&s.rtt));
    row("QUIC RTT", millis(s.quic_rtt_micros));
    row("Permissions", s.permissions.to_string());
    out.join("\n")
}

pub fn rtt(rtt: &RttStats) -> String {
    if rtt.samples == 0 {
        return "no samples yet".to_owned();
    }
    format!(
        "last {} / min {} / avg {} / max {} ({} samples)",
        opt_millis(rtt.last_micros),
        opt_millis(rtt.min_micros),
        opt_millis(rtt.avg_micros),
        opt_millis(rtt.max_micros),
        rtt.samples
    )
}

fn loss(sent: u64, acked: u64) -> String {
    if sent == 0 {
        return "none sent".to_owned();
    }
    // The newest probe may still be in flight; do not count it as lost.
    let lost = sent.saturating_sub(acked).saturating_sub(1);
    format!(
        "{acked}/{sent} answered ({:.0}% loss)",
        lost as f64 * 100.0 / sent as f64
    )
}

pub fn ping(result: &PingResult) -> String {
    let mut out = Vec::new();
    let mut row = |label: &str, value: String| out.push(format!("{label:<17}{value}"));
    row(
        "Peer",
        format!("{} [{}]", result.peer_name, result.peer_device_id.short()),
    );
    row(
        "Remote address",
        result
            .remote_addr
            .map(|a| a.to_string())
            .unwrap_or_else(|| "-".to_owned()),
    );
    row("TLS identity", "verified (pinned device key)".to_owned());
    row("Round trip", rtt(&result.rtt));
    row("QUIC RTT", millis(result.quic_rtt_micros));
    row(
        "Heartbeats",
        loss(result.heartbeats_sent, result.heartbeats_acked),
    );
    row("Datagrams", loss(result.probes_sent, result.probes_acked));
    row("Tailscale path", result.path.to_string());
    out.join("\n")
}

pub fn trusted(devices: &[TrustedView]) -> String {
    if devices.is_empty() {
        return "No paired devices.".to_owned();
    }
    let rows: Vec<Vec<String>> = devices
        .iter()
        .map(|d| {
            vec![
                d.name.clone(),
                d.device_id.short(),
                if d.incoming_allowed { "yes" } else { "no" }.to_owned(),
                d.tailscale_name.clone().unwrap_or_else(|| "-".to_owned()),
                format_unix_local(d.paired_at_unix),
                format_unix_local(d.last_seen_unix),
            ]
        })
        .collect();
    table(
        &[
            "NAME",
            "DEVICE ID",
            "MAY CONNECT HERE",
            "TAILSCALE NODE",
            "PAIRED",
            "LAST SEEN",
        ],
        &rows,
    )
}

/// One line describing a session event, or `None` for periodic refreshes.
pub fn session_event(
    event: &SessionEvent,
    last_states: &mut std::collections::HashMap<u64, String>,
) -> Option<String> {
    match event {
        SessionEvent::Updated { session } => {
            let text = state_text(&session.state);
            let key = format!("{}|{}", session.state.name(), session.reconnects);
            if last_states.get(&session.local_id) == Some(&key) {
                return None;
            }
            last_states.insert(session.local_id, key);
            if session.state.is_closed() {
                last_states.remove(&session.local_id);
            }
            let peer = if session.peer_name.is_empty() {
                "?"
            } else {
                &session.peer_name
            };
            Some(format!(
                "session {} with {peer} ({}): {text}{}",
                session.local_id,
                direction_text(session.direction),
                if session.state.is_active() && session.resumed {
                    " (resumed)"
                } else {
                    ""
                }
            ))
        }
        SessionEvent::Text {
            local_id,
            peer_name,
            seq,
            text,
            ..
        } => Some(format!("session {local_id} <{peer_name}> #{seq}: {text}")),
        SessionEvent::Paired {
            name,
            device_id,
            direction,
        } => Some(format!(
            "paired with {name} [{}] ({})",
            device_id.short(),
            match direction {
                Direction::Incoming => "it may now connect to this device",
                Direction::Outgoing => "this device may now connect to it",
            }
        )),
        SessionEvent::Rejected {
            remote,
            device_id,
            reason,
        } => Some(format!(
            "rejected connection from {remote}{}: {reason}",
            device_id
                .map(|d| format!(" [{}]", d.short()))
                .unwrap_or_default()
        )),
        SessionEvent::VideoStopped { local_id } => {
            Some(format!("session {local_id}: screen sharing ended"))
        }
        SessionEvent::Notice { local_id, message } => {
            Some(format!("session {local_id}: {message}"))
        }
        SessionEvent::DesktopState { local_id, state } => Some(format!(
            "session {local_id}: display {} is {}x{} @ {} Hz, temporary mode={}, prevent sleep={}",
            state.display + 1,
            state.current.width,
            state.current.height,
            state.current.refresh_hz,
            state.changed,
            state.prevent_sleep,
        )),
        SessionEvent::MicrophoneState { local_id, state } => Some(format!(
            "session {local_id}: microphone route {}",
            if state.error.is_some() {
                "error (see the remote control center)"
            } else if state.active_output.is_some() {
                "active"
            } else {
                "stopped"
            }
        )),
        SessionEvent::HostDevicesState { local_id, state } => Some(format!(
            "session {local_id}: remote speakers muted={}, temporary mute={}, virtual display available={}",
            state.speakers_muted, state.mute_active, state.virtual_display_available,
        )),
        SessionEvent::VirtualDisplayInstallResult { local_id, result } => Some(format!(
            "session {local_id}: virtual display installation {}: {}",
            if result.ok { "succeeded" } else { "failed" },
            result.reason,
        )),
        // Handled inside the service; never sent to its clients.
        SessionEvent::VideoRequested { .. }
        | SessionEvent::DesktopConfigure { .. }
        | SessionEvent::SecurityConfigure { .. }
        | SessionEvent::HostDevicesConfigure { .. }
        | SessionEvent::HostDisplayConfigure { .. }
        | SessionEvent::VirtualDisplayInstall { .. }
        | SessionEvent::SecurityState { .. }
        | SessionEvent::Input { .. }
        | SessionEvent::AudioRequested { .. }
        | SessionEvent::MicrophoneConfigure { .. }
        | SessionEvent::MicrophoneFrame { .. }
        | SessionEvent::ScreenInfo { .. }
        | SessionEvent::Clipboard { .. } => None,
        SessionEvent::HostDisplayState { local_id, state } => Some(format!(
            "session {local_id}: remote display topology {} target(s), only virtual={}",
            state.targets.len(),
            state.only_virtual,
        )),
    }
}

/// Replaces IP addresses with placeholders so that output can be shared.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let is_part = |c: char| c.is_ascii_hexdigit() || c == '.' || c == ':';
        let boundary = i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '.');
        if boundary && chars[i].is_ascii_hexdigit() {
            let mut j = i;
            while j < chars.len() && is_part(chars[j]) {
                j += 1;
            }
            let token: String = chars[i..j].iter().collect();
            let trimmed = token.trim_end_matches([':', '.']);
            let replacement = if let Ok(v4) = trimmed.parse::<std::net::Ipv4Addr>() {
                let o = v4.octets();
                Some(
                    if o[0] == 100 && (64..128).contains(&o[1]) {
                        "100.x.y.z"
                    } else if v4.is_loopback() {
                        "127.0.0.1"
                    } else {
                        "a.b.c.d"
                    }
                    .to_owned(),
                )
            } else if let Ok(sock) = trimmed.parse::<std::net::SocketAddrV4>() {
                let o = sock.ip().octets();
                let ip = if o[0] == 100 && (64..128).contains(&o[1]) {
                    "100.x.y.z"
                } else if sock.ip().is_loopback() {
                    "127.0.0.1"
                } else {
                    "a.b.c.d"
                };
                Some(format!("{ip}:{}", sock.port()))
            } else if trimmed.matches(':').count() >= 2
                && trimmed.parse::<std::net::Ipv6Addr>().is_ok()
            {
                Some("<ipv6>".to_owned())
            } else {
                None
            };
            if let Some(replacement) = replacement {
                out.push_str(&replacement);
                out.push_str(&token[trimmed.len()..]);
                i = j;
                continue;
            }
            out.push_str(&token);
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_alignment() {
        let text = table(
            &["A", "LONGER"],
            &[vec!["xx".into(), "1".into()], vec!["y".into(), "22".into()]],
        );
        assert_eq!(text, "A   LONGER\nxx  1\ny   22");
    }

    #[test]
    fn millisecond_formatting() {
        assert_eq!(millis(1_234), "1.23 ms");
        assert_eq!(millis(45_678), "45.7 ms");
        assert_eq!(opt_millis(None), "-");
    }

    #[test]
    fn loss_ignores_the_probe_in_flight() {
        assert_eq!(loss(0, 0), "none sent");
        assert_eq!(loss(5, 5), "5/5 answered (0% loss)");
        assert_eq!(loss(5, 4), "4/5 answered (0% loss)");
        assert_eq!(loss(10, 4), "4/10 answered (50% loss)");
    }

    #[test]
    fn redaction() {
        assert_eq!(
            redact("node (100.101.102.103) via 192.168.1.20:41641."),
            "node (100.x.y.z) via a.b.c.d:41641."
        );
        assert_eq!(
            redact("listening on 100.64.0.1:49321 (QUIC)"),
            "listening on 100.x.y.z:49321 (QUIC)"
        );
        assert_eq!(
            redact("loopback 127.0.0.1:50001"),
            "loopback 127.0.0.1:50001"
        );
        assert_eq!(redact("v6 fd7a:115c:a1e0::1 ok"), "v6 <ipv6> ok");
        // Versions, times and ids are left alone.
        let keep = "TS Remote 0.1.0 at 12:30:05, id A1B2-C3D4, 1.104.7";
        assert_eq!(redact(keep), keep);
    }
}
