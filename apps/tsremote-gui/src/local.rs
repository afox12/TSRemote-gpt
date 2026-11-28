//! Actions the window carries out itself, without the service: starting the
//! service for the current user, and installing or removing the Windows
//! service (which asks for administrator rights through the UAC prompt).

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use tsremote_platform::elevate::{ElevatedOutcome, ElevationLaunch, run_elevated, spawn_elevated};

/// Time allowed for an elevated install or uninstall, including the prompt.
const ELEVATED_TIMEOUT: Duration = Duration::from_secs(180);
static SERVICE_OPERATION: Mutex<()> = Mutex::new(());

fn own_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot locate this program: {e}"))
}

fn remote_window_command(
    exe: &Path,
    instance: Option<&str>,
    target: &str,
) -> Result<Command, String> {
    let target = target.trim();
    if target.is_empty() || target.contains('\0') {
        return Err("请选择要控制的设备。".to_owned());
    }
    let mut command = Command::new(exe);
    if let Some(instance) = instance {
        tsremote_core::paths::validate_instance_name(instance)
            .map_err(|error| error.to_string())?;
        command.args(["--instance", instance]);
    } else {
        command.env_remove(tsremote_core::paths::ENV_INSTANCE);
    }
    // Each viewer has its own decoder, audio playback, input ownership and
    // control-pipe subscription while reusing this service's paired sessions.
    // Passing arguments directly also preserves spaces and non-Latin names.
    command
        .args(["view", "--", target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no extra console.
    Ok(command)
}

/// Open another device in an independent viewer without replacing this
/// window's view or disconnecting its sessions. Returns the new process id.
pub fn open_remote_window(instance: Option<&str>, target: &str) -> Result<u32, String> {
    remote_window_command(&own_exe()?, instance, target)?
        .spawn()
        .map(|child| child.id())
        .map_err(|error| format!("无法打开新的远控窗口：{error}"))
}

/// The normal local start requests administrator control, so elevated
/// foreground applications do not silently disable keyboard and mouse input.
/// Windows handles approval; declining never replaces the running daemon.
pub fn start_user_service(instance: Option<&str>) -> Result<String, String> {
    start_elevated_user_service(instance)
}

/// Starts a portable daemon at sign-in without a UAC prompt or console window.
pub(super) fn start_background_user_service() -> Result<(), String> {
    Command::new(own_exe()?)
        .args(["service", "console"])
        .env_remove(tsremote_core::paths::ENV_INSTANCE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("无法启动便携后台：{e}"))
}

/// Called only by the local administrator-control button. Windows asks for
/// approval before the new process stops/replaces the existing user daemon.
/// Declining the prompt therefore leaves the current connection untouched.
pub fn start_elevated_user_service(instance: Option<&str>) -> Result<String, String> {
    let mut args = Vec::new();
    if let Some(instance) = instance {
        args.extend(["--instance".to_owned(), instance.to_owned()]);
    }
    args.extend(["service", "console", "--restart-elevated"].map(str::to_owned));
    let account =
        tsremote_platform::security::current_token_info().map_err(|error| error.to_string())?;
    args.extend(["--expected-user".to_owned(), account.user_sid]);
    match spawn_elevated(&args).map_err(|e| e.to_string())? {
        ElevationLaunch::Started(_) => {
            Ok("正在启动本机管理员控制。后台重启后请重新连接，已有配对会保留。".to_owned())
        }
        ElevationLaunch::Declined => {
            Err("已取消管理员授权，现有 TS Remote 后台保持运行。".to_owned())
        }
    }
}

fn elevated_result(outcome: ElevatedOutcome, done: &str) -> Result<String, String> {
    match outcome {
        ElevatedOutcome::Exited(0) => Ok(done.to_owned()),
        ElevatedOutcome::Exited(code) => Err(format!(
            "Windows 服务操作失败（退出码 {code}）。请关闭安装目录中的旧窗口后重试，或查看后台日志。"
        )),
        ElevatedOutcome::Declined => {
            Err("已取消 Windows 管理员授权，未安装或更新服务，现有后台保持不变。".to_owned())
        }
    }
}

fn elevated_program(exe: &Path, args: &[&str], done: &str) -> Result<String, String> {
    let _operation = SERVICE_OPERATION
        .try_lock()
        .map_err(|_| "正在安装、更新或启动 Windows 服务，请稍候。".to_owned())?;
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let outcome = run_elevated(exe, &args, ELEVATED_TIMEOUT)
        .map_err(|e| format!("无法完成 Windows 服务操作：{e}"))?;
    elevated_result(outcome, done)
}

fn elevated(args: &[&str], done: &str) -> Result<String, String> {
    elevated_program(&own_exe()?, args, done)
}

/// Starts the registered program, including when it is newer than this window.
pub(super) fn start_installed_service(exe: &Path) -> Result<String, String> {
    elevated_program(exe, &["service", "start"], "Windows 服务已启动。")
}

/// Used only after the user explicitly selects the historical per-user data.
pub(super) fn stop_installed_service(exe: &Path) -> Result<String, String> {
    elevated_program(
        exe,
        &["service", "stop"],
        "Windows 服务已停止，机器配对资料已保留。",
    )
}

/// Installs TS Remote as a Windows service (UAC prompt). With `firewall`,
/// also allows inbound connections from Tailscale addresses.
pub fn install_service(firewall: bool) -> Result<String, String> {
    let mut args = vec!["service", "install"];
    if firewall {
        args.push("--firewall");
    }
    elevated(&args, "TS Remote 已安装，将随 Windows 自动启动。")
}

/// Removes the Windows service (UAC prompt). Pairings are kept.
pub fn uninstall_service() -> Result<String, String> {
    elevated(&["service", "uninstall"], "已移除 TS Remote 服务。")
}

/// Installs the optional signed virtual display driver shipped with a release.
///
/// The driver is machine-wide kernel code, so keep this as an explicit
/// elevated action instead of trying to install it from the desktop agent.
pub(crate) fn install_virtual_display_driver() -> Result<String, String> {
    let exe = own_exe()?;
    let mut candidates = Vec::new();
    if let Some(parent) = exe.parent() {
        candidates.push(parent.join("install-virtual-display.ps1"));
        candidates.push(
            parent
                .join("installer")
                .join("scripts")
                .join("install-virtual-display.ps1"),
        );
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(
            cwd.join("installer")
                .join("scripts")
                .join("install-virtual-display.ps1"),
        );
    }
    let script = candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            "未找到虚拟显示驱动安装脚本，请使用完整安装包中的 installer\\scripts\\install-virtual-display.ps1。"
                .to_owned()
        })?;
    let args = vec![
        "-NoProfile".to_owned(),
        "-ExecutionPolicy".to_owned(),
        "Bypass".to_owned(),
        "-File".to_owned(),
        script.display().to_string(),
    ];
    let powershell = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r#"C:\Windows"#))
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    match run_elevated(&powershell, &args, ELEVATED_TIMEOUT)
        .map_err(|error| format!("无法启动虚拟显示驱动安装：{error}"))?
    {
        ElevatedOutcome::Exited(0) => Ok(
            "虚拟显示驱动已安装。请重新连接远控并在“显示屏”中选择新的显示器。"
                .to_owned(),
        ),
        ElevatedOutcome::Exited(code) => Err(format!(
            "虚拟显示驱动安装失败（退出码 {code}），请查看管理员 PowerShell 输出。"
        )),
        ElevatedOutcome::Declined => Err("已取消管理员授权，未安装虚拟显示驱动。".to_owned()),
    }
}

