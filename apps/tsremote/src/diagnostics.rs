//! `tsremote diagnostics` - one report covering every layer.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use tsremote_core::config::TailscaleConfig;
use tsremote_core::version;
use tsremote_core::{AppPaths, Config, DataScope};
use tsremote_ipc::ControlClient;
use tsremote_ipc::client::ClientError;
use tsremote_ipc::control::{AgentView, ListenerView, Request, Response};
use tsremote_platform::security::current_token_info;
use tsremote_tailscale::{CliProvider, PingOptions, TailscaleProvider};

use crate::{output, service_cmd};

const TIMEOUT: Duration = Duration::from_secs(20);

fn agent_problems(agent: &AgentView, service_version: &str) -> Vec<String> {
    match agent {
        AgentView::Disabled => vec!["The desktop agent is disabled in configuration; screen, input and clipboard cannot work. Enable agent.auto_start and restart the background.".to_owned()],
        AgentView::NoInteractiveSession => vec!["No user is logged on at this computer's console. Sign in locally before requesting its desktop.".to_owned()],
        AgentView::Starting { .. } => vec!["The desktop agent is still starting. Retry shortly; if it stays here, inspect the agent log.".to_owned()],
        AgentView::Failed { reason } => vec![format!("The desktop agent is not connected: {reason}")],
        AgentView::Connected { version, desktop, .. } => {
            let mut problems = Vec::new();
            if version != service_version {
                problems.push(format!("The desktop agent ({version}) and background ({service_version}) have different versions. Restart the background from the current package."));
            }
            if desktop.monitor_count == 0 || desktop.primary_width == 0 || desktop.primary_height == 0 {
                problems.push("The agent sees no usable display. Check the logged-on desktop and display connection.".to_owned());
            }
            problems
        }
    }
}

fn service_version_problems(
    current: &str,
    minimum: &str,
    background: &str,
    agent: &AgentView,
) -> Vec<String> {
    let mut problems = agent_problems(agent, background);
    match version::background_compatible(background, minimum) {
        Ok(true) => {}
        Ok(false) => problems.push(format!(
            "This window/CLI is {current} and requires background {minimum} or later, but the running background is {background}. Update the background, then reconnect."
        )),
        Err(error) => problems.push(format!(
            "Cannot confirm background compatibility: {error}. No background replacement is implied; inspect the running program and its version."
        )),
    }
    problems
}

fn file_state(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            let changed = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|time| tsremote_core::timeutil::format_unix_local(time.as_secs()))
                .unwrap_or_else(|| "unknown".to_owned());
            format!("exists; {} bytes; modified {changed}", metadata.len())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "not created".to_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            "access restricted to its owning account/service".to_owned()
        }
        Err(error) => format!("unavailable ({error})"),
    }
}

