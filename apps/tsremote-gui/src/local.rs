//! Actions the window carries out itself, without the service: starting the
//! service for the current user, and installing or removing the Windows
//! service (which asks for administrator rights through the UAC prompt).

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tsremote_platform::elevate::{ElevatedOutcome, run_elevated};

/// `CREATE_NO_WINDOW | DETACHED_PROCESS`: the background service must not
/// share (or create) a console and must survive the window.
const DETACHED: u32 = 0x0800_0000 | 0x0000_0008;

/// Time allowed for an elevated install or uninstall, including the prompt.
const ELEVATED_TIMEOUT: Duration = Duration::from_secs(180);

fn own_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot locate this program: {e}"))
}

/// Starts the service as a background process of the current user. Needs no
/// administrator rights; the service stops when it is told to or at logoff.
pub fn start_user_service(instance: Option<&str>) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let exe = own_exe()?;
    let mut command = std::process::Command::new(&exe);
    if let Some(instance) = instance {
        command.args(["--instance", instance]);
    }
    command
        .args(["service", "console"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED);
    command
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    Ok("TS Remote is starting for the current user...".to_owned())
}

fn elevated(args: &[&str], done: &str) -> Result<String, String> {
    let exe = own_exe()?;
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    match run_elevated(&exe, &args, ELEVATED_TIMEOUT) {
        Ok(ElevatedOutcome::Exited(0)) => Ok(done.to_owned()),
        Ok(ElevatedOutcome::Exited(code)) => Err(format!(
            "`tsremote {}` failed (exit code {code}). Run it in an elevated terminal to see why.",
            args.join(" ")
        )),
        Ok(ElevatedOutcome::Declined) => {
            Err("Administrator rights were not granted; nothing was changed.".to_owned())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Installs TS Remote as a Windows service (UAC prompt). With `firewall`,
/// also allows inbound connections from Tailscale addresses.
pub fn install_service(firewall: bool) -> Result<String, String> {
    let mut args = vec!["service", "install"];
    if firewall {
        args.push("--firewall");
    }
    elevated(
        &args,
        "TS Remote was installed and starts with Windows from now on.",
    )
}

/// Removes the Windows service (UAC prompt). Pairings are kept.
pub fn uninstall_service() -> Result<String, String> {
    elevated(
        &["service", "uninstall"],
        "The TS Remote service was removed.",
    )
}
