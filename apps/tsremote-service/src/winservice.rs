//! Running the daemon under the Windows service control manager.

use std::ffi::OsString;
use std::time::Duration;

use tokio::sync::mpsc;
use tsremote_core::logging::{self, LogOptions};
use tsremote_core::version::SERVICE_NAME;
use tsremote_core::{AppPaths, Config, DataScope};
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::{define_windows_service, service_dispatcher};

use crate::daemon::{Daemon, DaemonOptions, RunMode, prepare_machine_data_dir};

/// Win32 error reported when the process was not started by the service
/// control manager.
pub const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

/// Service-specific exit code for "the daemon could not start".
const EXIT_START_FAILED: u32 = 1;

define_windows_service!(ffi_service_main, service_main);

/// Hands the process over to the service control manager. Blocks until the
/// service has stopped. Fails immediately when the process was started from
/// a command line instead.
pub fn run_dispatcher() -> windows_service::Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
}

/// Runs as the Windows service (`tsremote service run`) and explains the
/// failure when the process was not started by Windows.
pub fn run_as_service() -> anyhow::Result<()> {
    match run_dispatcher() {
        Ok(()) => Ok(()),
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) =>
        {
            Err(anyhow::anyhow!(
                "`tsremote service run` is the entry point of the TS Remote Windows service; \
                 Windows starts it, not a person.\n  \
                 - install and start the service:  tsremote service install   (elevated prompt)\n  \
                 - run it without installing:      tsremote service console"
            ))
        }
        Err(e) => Err(anyhow::anyhow!("the service dispatcher failed: {e:?}")),
    }
}

enum Control {
    Stop,
    SessionChange,
}

fn report(
    handle: &ServiceStatusHandle,
    state: ServiceState,
    exit: ServiceExitCode,
    wait: Duration,
) {
    let controls_accepted = match state {
        ServiceState::Running => {
            ServiceControlAccept::STOP
                | ServiceControlAccept::SHUTDOWN
                | ServiceControlAccept::SESSION_CHANGE
        }
        _ => ServiceControlAccept::empty(),
    };
    let checkpoint = u32::from(matches!(
        state,
        ServiceState::StartPending | ServiceState::StopPending
    ));
    let _ = handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted,
        exit_code: exit,
        checkpoint,
        wait_hint: wait,
        process_id: None,
    });
}

fn service_main(_arguments: Vec<OsString>) {
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = control_tx.send(Control::Stop);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::SessionChange(_) => {
            let _ = control_tx.send(Control::SessionChange);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(SERVICE_NAME, handler) else {
        return;
    };
    report(
        &handle,
        ServiceState::StartPending,
        ServiceExitCode::NO_ERROR,
        Duration::from_secs(30),
    );

    let exit = match run(&handle, control_rx) {
        Ok(()) => ServiceExitCode::NO_ERROR,
        Err(reason) => {
            tracing::error!(%reason, "the service could not run");
            ServiceExitCode::ServiceSpecific(EXIT_START_FAILED)
        }
    };
    report(&handle, ServiceState::Stopped, exit, Duration::ZERO);
}

fn run(
    handle: &ServiceStatusHandle,
    mut controls: mpsc::UnboundedReceiver<Control>,
) -> Result<(), String> {
    let paths = AppPaths::resolve(DataScope::Machine, None).map_err(|e| e.to_string())?;
    // The directory is checked before anything in it is read or written.
    prepare_machine_data_dir(&paths).map_err(|e| e.to_string())?;

    let loaded = Config::load(&paths.config_file());
    let level = loaded
        .as_ref()
        .map(|c| c.logging.level.clone())
        .unwrap_or_else(|_| "info".into());
    let max_files = loaded
        .as_ref()
        .map(|c| c.logging.max_files as usize)
        .unwrap_or(14);
    let log_dir = paths.log_dir();
    let _log_guard = logging::init(&LogOptions {
        level: &level,
        directory: Some(&log_dir),
        file_prefix: "service",
        max_files,
        console: false,
    })
    .map_err(|e| e.to_string())?;
    let config = loaded.map_err(|e| {
        tracing::error!(error = %e, "invalid configuration");
        e.to_string()
    })?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("tsremote-service")
        .build()
        .map_err(|e| e.to_string())?;

    runtime.block_on(async {
        let daemon = Daemon::start(DaemonOptions::new(RunMode::Service, paths, config))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "start-up failed");
                e.to_string()
            })?;
        report(
            handle,
            ServiceState::Running,
            ServiceExitCode::NO_ERROR,
            Duration::ZERO,
        );

        while let Some(control) = controls.recv().await {
            match control {
                Control::Stop => break,
                Control::SessionChange => daemon.notify_session_change(),
            }
        }
        report(
            handle,
            ServiceState::StopPending,
            ServiceExitCode::NO_ERROR,
            Duration::from_secs(15),
        );
        daemon.shutdown().await;
        Ok(())
    })
}
