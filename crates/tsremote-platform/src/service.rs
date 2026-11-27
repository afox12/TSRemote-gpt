//! Managing the Windows service through the Service Control Manager.
//!
//! Installing, removing, starting and stopping a service needs administrator
//! rights; querying its state does not. Operations that fail for lack of
//! rights report [`PlatformError::AccessDenied`] so that callers can tell the
//! user to use an elevated prompt.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl, ServiceExitCode,
    ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState,
    ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use crate::error::{PlatformError, Result};

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SERVICE_ALREADY_RUNNING: i32 = 1056;
const ERROR_SERVICE_DOES_NOT_EXIST: i32 = 1060;
const ERROR_SERVICE_NOT_ACTIVE: i32 = 1062;
const ERROR_SERVICE_MARKED_FOR_DELETE: i32 = 1072;
const ERROR_SERVICE_EXISTS: i32 = 1073;

/// Everything needed to register the service.
#[derive(Debug, Clone)]
pub struct ServiceSpec {
    pub name: String,
    pub display_name: String,
    pub description: String,
    /// Absolute path of the service executable.
    pub executable: PathBuf,
    /// Arguments passed to the executable when the SCM starts it.
    pub arguments: Vec<String>,
}

/// State of a service as seen by the SCM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    NotInstalled,
    Stopped,
    StartPending,
    StopPending,
    Running,
    ContinuePending,
    PausePending,
    Paused,
}

impl RunState {
    pub fn name(self) -> &'static str {
        match self {
            RunState::NotInstalled => "not installed",
            RunState::Stopped => "stopped",
            RunState::StartPending => "starting",
            RunState::StopPending => "stopping",
            RunState::Running => "running",
            RunState::ContinuePending => "resuming",
            RunState::PausePending => "pausing",
            RunState::Paused => "paused",
        }
    }
}

impl From<ServiceState> for RunState {
    fn from(state: ServiceState) -> Self {
        match state {
            ServiceState::Stopped => RunState::Stopped,
            ServiceState::StartPending => RunState::StartPending,
            ServiceState::StopPending => RunState::StopPending,
            ServiceState::Running => RunState::Running,
            ServiceState::ContinuePending => RunState::ContinuePending,
            ServiceState::PausePending => RunState::PausePending,
            ServiceState::Paused => RunState::Paused,
        }
    }
}

/// Result of [`query`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatusInfo {
    pub state: RunState,
    pub process_id: Option<u32>,
    /// Exit code of the last run, when the service is stopped.
    pub exit_code: Option<u32>,
    /// Executable registered with the SCM, when readable.
    pub executable: Option<PathBuf>,
    /// Whether the service starts with Windows.
    pub auto_start: Option<bool>,
}

impl ServiceStatusInfo {
    fn not_installed() -> Self {
        Self {
            state: RunState::NotInstalled,
            process_id: None,
            exit_code: None,
            executable: None,
            auto_start: None,
        }
    }
}

fn os_code(error: &windows_service::Error) -> Option<i32> {
    match error {
        windows_service::Error::Winapi(io) => io.raw_os_error(),
        _ => None,
    }
}

fn map_error(action: &str, name: &str, error: windows_service::Error) -> PlatformError {
    match os_code(&error) {
        Some(ERROR_ACCESS_DENIED) => PlatformError::AccessDenied(format!(
            "{action} the service {name} requires administrator rights; \
             run the command from an elevated (Run as administrator) prompt"
        )),
        Some(ERROR_SERVICE_DOES_NOT_EXIST) => PlatformError::ServiceNotInstalled(name.to_owned()),
        Some(ERROR_SERVICE_MARKED_FOR_DELETE) => PlatformError::Service(format!(
            "the service {name} is marked for deletion; close the Services console and any \
             program holding it open, then try again"
        )),
        Some(code) => PlatformError::Service(format!(
            "{action} the service {name} failed: {} (Win32 error {code})",
            std::io::Error::from_raw_os_error(code)
        )),
        None => PlatformError::Service(format!("{action} the service {name} failed: {error:?}")),
    }
}

fn manager(access: ServiceManagerAccess, action: &str, name: &str) -> Result<ServiceManager> {
    ServiceManager::local_computer(None::<&str>, access).map_err(|e| map_error(action, name, e))
}

/// Restart the service after a crash: twice after five seconds, afterwards
/// every thirty seconds; the failure counter resets after one day.
fn recovery_actions() -> ServiceFailureActions {
    let restart = |secs| ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: Duration::from_secs(secs),
    };
    ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 60 * 60)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart(5), restart(5), restart(30)]),
    }
}