/// Exports only the rendered report, never private key or pairing files.
/// create_new prevents an accidental overwrite of another document.
pub fn export(path: &Path, report: &str) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)
        .map_err(|error| anyhow::anyhow!("cannot create diagnostics file {}: {error}; choose a new filename if it already exists", path.display()))?;
    file.write_all(report.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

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
    line!("minimum background {}", version::MIN_BACKGROUND_VERSION);
    line!("IPC version       {}", tsremote_ipc::IPC_VERSION);
    if let Ok(executable) = std::env::current_exe() {
        line!("program           {}", executable.display());
    }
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
        Err(e) => {
            line!("cannot query the service manager: {e}");
            problems.push(format!("Windows service state cannot be queried: {e}"));
        }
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
                problems.extend(service_version_problems(
                    version::VERSION,
                    version::MIN_BACKGROUND_VERSION,
                    &status.app_version,
                    &status.agent,
                ));
                if let AgentView::Connected { desktop, .. } = &status.agent {
                    line!(
                        "input privileges  agent elevated={}, secure desktop={}",
                        desktop.elevated,
                        desktop.secure_desktop
                    );
                    if !desktop.elevated {
                        line!(
                            "input limit       ordinary applications only; elevated windows require locally approved administrator control"
                        );
                    }
                }
                if status.ipc_version != tsremote_ipc::IPC_VERSION {
                    problems.push(
                        "The program and running background have incompatible IPC versions."
                            .to_owned(),
                    );
                }
            }
            Ok(other) => {
                line!("unexpected answer: {other:?}");
                problems.push("The background returned an unexpected status response.".to_owned());
            }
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
            Err(e) => {
                line!("FAILED - {e}");
                problems.push(format!("Cannot list sessions: {e}"));
            }
        }
        line!();
        line!("[Paired devices]");
        match client.call(Request::ListTrusted, TIMEOUT).await {
            Ok(Response::Trusted(devices)) => line!("{}", output::trusted(&devices)),
            Ok(other) => line!("unexpected answer: {other:?}"),
            Err(e) => {
                line!("FAILED - {e}");
                problems.push(format!("Cannot list paired devices: {e}"));
            }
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
                    Err(e) => {
                        line!("tailscale ping    FAILED - {e}");
                        problems.push(format!("Tailscale cannot reach {target}: {e}"));
                    }
                }
            }
            None => {
                line!("tailscale node    not found (or ambiguous) in the tailnet");
                problems.push(format!("Target {target} was not found uniquely in the tailnet; use its complete name or Tailscale address."));
            }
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
    line!(
        "persistence       identities and pairings live outside the executable/extracted package folder"
    );
    line!(
        "account scope     user and Windows service are separate DPAPI identities; do not copy their encrypted files between accounts"
    );
    if let Some(override_dir) = std::env::var_os(tsremote_core::paths::ENV_DATA_DIR) {
        line!(
            "data override     {} (TSREMOTE_DATA_DIR)",
            Path::new(&override_dir).display()
        );
    }
    for (label, scope) in [
        ("machine data", DataScope::Machine),
        ("user data", DataScope::User),
    ] {
        match AppPaths::resolve(scope, instance) {
            Ok(paths) => {
                line!("{label:<17} {}", paths.data_dir.display());
                for (name, path) in [
                    ("identity", paths.identity_file()),
                    ("pairings", paths.trust_store_file()),
                    ("configuration", paths.config_file()),
                ] {
                    line!("  {name:<15} {}", file_state(&path));
                }
                if paths.config_file().is_file() {
                    match Config::load(&paths.config_file()) {
                        Ok(_) => line!("  config check    valid"),
                        Err(error) => {
                            line!("  config check    FAILED - {error}");
                            problems.push(format!("Invalid {label} configuration: {error}"));
                        }
                    }
                }
                line!("  logs            {}", paths.log_dir().display());
            }
            Err(e) => line!("{label:<17} unknown ({e})"),
        }
    }
    if let Ok(user) = AppPaths::resolve_default(DataScope::User, instance) {
        line!(
            "data source choice {} ({})",
            user.data_dir.join("data-source.toml").display(),
            file_state(&user.data_dir.join("data-source.toml"))
        );
        if user.identity_file().is_file() {
            line!(
                "history recovery  historical per-user identity exists; use Settings > data source to restore it if the Windows service shows different pairings"
            );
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

#[cfg(test)]
mod tests {
    use super::*;
    use tsremote_ipc::control::DesktopView;

    fn connected_agent(version: &str) -> AgentView {
        AgentView::Connected {
            windows_session: 1,
            process_id: 100,
            user: "test".into(),
            version: version.into(),
            desktop: DesktopView {
                primary_width: 1920,
                primary_height: 1080,
                monitor_count: 1,
                ..DesktopView::default()
            },
            connected_at_unix: 0,
        }
    }

    #[test]
    fn newer_window_with_compatible_background_is_not_a_diagnostic_fault() {
        let agent = connected_agent("0.2.7");
        assert!(service_version_problems("0.2.8", "0.2.7", "0.2.7", &agent).is_empty());
        let old = service_version_problems("0.2.8", "0.2.7", "0.2.6", &connected_agent("0.2.6"));
        assert_eq!(old.len(), 1);
        assert!(old[0].contains("requires background 0.2.7"));
        assert!(!service_version_problems("0.2.8", "0.2.7", "unknown", &agent).is_empty());
    }

    #[test]
    fn compatible_background_does_not_hide_its_agent_version_mismatch() {
        let problems =
            service_version_problems("0.2.8", "0.2.7", "0.2.7", &connected_agent("0.2.6"));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("different versions"));
    }

    #[test]
    fn agent_diagnostics_distinguish_absent_desktop_version_and_privileges() {
        assert!(agent_problems(&AgentView::Disabled, "1.0")[0].contains("disabled"));
        assert!(agent_problems(&AgentView::NoInteractiveSession, "1.0")[0].contains("Sign in"));
        let agent = AgentView::Connected {
            windows_session: 1,
            process_id: 100,
            user: "test".into(),
            version: "0.9".into(),
            desktop: DesktopView::default(),
            connected_at_unix: 0,
        };
        let problems = agent_problems(&agent, "1.0");
        assert_eq!(problems.len(), 2);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("different versions"))
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("no usable display"))
        );
    }

    #[test]
    fn diagnostic_export_never_overwrites_an_existing_file() {
        let dir =
            std::env::temp_dir().join(format!("tsremote-diagnostic-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.txt");
        let _ = std::fs::remove_file(&path);
        export(&path, "test report").unwrap();
        assert!(export(&path, "replacement").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "test report");
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
