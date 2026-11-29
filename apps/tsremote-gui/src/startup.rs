//! Automatic preparation for the ordinary window, never for isolated instances
//! or the command line, service and agent entry points.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tsremote_core::{AppPaths, DataScope};
use tsremote_ipc::client::ControlClient;
use tsremote_ipc::control::{Request, Response, StatusInfo};

use tsremote_core::version::{
    MIN_BACKGROUND_VERSION, SERVICE_NAME, VERSION, background_compatible, compare_versions,
};
use tsremote_platform::service::{self, RunState};

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const SERVICE_TIMEOUT: Duration = Duration::from_secs(35);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn serialize_startup() -> Result<tsremote_platform::instance::OperationGuard, String> {
    let sid = tsremote_platform::security::current_user_sid().map_err(|error| error.to_string())?;
    let name = format!(r"Global\tsremote-startup-{sid}");
    // Both ordinary and UAC-approved windows of this account coordinate on
    // one operation. A medium label keeps it accessible after elevation.
    let descriptor = format!("D:P(A;;GA;;;SY)(A;;0x00100001;;;{sid})S:(ML;;NW;;;ME)");
    tsremote_platform::instance::OperationGuard::acquire(
        &name,
        &descriptor,
        Duration::from_secs(225),
    )
    .map_err(|error| error.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DataSource {
    Machine,
    User,
}

fn startup_data_source(
    selected: Option<DataSource>,
    service_state: RunState,
    has_user_history: bool,
) -> DataSource {
    selected.unwrap_or_else(|| {
        if service_state == RunState::NotInstalled && has_user_history {
            DataSource::User
        } else {
            DataSource::Machine
        }
    })
}

#[derive(Serialize, Deserialize)]
struct SavedDataSource {
    source: DataSource,
}

fn source_path() -> Result<PathBuf, String> {
    AppPaths::resolve_default(DataScope::User, None)
        .map(|paths| paths.data_dir.join("data-source.toml"))
        .map_err(|error| error.to_string())
}

pub(crate) fn selected_data_source() -> Result<Option<DataSource>, String> {
    let path = source_path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str::<SavedDataSource>(&text)
            .map(|saved| Some(saved.source))
            .map_err(|error| format!("无法读取数据来源设置 {}：{error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("无法读取数据来源设置 {}：{error}", path.display())),
    }
}

fn save_data_source(source: DataSource) -> Result<(), String> {
    let text = toml::to_string(&SavedDataSource { source }).map_err(|error| error.to_string())?;
    tsremote_core::paths::write_atomic(&source_path()?, text.as_bytes())
        .map_err(|error| error.to_string())
}

pub(crate) fn historical_user_data_exists() -> bool {
    AppPaths::resolve(DataScope::User, None).is_ok_and(|paths| paths.identity_file().is_file())
}

fn running_status() -> Result<Option<StatusInfo>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let client = match ControlClient::connect(
            &tsremote_core::paths::control_pipe_name(None),
            Duration::from_millis(500),
        )
        .await
        {
            Ok(client) => client,
            Err(tsremote_ipc::client::ClientError::ServiceNotRunning(_)) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        match client
            .call(Request::GetStatus, Duration::from_secs(2))
            .await
        {
            Ok(Response::Status(status)) => Ok(Some(*status)),
            Ok(_) => Err("后台未返回有效状态，未更改数据来源。".to_owned()),
            Err(error) => Err(error.to_string()),
        }
    })
}

fn ensure_user_service(require_history: bool) -> Result<Option<String>, String> {
    let paths = AppPaths::resolve(DataScope::User, None).map_err(|error| error.to_string())?;
    if require_history && !paths.identity_file().is_file() {
        return Err(format!(
            "未找到旧用户身份：{}，未切换数据来源。",
            paths.data_dir.display()
        ));
    }
    let registered = service::query(SERVICE_NAME).map_err(|error| error.to_string())?;
    if matches!(
        registered.state,
        RunState::Running | RunState::StartPending | RunState::ContinuePending
    ) {
        let executable = registered_program(
            registered
                .executable
                .as_deref()
                .ok_or_else(|| "无法确认 Windows 服务程序，未切换数据来源。".to_owned())?,
        )?;
        crate::local::stop_installed_service(&executable)?;
    }
    if let Some(status) = running_status()? {
        if status.mode != "console"
            || !tsremote_platform::process::same_file(Path::new(&status.data_dir), &paths.data_dir)
        {
            return Err(format!(
                "当前后台使用 {}，与选择的用户资料 {} 不一致，未覆盖任何资料。",
                status.data_dir,
                paths.data_dir.display()
            ));
        }
        if !background_needs_update(&status.app_version, VERSION, MIN_BACKGROUND_VERSION)? {
            return Ok(Some(format!(
                "正在使用历史用户资料：{}。配对记录独立于程序解压目录。",
                paths.data_dir.display()
            )));
        }
    }
    crate::local::start_elevated_user_service(None)?;
    let deadline = Instant::now() + SERVICE_TIMEOUT;
    loop {
        if let Some(status) = running_status()?
            && status.mode == "console"
            && !background_needs_update(&status.app_version, VERSION, MIN_BACKGROUND_VERSION)?
            && tsremote_platform::process::same_file(Path::new(&status.data_dir), &paths.data_dir)
        {
            return Ok(Some(format!(
                "已恢复历史用户资料：{}；机器资料已保留。",
                paths.data_dir.display()
            )));
        }
        if Instant::now() >= deadline {
            return Err(
                "等待用户后台启动超时。旧资料已保留，请检查管理员授权及后台日志。".to_owned(),
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Explicit local UI action; the caller runs this on a worker because UAC and
/// backend replacement can take time. Neither data store is overwritten.
pub(crate) fn select_data_source(source: DataSource) -> Result<String, String> {
    let _operation = serialize_startup()?;
    let message = match source {
        DataSource::Machine => ensure_machine_service()?,
        DataSource::User => ensure_user_service(true)?,
    };
    save_data_source(source).map_err(|error| format!("已切换后台，但无法记住数据来源：{error}"))?;
    Ok(message.unwrap_or_else(|| match source {
        DataSource::Machine => "已切换到机器服务资料，历史用户资料已保留。".to_owned(),
        DataSource::User => "已切换到历史用户资料，机器服务资料已保留。".to_owned(),
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Skip,
    Install,
    Update,
    Start,
    Wait,
    Keep,
}

fn background_needs_update(installed: &str, current: &str, minimum: &str) -> Result<bool, String> {
    let invalid = |error| format!("无法确认后台兼容性，未替换后台：{error}");
    if compare_versions(current, minimum).map_err(invalid)? == Ordering::Less {
        return Err("当前程序低于最低兼容后台版本，未替换后台。".to_owned());
    }
    background_compatible(installed, minimum)
        .map(|compatible| !compatible)
        .map_err(invalid)
}

/// Unknown versions fail closed: an old package must never replace a newer
/// installed service merely because its version could not be read.
fn decide(
    instance: Option<&str>,
    state: RunState,
    installed: Option<&str>,
    current: &str,
    minimum: &str,
) -> Result<Action, String> {
    if instance.is_some() {
        return Ok(Action::Skip);
    }
    if state == RunState::NotInstalled {
        return Ok(Action::Install);
    }
    let installed =
        installed.ok_or_else(|| "无法确认已安装服务的版本，本次未替换服务。".to_owned())?;
    if background_needs_update(installed, current, minimum)? {
        return Ok(Action::Update);
    }
    Ok(match state {
        RunState::Running => Action::Keep,
        RunState::StartPending | RunState::ContinuePending => Action::Wait,
        _ => Action::Start,
    })
}

fn registered_program(command_line: &Path) -> Result<PathBuf, String> {
    let text = command_line.to_string_lossy();
    let text = text.trim();
    let program = if let Some(rest) = text.strip_prefix('"') {
        rest.split_once('"').map(|(program, _)| program)
    } else {
        text.to_ascii_lowercase()
            .find(".exe")
            .map(|end| &text[..end + 4])
    };
    let program = program
        .map(PathBuf::from)
        .ok_or_else(|| "无法读取已安装服务的程序路径，本次未替换服务。".to_owned())?;
    if !program.is_absolute() {
        return Err("已安装服务的程序路径无效，本次未替换服务。".to_owned());
    }
    Ok(program)
}

fn executable_version(executable: &Path) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("无法检查已安装服务的版本：{e}"))?;
    let output = runtime.block_on(async {
        let mut command = tokio::process::Command::new(executable);
        command
            .arg("--version")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        tokio::time::timeout(VERSION_TIMEOUT, command.output())
            .await
            .map_err(|_| "检查已安装服务的版本超时，本次未替换服务。".to_owned())?
            .map_err(|e| format!("无法运行已安装服务的版本检查，本次未替换服务：{e}"))
    })?;
    if !output.status.success() {
        return Err("已安装服务的版本检查失败，本次未替换服务。".to_owned());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text
        .trim()
        .strip_prefix("tsremote ")
        .ok_or_else(|| "已安装服务未返回可识别的 TS Remote 版本，本次未替换服务。".to_owned())?;
    compare_versions(version, version)
        .map_err(|error| format!("无法确认已安装服务的版本，未替换服务：{error}"))?;
    Ok(version.to_owned())
}

fn wait_until_running() -> Result<(), String> {
    let deadline = Instant::now() + SERVICE_TIMEOUT;
    loop {
        let status =
            service::query(SERVICE_NAME).map_err(|e| format!("无法检查 Windows 服务状态：{e}"))?;
        match status.state {
            RunState::Running => return Ok(()),
            RunState::NotInstalled | RunState::Stopped => {
                return Err("Windows 服务尚未启动，请检查后台日志后重试。".to_owned());
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err("等待 Windows 服务启动超时，请稍后重新打开窗口。".to_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Runs on the GUI startup worker. UAC approval happens before the installer
/// changes the existing service or asks an old user-mode daemon to stop.
pub(super) fn ensure_service(instance: Option<&str>) -> Result<Option<String>, String> {
    if instance.is_some() {
        return Ok(None);
    }
    // Recheck status only after acquiring the cross-process operation lock.
    // Otherwise two double-clicks can both decide to install/restart a daemon.
    let _operation = serialize_startup()?;
    let selected = selected_data_source()?;
    let has_user_history = historical_user_data_exists();
    let registered = service::query(SERVICE_NAME).map_err(|error| error.to_string())?;
    if startup_data_source(selected, registered.state, has_user_history) == DataSource::User {
        let message = ensure_user_service(selected.is_none())?;
        if selected.is_none() {
            save_data_source(DataSource::User)?;
        }
        return Ok(message);
    }
    let result = ensure_machine_service()?;
    if selected.is_none() && has_user_history {
        return Ok(Some(format!(
            "{}检测到历史用户配对资料；当前继续使用机器服务资料，可在设置中切换恢复。",
            result.map(|text| format!("{text}\n")).unwrap_or_default()
        )));
    }
    Ok(result)
}

/// Automatic sign-in never installs, upgrades or elevates a background.
pub(super) fn ensure_background() -> Result<Option<String>, String> {
    let _operation = serialize_startup()?;
    if let Some(status) = running_status()? {
        if background_needs_update(&status.app_version, VERSION, MIN_BACKGROUND_VERSION)? {
            return Err("后台版本需要更新，请从托盘打开窗口后更新后台。".to_owned());
        }
        return Ok(None);
    }
    let registered = service::query(SERVICE_NAME).map_err(|e| e.to_string())?;
    if registered.state != RunState::NotInstalled {
        return wait_until_running().map(|()| None);
    }
    crate::local::start_background_user_service()?;
    let deadline = Instant::now() + SERVICE_TIMEOUT;
    loop {
        if let Some(status) = running_status()?
            && status.mode == "console"
            && !background_needs_update(&status.app_version, VERSION, MIN_BACKGROUND_VERSION)?
        {
            return Ok(Some(
                "已在后台启动普通权限控制。需要完整控制时请打开窗口启用管理员控制。".to_owned(),
            ));
        }
        if Instant::now() >= deadline {
            return Err("等待便携后台启动超时，请从托盘打开窗口后重试。".to_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn ensure_machine_service() -> Result<Option<String>, String> {
    let status = service::query(SERVICE_NAME)
        .map_err(|e| format!("无法检查 TS Remote 的 Windows 服务：{e}"))?;
    let executable = if status.state == RunState::NotInstalled {
        None
    } else {
        Some(registered_program(
            status
                .executable
                .as_deref()
                .ok_or_else(|| "无法读取已安装服务的程序路径，本次未替换服务。".to_owned())?,
        )?)
    };
    let version = executable.as_deref().map(executable_version).transpose()?;
    let action = decide(
        None,
        status.state,
        version.as_deref(),
        VERSION,
        MIN_BACKGROUND_VERSION,
    )?;
    let notice = match action {
        Action::Install => Some(crate::local::install_service(true)?),
        Action::Update => {
            crate::local::install_service(true)?;
            Some(format!(
                "Windows 服务已自动更新为 v{VERSION}，并随 Windows 启动。"
            ))
        }
        Action::Start => Some(crate::local::start_installed_service(
            executable
                .as_deref()
                .expect("installed service has an executable"),
        )?),
        Action::Keep | Action::Wait | Action::Skip => None,
    };
    wait_until_running()?;
    Ok(notice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_preserve_the_selected_pairing_database_even_if_a_service_appears() {
        for state in [RunState::NotInstalled, RunState::Stopped, RunState::Running] {
            for has_history in [false, true] {
                for source in [DataSource::User, DataSource::Machine] {
                    assert_eq!(
                        startup_data_source(Some(source), state, has_history),
                        source
                    );
                }
            }
        }
    }

    #[test]
    fn first_upgrade_keeps_user_pairings_when_no_machine_service_was_installed() {
        assert_eq!(
            startup_data_source(None, RunState::NotInstalled, true),
            DataSource::User
        );
        assert_eq!(
            startup_data_source(None, RunState::NotInstalled, false),
            DataSource::Machine
        );
        for state in [RunState::Stopped, RunState::Running] {
            assert_eq!(startup_data_source(None, state, true), DataSource::Machine);
        }
    }

    #[test]
    fn a_default_window_installs_a_missing_service() {
        assert_eq!(
            decide(None, RunState::NotInstalled, None, "0.2.4", "0.2.4").unwrap(),
            Action::Install
        );
    }

    #[test]
    fn data_source_choice_round_trips_without_recording_any_key_material() {
        for source in [DataSource::Machine, DataSource::User] {
            let text = toml::to_string(&SavedDataSource { source }).unwrap();
            let saved: SavedDataSource = toml::from_str(&text).unwrap();
            assert_eq!(saved.source, source);
            assert!(!text.contains("identity"));
            assert!(!text.contains("secret"));
        }
    }

    #[test]
    fn older_services_are_updated_but_same_and_newer_services_are_kept() {
        assert_eq!(
            decide(None, RunState::Running, Some("0.2.3"), "0.2.4", "0.2.4").unwrap(),
            Action::Update
        );
        for installed in ["0.2.4", "0.2.10", "1.0.0"] {
            assert_eq!(
                decide(None, RunState::Running, Some(installed), "0.2.4", "0.2.4").unwrap(),
                Action::Keep
            );
            assert_eq!(
                decide(None, RunState::Stopped, Some(installed), "0.2.4", "0.2.4").unwrap(),
                Action::Start
            );
        }
    }

    #[test]
    fn isolated_instances_skip_installation_and_version_checks() {
        for state in [RunState::NotInstalled, RunState::Stopped, RunState::Running] {
            assert_eq!(
                decide(Some("qa"), state, None, "invalid", "invalid").unwrap(),
                Action::Skip
            );
        }
        assert_eq!(ensure_service(Some("qa")).unwrap(), None);
    }

    #[test]
    fn unreadable_versions_never_trigger_replacement() {
        assert!(decide(None, RunState::Running, None, "0.2.4", "0.2.4").is_err());
        assert!(decide(None, RunState::Running, Some("unknown"), "0.2.4", "0.2.4").is_err());
        assert!(background_needs_update("unknown", "0.2.8", "0.2.7").is_err());
        assert!(background_needs_update("0.2.6", "0.2.6", "0.2.7").is_err());
    }

    #[test]
    fn presentation_only_upgrades_reuse_compatible_machine_and_user_backgrounds() {
        assert_eq!(
            decide(None, RunState::Running, Some("0.2.7"), "0.2.8", "0.2.7").unwrap(),
            Action::Keep
        );
        assert_eq!(
            decide(None, RunState::Stopped, Some("0.2.7"), "0.2.8", "0.2.7").unwrap(),
            Action::Start
        );
        assert_eq!(
            decide(None, RunState::Running, Some("0.2.6"), "0.2.8", "0.2.7").unwrap(),
            Action::Update
        );
        assert!(!background_needs_update("0.2.7", "0.2.8", "0.2.7").unwrap());
        assert!(!background_needs_update("0.2.9", "0.2.8", "0.2.7").unwrap());
        assert!(background_needs_update("0.2.6", "0.2.8", "0.2.7").unwrap());
    }

    #[test]
    fn display_protocol_upgrade_replaces_the_previous_background() {
        assert!(background_needs_update("0.2.9", VERSION, MIN_BACKGROUND_VERSION,).unwrap());
        for state in [RunState::Running, RunState::Stopped] {
            assert_eq!(
                decide(None, state, Some("0.2.9"), VERSION, MIN_BACKGROUND_VERSION).unwrap(),
                Action::Update,
            );
        }
        assert!(!background_needs_update(VERSION, VERSION, MIN_BACKGROUND_VERSION,).unwrap());
        assert!(!background_needs_update("99.0.0", VERSION, MIN_BACKGROUND_VERSION,).unwrap());
    }

    #[test]
    fn release_and_prerelease_order_prevents_downgrades() {
        assert_eq!(
            compare_versions("0.2.4", "0.2.4-beta.1").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.2.4-beta.10", "0.2.4-beta.2").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.2.4+build.2", "0.2.4").unwrap(),
            Ordering::Equal
        );
    }

    #[test]
    fn scm_command_lines_keep_the_whole_executable_path() {
        assert_eq!(
            registered_program(Path::new(
                r#""C:\Program Files\TS Remote\tsremote.exe" service run"#
            ))
            .unwrap(),
            PathBuf::from(r"C:\Program Files\TS Remote\tsremote.exe")
        );
        assert_eq!(
            registered_program(Path::new(r"C:\TSRemote\tsremote.exe service run")).unwrap(),
            PathBuf::from(r"C:\TSRemote\tsremote.exe")
        );
        assert!(registered_program(Path::new("tsremote.exe service run")).is_err());
    }
}
