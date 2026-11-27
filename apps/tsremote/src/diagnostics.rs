//! `tsremote diagnostics` - one report covering every layer.

use std::fmt::Write as _;
use std::time::Duration;

use tsremote_core::config::TailscaleConfig;
use tsremote_core::version;
use tsremote_core::{AppPaths, DataScope};
use tsremote_ipc::ControlClient;
use tsremote_ipc::client::ClientError;
use tsremote_ipc::control::{ListenerView, Request, Response};
use tsremote_platform::security::current_token_info;
use tsremote_tailscale::{CliProvider, PingOptions, TailscaleProvider};

use crate::{output, service_cmd};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Builds the diagnostics report. `target` adds path and round-trip
/// measurements to one device.
pub async fn report(instance: Option<&str>, target: Option<&str>) -> String {
    let mut out = String::new();
    let mut problems: Vec<String> = Vec::new();
    macro_rules! line {
        ($($arg:tt)*) => {{ let _ = writeln!(out, $($arg)*); }};
    }

    line!("TS Remote diagnostics");
    line!("=====================");
    line!("version           {}", version::VERSION);
    line!(
        "windows           {}",
        std::env::var("OS").unwrap_or_default()
    );
    match current_token_info() {
        Ok(token) => line!(
            "process           Windows session {}, {}",
            token.session_id,
            if token.elevated {
                "elevated (administrator)"
            } else {
                "not elevated"
            }
        ),
        Err(e) => line!("process           unknown ({e})"),
    }
    if let Some(instance) = instance {
        line!("instance          {instance}");
    }

    // ---- Tailscale, asked directly (independent of the service) ----------
    line!();
    line!("[Tailscale]");
    let tailscale = CliProvider::new(&TailscaleConfig::default());
    line!("backend           {}", tailscale.describe());
    let snapshot = match tailscale.status().await {
        Ok(snapshot) => {
            line!(
                "state             {} (v{})",
                snapshot.backend,
                snapshot.version
            );
            if !snapshot.backend.is_running() {
                problems.push(format!(
                    "Tailscale is {}. {}",
                    snapshot.backend,
                    snapshot.backend.hint()
                ));
            }
            if let Some(me) = &snapshot.self_device {
                line!(
                    "this node         {} ({})",
                    me.name,
                    me.preferred_address()
                        .map(|a| a.to_string())
                        .unwrap_or_else(|| "no address".into())
                );
            }
            line!(
                "tailnet           {} - {} devices, {} online",
                snapshot.tailnet_name.as_deref().unwrap_or("-"),
                snapshot.peers.len(),
                snapshot.peers.iter().filter(|p| p.online).count()
            );
            for problem in &snapshot.health {
                line!("health            {problem}");
                problems.push(format!("Tailscale health check: {problem}"));
            }
            for warning in &snapshot.warnings {
                line!("parser warning    {warning}");
            }
            Some(snapshot)
        }
        Err(e) => {
            line!("state             UNAVAILABLE ({}) - {e}", e.kind());
            problems.push(format!("Tailscale cannot be queried: {e}"));
            None
        }
    };

    // ---- Windows service -------------------------------------------------
    line!();
    line!("[Windows service]");
    match service_cmd::query() {
        Ok(info) => line!("{}", service_cmd::describe(&info)),
        Err(e) => line!("cannot query the service manager: {e}"),
    }

    // ---- Running service (control pipe) ----------------------------------
    line!();
    line!("[TS Remote service]");
    let pipe = tsremote_core::paths::control_pipe_name(instance);
    line!("control pipe      {pipe}");
    let client = match ControlClient::connect(&pipe, Duration::from_secs(3)).await {
        Ok(client) => Some(client),
        Err(e) => {
            line!("connection        FAILED - {e}");
            problems.push(match e {
                ClientError::ServiceNotRunning(_) => {
                    "The TS Remote service is not running.".to_owned()
                }
                other => other.to_string(),
            });
            None
        }
    };
    if let Some(client) = &client {
        match client.call(Request::GetStatus, TIMEOUT).await {
            Ok(Response::Status(status)) => {
                line!("{}", output::status(&status));
                if let ListenerView::Waiting { reason } = &status.listener {
                    problems.push(format!("The QUIC listener is not listening: {reason}"));
                }
                if let tsremote_ipc::control::AgentView::Failed { reason } = &status.agent {
                    problems.push(format!("The desktop agent is not connected: {reason}"));
                }
                if status.ipc_version != tsremote_ipc::IPC_VERSION {
                    problems.push(
                        "tsremote.exe and the running service have different versions.".to_owned(),
                    );
                }
            }
            Ok(other) => line!("unexpected answer: {other:?}"),
            Err(e) => {
                line!("status            FAILED - {e}");
                problems.push(e.to_string());
            }
        }
        line!();
        line!("[Sessions]");
        match client.call(Request::ListSessions, TIMEOUT).await {
            Ok(Response::Sessions(sessions)) => line!("{}", output::sessions(&sessions)),
            Ok(other) => line!("unexpected answer: {other:?}"),
            Err(e) => line!("FAILED - {e}"),
        }
        line!();
        line!("[Paired devices]");
        match client.call(Request::ListTrusted, TIMEOUT).await {
            Ok(Response::Trusted(devices)) => line!("{}", output::trusted(&devices)),
            Ok(other) => line!("unexpected answer: {other:?}"),
            Err(e) => line!("FAILED - {e}"),
        }
    }

    // ---- Optional measurements to one device -----------------------------
    if let Some(target) = target {
        line!();
        line!("[Path to {target}]");
        let device = snapshot
            .as_ref()
            .and_then(|s| match s.find_peers(target).as_slice() {
                [one] => Some((*one).clone()),
                _ => None,
            });
        match device
            .as_ref()
            .and_then(|d| d.preferred_address().map(|a| (d, a)))
        {
            Some((device, addr)) => {
                line!(
                    "tailscale node    {} ({addr}), {}",
                    device.name,
                    if device.online { "online" } else { "OFFLINE" }
                );
                let options = PingOptions {
                    count: 4,
                    timeout: Duration::from_secs(3),
                };
                match tailscale.ping(addr, options).await {
                    Ok(report) => {
                        for (i, reply) in report.replies.iter().enumerate() {
                            line!(
                                "tailscale ping {}  {} in {}",
                                i + 1,
                                reply.path,
                                output::millis(reply.latency_micros)
                            );
                        }
                        if report.timeouts > 0 {
                            line!("tailscale ping    {} timed out", report.timeouts);
                        }
                        if let Some(error) = &report.error {
                            line!("tailscale ping    {error}");
                        }
                        line!(
                            "tailscale path    {} (as reported by Tailscale)",
                            report.final_path()
                        );
                        if report.replies.is_empty() {
                            problems
                                .push(format!("{} does not answer Tailscale pings.", device.name));
                        }
                    }
                    Err(e) => line!("tailscale ping    FAILED - {e}"),
                }
            }
            None => line!("tailscale node    not found (or ambiguous) in the tailnet"),
        }
        if let Some(client) = &client {
            let request = Request::Ping {
                target: target.to_owned(),
                count: 5,
            };
            match client.call(request, Duration::from_secs(40)).await {
                Ok(Response::Ping(result)) => {
                    line!("TS Remote (QUIC + TLS + authentication):");
                    line!("{}", output::ping(&result));
                }
                Ok(other) => line!("unexpected answer: {other:?}"),
                Err(e) => {
                    line!("TS Remote ping    FAILED - {e}");
                    problems.push(format!("TS Remote cannot reach {target}: {e}"));
                }
            }
        }
    }

    // ---- Local files -----------------------------------------------------
    line!();
    line!("[Files]");
    for (label, scope) in [
        ("machine data", DataScope::Machine),
        ("user data", DataScope::User),
    ] {
        match AppPaths::resolve(scope, instance) {
            Ok(paths) => line!(
                "{label:<17} {} ({})",
                paths.data_dir.display(),
                if paths.data_dir.is_dir() {
                    "exists"
                } else {
                    "not created"
                }
            ),
            Err(e) => line!("{label:<17} unknown ({e})"),
        }
    }

    line!();
    if problems.is_empty() {
        line!("Result: no problems found.");
    } else {
        line!("Result: {} problem(s) found:", problems.len());
        for problem in &problems {
            line!("  - {problem}");
        }
    }
    out
}
