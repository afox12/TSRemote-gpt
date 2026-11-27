//! `tsremote service ...` - managing the Windows service.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use tsremote_core::version::{SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME, SERVICE_NAME, exe};
use tsremote_platform::PlatformError;
use tsremote_platform::security::is_elevated;
use tsremote_platform::service::{
    self, InstallOutcome, RunState, ServiceSpec, ServiceStatusInfo, is_registered_executable,
};

const START_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

const ELEVATION_HINT: &str = "this command changes a Windows service and needs administrator rights.\n\
     Open an elevated prompt (right-click PowerShell > Run as administrator) and run it again.";

/// The service executable installed next to this program.
pub fn service_executable() -> anyhow::Result<PathBuf> {
    let dir = std::env::current_exe()
        .context("cannot determine the location of this program")?
        .parent()
        .map(PathBuf::from)
        .context("this program has no parent directory")?;
    let path = dir.join(exe::SERVICE);
    if !path.is_file() {
        bail!(
            "{} was not found next to tsremote.exe ({})",
            exe::SERVICE,
            dir.display()
        );
    }
    Ok(path)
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

pub fn install(start: bool) -> anyhow::Result<()> {
    let executable = service_executable()?;
    require_elevation()?;
    let spec = ServiceSpec {
        name: SERVICE_NAME.to_owned(),
        display_name: SERVICE_DISPLAY_NAME.to_owned(),
        description: SERVICE_DESCRIPTION.to_owned(),
        executable: executable.clone(),
        arguments: Vec::new(),
    };
    match service::install(&spec).map_err(explain)? {
        InstallOutcome::Installed => println!("Installed the service {SERVICE_NAME}."),
        InstallOutcome::Updated => println!("Updated the existing service {SERVICE_NAME}."),
    }
    println!("  executable:  {}", executable.display());
    println!("  account:     LocalSystem");
    println!("  start type:  automatic, restarts after failures");
    println!("No firewall rule was added. If connections from other devices time out, allow");
    println!("inbound UDP for the service on the Tailscale interface (see the README).");
    if start {
        self::start()?;
    } else {
        println!("Start it with `tsremote service start`.");
    }
    Ok(())
}

pub fn uninstall() -> anyhow::Result<()> {
    require_elevation()?;
    service::uninstall(SERVICE_NAME, STOP_TIMEOUT).map_err(explain)?;
    println!("Removed the service {SERVICE_NAME}.");
    println!("Device identity and paired devices were kept in %ProgramData%\\TSRemote.");
    Ok(())
}

pub fn start() -> anyhow::Result<()> {
    require_elevation()?;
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
    if let Some(path) = &info.executable {
        let note = match service_executable() {
            Ok(expected) if !is_registered_executable(path, &expected) => {
                "  (differs from the copy next to this tsremote.exe)"
            }
            _ => "",
        };
        lines.push(format!("  executable      {}{note}", path.display()));
    }
    if let (RunState::Stopped, Some(code)) = (info.state, info.exit_code) {
        if code != 0 {
            lines.push(format!("  last exit code  {code} (see the service log)"));
        }
    }
    lines.join("\n")
}

pub fn status() -> anyhow::Result<()> {
    println!("{}", describe(&query()?));
    Ok(())
}