/// Read-only diagnostics on a worker, exported outside the extracted package.
pub fn export_diagnostics(instance: Option<&str>) -> Result<PathBuf, String> {
    if let Some(instance) = instance {
        tsremote_core::paths::validate_instance_name(instance)
            .map_err(|error| error.to_string())?;
    }
    let directory =
        tsremote_core::AppPaths::resolve_default(tsremote_core::DataScope::User, instance)
            .map_err(|error| error.to_string())?
            .data_dir
            .join("diagnostics");
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("无法创建诊断目录 {}：{error}", directory.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let path = directory.join(format!("report-{stamp}-{}.json", std::process::id()));
    let mut command = Command::new(own_exe()?);
    if let Some(instance) = instance {
        command.args(["--instance", instance]);
    } else {
        command.env_remove(tsremote_core::paths::ENV_INSTANCE);
    }
    let output = command
        .args(["--json", "diagnostics", "--redact", "--output"])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|error| format!("无法运行故障诊断：{error}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "故障诊断失败（{}）：{}",
            output.status,
            reason.trim()
        ));
    }
    if !path.is_file() {
        return Err("诊断命令未生成报告，请查看后台日志。".to_owned());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_window_preserves_the_service_instance_and_literal_device_name() {
        let target = "设备 \"二号\" & $(untrusted)";
        let command =
            remote_window_command(Path::new("TS Remote.exe"), Some("viewer-a"), target).unwrap();
        let args: Vec<_> = command
            .get_args()
            .map(|value| value.to_str().unwrap())
            .collect();
        assert_eq!(args, ["--instance", "viewer-a", "view", "--", target]);
        assert!(
            remote_window_command(Path::new("tsremote.exe"), Some("../other"), target).is_err()
        );
        assert!(remote_window_command(Path::new("tsremote.exe"), None, " ").is_err());
        assert!(remote_window_command(Path::new("tsremote.exe"), None, "bad\0target").is_err());
    }

    #[test]
    fn declining_uac_is_a_chinese_error_instead_of_a_success() {
        let error = elevated_result(ElevatedOutcome::Declined, "已安装").unwrap_err();
        assert!(error.contains("已取消"));
        assert!(error.contains("现有后台保持不变"));
        assert!(elevated_result(ElevatedOutcome::Exited(1), "已安装").is_err());
        assert_eq!(
            elevated_result(ElevatedOutcome::Exited(0), "已安装").unwrap(),
            "已安装"
        );
    }
}
