//! `tsremote service ...` - managing the Windows service.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use tsremote_core::paths::control_pipe_name;
use tsremote_core::version::{SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME, SERVICE_NAME, exe};
use tsremote_ipc::client::{ClientError, ControlClient};
use tsremote_ipc::control::{Request, Response};
use tsremote_platform::PlatformError;
use tsremote_platform::security::is_elevated;
use tsremote_platform::service::{
    self, InstallOutcome, RunState, ServiceSpec, ServiceStatusInfo, is_registered_executable,
};

const START_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

const ELEVATION_HINT: &str = "this command changes a Windows service and needs administrator rights.\n\
     Open an elevated prompt (right-click PowerShell > Run as administrator) and run it again.";

/// Arguments with which Windows starts the service.
pub const SERVICE_ARGUMENTS: [&str; 2] = ["service", "run"];

/// The program registered as the service: this very executable.
pub fn service_executable() -> anyhow::Result<PathBuf> {
    std::env::current_exe().context("cannot determine the location of this program")
}

fn require_elevation() -> anyhow::Result<()> {
    if is_elevated() {
        Ok(())
    } else {
        bail!("{ELEVATION_HINT}")
    }
}

fn explain(error: PlatformError) -> anyhow::Error {
    match error {
        PlatformError::AccessDenied(_) => anyhow::anyhow!("{ELEVATION_HINT}"),
        PlatformError::ServiceNotInstalled(_) => anyhow::anyhow!(
            "the TS Remote service is not installed; install it with `tsremote service install`"
        ),
        other => anyhow::anyhow!(other),
    }
}

/// Directory the service is installed to.
fn install_dir() -> anyhow::Result<PathBuf> {
    let base = std::env::var_os("ProgramFiles")
        .filter(|v| !v.is_empty())
        .context("the ProgramFiles environment variable is not set")?;
    Ok(PathBuf::from(base).join("TS Remote"))
}

/// Name of the Windows Firewall rule managed by TS Remote.
const FIREWALL_RULE: &str = "TS Remote (QUIC, Tailscale addresses)";

/// Remote addresses the firewall rule admits: the Tailscale address ranges.
const TAILSCALE_RANGES: &str = "100.64.0.0/10,fd7a:115c:a1e0::/48";

fn netsh(args: &[String]) -> anyhow::Result<bool> {
    let root = std::env::var_os("SystemRoot").context("SystemRoot is not set")?;
    let netsh = PathBuf::from(root).join("System32").join("netsh.exe");
    let status = std::process::Command::new(&netsh)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| format!("cannot run {}", netsh.display()))?;
    Ok(status.success())
}

fn remove_firewall_rule() -> anyhow::Result<bool> {
    netsh(&[
        "advfirewall".into(),
        "firewall".into(),
        "delete".into(),
        "rule".into(),
        format!("name={FIREWALL_RULE}"),
    ])
}

/// Allows inbound UDP for `program` from Tailscale addresses only.
fn add_firewall_rule(program: &Path) -> anyhow::Result<()> {
    let _ = remove_firewall_rule();
    let added = netsh(&[
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        format!("name={FIREWALL_RULE}"),
        "dir=in".into(),
        "action=allow".into(),
        "protocol=UDP".into(),
        format!("program={}", program.display()),
        format!("remoteip={TAILSCALE_RANGES}"),
        "profile=any".into(),
    ])?;
    if !added {
        bail!("Windows Firewall refused the rule (netsh advfirewall firewall add rule)");
    }
    Ok(())
}

/// Extracts the program from the command line stored by the service manager
/// (`"C:\dir\tsremote.exe" service run`).
pub fn registered_program(command_line: &Path) -> PathBuf {
    let text = command_line.to_string_lossy();
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return PathBuf::from(&rest[..end]);
    }
    let lower = text.to_ascii_lowercase();
    match lower.find(".exe ") {
        Some(at) => PathBuf::from(&text[..at + 4]),
        None => PathBuf::from(text),
    }
}