fn service_info(spec: &ServiceSpec) -> Result<ServiceInfo> {
    if !spec.executable.is_absolute() {
        return Err(PlatformError::InvalidArgument(format!(
            "{} is not an absolute path",
            spec.executable.display()
        )));
    }
    if !spec.executable.is_file() {
        return Err(PlatformError::InvalidArgument(format!(
            "{} does not exist",
            spec.executable.display()
        )));
    }
    Ok(ServiceInfo {
        name: OsString::from(&spec.name),
        display_name: OsString::from(&spec.display_name),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: spec.executable.clone(),
        launch_arguments: spec.arguments.iter().map(OsString::from).collect(),
        dependencies: Vec::new(),
        // LocalSystem: required to start the desktop agent in a user session.
        account_name: None,
        account_password: None,
    })
}

/// What [`install`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed,
    /// The service existed; its configuration was updated.
    Updated,
}

/// Registers the service (or updates an existing registration), sets its
/// description and configures automatic restart after failures.
pub fn install(spec: &ServiceSpec) -> Result<InstallOutcome> {
    let info = service_info(spec)?;
    let name = spec.name.as_str();
    let scm = manager(
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
        "installing",
        name,
    )?;
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::QUERY_CONFIG
        | ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::START;
    let (service, outcome) = match scm.create_service(&info, access) {
        Ok(service) => (service, InstallOutcome::Installed),
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_EXISTS) => {
            let service = scm
                .open_service(name, access)
                .map_err(|e| map_error("updating", name, e))?;
            service
                .change_config(&info)
                .map_err(|e| map_error("updating", name, e))?;
            (service, InstallOutcome::Updated)
        }
        Err(e) => return Err(map_error("installing", name, e)),
    };
    service
        .set_description(&spec.description)
        .map_err(|e| map_error("configuring", name, e))?;
    service
        .update_failure_actions(recovery_actions())
        .map_err(|e| map_error("configuring", name, e))?;
    // Also restart when the process exits with an error without crashing.
    service
        .set_failure_actions_on_non_crash_failures(true)
        .map_err(|e| map_error("configuring", name, e))?;
    Ok(outcome)
}

/// Reads the state of the service. Works without administrator rights.
pub fn query(name: &str) -> Result<ServiceStatusInfo> {
    let scm = manager(ServiceManagerAccess::CONNECT, "querying", name)?;
    let service = match scm.open_service(
        name,
        ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
    ) {
        Ok(service) => service,
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_DOES_NOT_EXIST) => {
            return Ok(ServiceStatusInfo::not_installed());
        }
        Err(e) => return Err(map_error("querying", name, e)),
    };
    let status = service
        .query_status()
        .map_err(|e| map_error("querying", name, e))?;
    let config = service.query_config().ok();
    let state = RunState::from(status.current_state);
    Ok(ServiceStatusInfo {
        state,
        process_id: status.process_id.filter(|pid| *pid != 0),
        exit_code: match (state, status.exit_code) {
            (RunState::Stopped, ServiceExitCode::Win32(code)) => Some(code),
            (RunState::Stopped, ServiceExitCode::ServiceSpecific(code)) => Some(code),
            _ => None,
        },
        executable: config.as_ref().map(|c| c.executable_path.clone()),
        auto_start: config.map(|c| c.start_type == ServiceStartType::AutoStart),
    })
}