/// Called after local administrator approval. A default per-user daemon
/// owns the same pipe as the installed service, so stop it gracefully before
/// starting the service; isolated instances and their data are left alone.
async fn stop_default_user_daemon() -> anyhow::Result<()> {
    let client =
        match ControlClient::connect(&control_pipe_name(None), Duration::from_secs(2)).await {
            Ok(client) => client,
            Err(ClientError::ServiceNotRunning(_)) => return Ok(()),
            Err(error) => {
                return Err(error).context(
                    "cannot inspect the existing background process before installing the service",
                );
            }
        };
    let Response::Status(status) = client
        .call(Request::GetStatus, Duration::from_secs(3))
        .await?
    else {
        bail!("the existing background process returned an unexpected status");
    };
    if status.mode == "service" {
        return Ok(());
    }
    anyhow::ensure!(
        status.mode == "console" && status.instance.is_none(),
        "the default pipe belongs to an unexpected background process; it was not stopped"
    );
    let image = tsremote_platform::process::process_image_path(status.process_id)?;
    anyhow::ensure!(
        image
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(exe::MAIN)),
        "the reported background process is not tsremote.exe; it was not stopped"
    );
    let exit = tsremote_platform::process::ProcessExitWaiter::open(status.process_id)?;
    let shutdown = client.call(Request::Shutdown, Duration::from_secs(5)).await;
    drop(client);
    let exited = exit.wait(STOP_TIMEOUT).await?;
    if !exited {
        shutdown.context("the existing user background did not accept shutdown")?;
        bail!(
            "the existing user background did not exit; close it locally and retry installing the service"
        );
    }
    println!(
        "Stopped the previous per-user background. Its identity and pairings remain in {}. The installed service uses %ProgramData%\\TSRemote.",
        status.data_dir
    );
    Ok(())
}

pub async fn install(start: bool, in_place: bool, firewall: bool) -> anyhow::Result<()> {
    let source = service_executable()?;
    require_elevation()?;

    let executable = if in_place {
        source
    } else {
        let dir = install_dir()?;
        let target = dir.join(exe::MAIN);
        if !tsremote_platform::process::same_file(&source, &target) {
            // A running service locks its file; stop it before replacing it.
            match service::stop(SERVICE_NAME, STOP_TIMEOUT) {
                Ok(()) | Err(PlatformError::ServiceNotInstalled(_)) => {}
                Err(e) => return Err(explain(e)),
            }
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
            std::fs::copy(&source, &target).with_context(|| {
                format!(
                    "cannot copy the program to {} (is TS Remote still running from there?)",
                    target.display()
                )
            })?;
            println!("Copied the program to {}.", target.display());
        }
        target
    };

    let spec = ServiceSpec {
        name: SERVICE_NAME.to_owned(),
        display_name: SERVICE_DISPLAY_NAME.to_owned(),
        description: SERVICE_DESCRIPTION.to_owned(),
        executable: executable.clone(),
        arguments: SERVICE_ARGUMENTS.iter().map(|a| (*a).to_owned()).collect(),
    };
    match service::install(&spec).map_err(explain)? {
        InstallOutcome::Installed => println!("Installed the service {SERVICE_NAME}."),
        InstallOutcome::Updated => println!("Updated the existing service {SERVICE_NAME}."),
    }
    println!("  program:     {}", executable.display());
    println!("  account:     LocalSystem");
    println!("  start type:  automatic, restarts after failures");
    if firewall {
        add_firewall_rule(&executable)?;
        println!(
            "Added the firewall rule \"{FIREWALL_RULE}\" (inbound UDP from {TAILSCALE_RANGES})."
        );
    } else {
        println!("No firewall rule was added. If other devices cannot connect, install again");
        println!("with --firewall.");
    }
    if start {
        self::start().await?;
    } else {
        println!("Start it with `tsremote service start`.");
    }
    Ok(())
}