fn wait_for(name: &str, wanted: RunState, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let state = query(name)?.state;
        if state == wanted {
            return Ok(());
        }
        // A service that falls back to "stopped" while it should be starting
        // has failed; waiting longer will not help.
        if wanted == RunState::Running && state == RunState::Stopped {
            let code = query(name)?.exit_code;
            return Err(PlatformError::Service(format!(
                "the service {name} stopped while starting (exit code {code:?}); see its log"
            )));
        }
        if Instant::now() >= deadline {
            return Err(PlatformError::Timeout(format!(
                "the service {name} is still {} after {} s",
                state.name(),
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Starts the service and waits until it runs. Starting a running service
/// succeeds.
pub fn start(name: &str, timeout: Duration) -> Result<()> {
    let scm = manager(ServiceManagerAccess::CONNECT, "starting", name)?;
    let service = scm
        .open_service(name, ServiceAccess::START | ServiceAccess::QUERY_STATUS)
        .map_err(|e| map_error("starting", name, e))?;
    match service.start::<OsString>(&[]) {
        Ok(()) => {}
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_ALREADY_RUNNING) => {}
        Err(e) => return Err(map_error("starting", name, e)),
    }
    wait_for(name, RunState::Running, timeout)
}

/// Stops the service and waits until it has stopped. Stopping a stopped
/// service succeeds.
pub fn stop(name: &str, timeout: Duration) -> Result<()> {
    let scm = manager(ServiceManagerAccess::CONNECT, "stopping", name)?;
    let service = scm
        .open_service(name, ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)
        .map_err(|e| map_error("stopping", name, e))?;
    match service.stop() {
        Ok(_) => {}
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_NOT_ACTIVE) => {}
        Err(e) => return Err(map_error("stopping", name, e)),
    }
    wait_for(name, RunState::Stopped, timeout)
}

/// Stops (if necessary) and removes the service. Removing a service that is
/// not installed reports [`PlatformError::ServiceNotInstalled`].
pub fn uninstall(name: &str, stop_timeout: Duration) -> Result<()> {
    let scm = manager(ServiceManagerAccess::CONNECT, "removing", name)?;
    let service = scm
        .open_service(
            name,
            ServiceAccess::DELETE | ServiceAccess::STOP | ServiceAccess::QUERY_STATUS,
        )
        .map_err(|e| map_error("removing", name, e))?;
    let status = service
        .query_status()
        .map_err(|e| map_error("removing", name, e))?;
    if status.current_state != ServiceState::Stopped {
        match service.stop() {
            Ok(_) => {}
            Err(e) if os_code(&e) == Some(ERROR_SERVICE_NOT_ACTIVE) => {}
            Err(e) => return Err(map_error("stopping", name, e)),
        }
        wait_for(name, RunState::Stopped, stop_timeout)?;
    }
    service
        .delete()
        .map_err(|e| map_error("removing", name, e))?;
    Ok(())
}

/// Whether `registered` (as stored by the SCM) refers to `expected`.
pub fn is_registered_executable(registered: &Path, expected: &Path) -> bool {
    crate::process::same_file(registered, expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::is_elevated;

    const MISSING: &str = "TSRemoteTestServiceThatDoesNotExist";

    #[test]
    fn missing_service_is_reported_as_not_installed() {
        let info = query(MISSING).unwrap();
        assert_eq!(info, ServiceStatusInfo::not_installed());
        assert_eq!(info.state.name(), "not installed");
    }

    #[test]
    fn an_existing_system_service_can_be_queried_without_elevation() {
        // The RPC endpoint mapper exists and runs on every Windows system.
        let info = query("RpcEptMapper").unwrap();
        assert_eq!(info.state, RunState::Running);
        assert!(info.process_id.is_some());
        assert_eq!(info.exit_code, None);
    }

    #[test]
    fn controlling_a_missing_service_fails_cleanly() {
        for result in [
            start(MISSING, Duration::from_secs(1)),
            stop(MISSING, Duration::from_secs(1)),
            uninstall(MISSING, Duration::from_secs(1)),
        ] {
            assert!(
                matches!(result, Err(PlatformError::ServiceNotInstalled(_))),
                "{result:?}"
            );
        }
    }

    #[test]
    fn spec_validation() {
        let mut spec = ServiceSpec {
            name: MISSING.into(),
            display_name: "x".into(),
            description: "x".into(),
            executable: PathBuf::from("relative.exe"),
            arguments: vec![],
        };
        assert!(matches!(
            install(&spec),
            Err(PlatformError::InvalidArgument(_))
        ));
        spec.executable = std::env::temp_dir().join("tsremote-no-such-service.exe");
        assert!(matches!(
            install(&spec),
            Err(PlatformError::InvalidArgument(_))
        ));
    }

    #[test]
    fn installing_without_elevation_is_refused_with_a_clear_message() {
        if is_elevated() {
            // An elevated run would really register a service; the installer
            // scripts cover that path instead.
            return;
        }
        let spec = ServiceSpec {
            name: MISSING.into(),
            display_name: "TS Remote test".into(),
            description: "must never be installed".into(),
            executable: std::env::current_exe().unwrap(),
            arguments: vec![],
        };
        match install(&spec) {
            Err(PlatformError::AccessDenied(message)) => {
                assert!(message.contains("administrator"), "{message}");
            }
            other => panic!("expected AccessDenied, got {other:?}"),
        }
        assert_eq!(query(MISSING).unwrap().state, RunState::NotInstalled);
    }

    #[test]
    fn recovery_restarts_the_service() {
        let actions = recovery_actions().actions.unwrap();
        assert_eq!(actions.len(), 3);
        assert!(
            actions
                .iter()
                .all(|a| a.action_type == ServiceActionType::Restart)
        );
    }
}