pub fn uninstall() -> anyhow::Result<()> {
    require_elevation()?;
    match service::uninstall(SERVICE_NAME, STOP_TIMEOUT) {
        Ok(()) => println!("Removed the service {SERVICE_NAME}."),
        Err(PlatformError::ServiceNotInstalled(_)) => {
            println!("The service {SERVICE_NAME} was already removed.")
        }
        Err(error) => return Err(explain(error)),
    }
    if remove_firewall_rule().context("service removed, but Windows Firewall cleanup failed")? {
        println!("Removed the firewall rule \"{FIREWALL_RULE}\".");
    } else {
        println!(
            "No matching TS Remote firewall rule was found, or Windows Firewall did not remove it. Inspect Windows Firewall if removal was expected."
        );
    }
    println!("Device identity and paired devices were kept in %ProgramData%\\TSRemote.");
    println!("The program file itself was not deleted.");
    println!(
        "For program/startup cleanup use the package's uninstall.ps1; -RemoveData explicitly also clears stored data."
    );
    Ok(())
}

pub async fn start() -> anyhow::Result<()> {
    require_elevation()?;
    if service::query(SERVICE_NAME).map_err(explain)?.state == RunState::NotInstalled {
        bail!("the TS Remote service is not installed; install it with `tsremote service install`");
    }
    stop_default_user_daemon().await?;
    service::start(SERVICE_NAME, START_TIMEOUT).map_err(explain)?;
    println!("The service {SERVICE_NAME} is running.");
    Ok(())
}

pub fn stop() -> anyhow::Result<()> {
    require_elevation()?;
    service::stop(SERVICE_NAME, STOP_TIMEOUT).map_err(explain)?;
    println!("The service {SERVICE_NAME} is stopped.");
    Ok(())
}

pub fn query() -> anyhow::Result<ServiceStatusInfo> {
    service::query(SERVICE_NAME).map_err(explain)
}

pub fn describe(info: &ServiceStatusInfo) -> String {
    let mut lines = vec![format!(
        "Windows service   {SERVICE_NAME}: {}",
        info.state.name()
    )];
    if let Some(pid) = info.process_id {
        lines.push(format!("  process id      {pid}"));
    }
    if let Some(auto) = info.auto_start {
        lines.push(format!(
            "  start type      {}",
            if auto {
                "automatic"
            } else {
                "manual or disabled"
            }
        ));
    }
    if let Some(command_line) = &info.executable {
        let program = registered_program(command_line);
        let note = match service_executable() {
            Ok(own) if !is_registered_executable(&program, &own) => {
                "  (a different copy than this tsremote.exe)"
            }
            _ => "",
        };
        lines.push(format!("  program         {}{note}", program.display()));
    }
    if let (RunState::Stopped, Some(code)) = (info.state, info.exit_code)
        && code != 0
    {
        lines.push(format!("  last exit code  {code} (see the service log)"));
    }
    lines.join("\n")
}

pub fn status() -> anyhow::Result<()> {
    println!("{}", describe(&query()?));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_is_extracted_from_the_service_command_line() {
        let cases = [
            (
                r#""C:\Program Files\TS Remote\tsremote.exe" service run"#,
                r"C:\Program Files\TS Remote\tsremote.exe",
            ),
            (
                r"C:\tools\tsremote.exe service run",
                r"C:\tools\tsremote.exe",
            ),
            (r"C:\tools\tsremote.exe", r"C:\tools\tsremote.exe"),
            (r#""C:\a b\tsremote.exe""#, r"C:\a b\tsremote.exe"),
        ];
        for (command_line, program) in cases {
            assert_eq!(
                registered_program(Path::new(command_line)),
                PathBuf::from(program)
            );
        }
    }

    #[test]
    fn the_firewall_rule_is_limited_to_tailscale_addresses() {
        assert_eq!(TAILSCALE_RANGES, "100.64.0.0/10,fd7a:115c:a1e0::/48");
        assert!(!TAILSCALE_RANGES.contains("any"));
    }

    #[tokio::test]
    async fn changing_the_service_is_refused_without_elevation() {
        if is_elevated() {
            return;
        }
        for result in [
            install(true, true, false).await,
            uninstall(),
            start().await,
            stop(),
        ] {
            let message = result.unwrap_err().to_string();
            assert!(message.contains("administrator"), "{message}");
        }
    }
}
