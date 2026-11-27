//! `tsremote-agent.exe` - the TS Remote desktop agent.
//!
//! The agent runs in the interactive session of the logged-on user, with
//! that user's rights. It is started by the TS Remote service (which lives in
//! the isolated session 0 and cannot reach any desktop) and talks to it over
//! a named pipe.
//!
//! In V0.1 the agent proves the architecture: it connects, identifies itself,
//! reports the desktop it can see and stays in sync with the service. Screen
//! capture, input injection, audio and clipboard are added to this process
//! in later versions.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use clap::Parser;
use tokio::net::windows::named_pipe::NamedPipeClient;
use tsremote_core::logging::{self, LogOptions};
use tsremote_core::paths::{agent_pipe_name, instance_from_env};
use tsremote_core::version::exe;
use tsremote_core::{AppPaths, DataScope};
use tsremote_ipc::IPC_VERSION;
use tsremote_ipc::agent::{AgentMessage, ServiceMessage};
use tsremote_ipc::codec::{CodecError, MessageReader, MessageWriter};
use tsremote_ipc::control::DesktopView;
use tsremote_platform::display::desktop_info;
use tsremote_platform::pipe::{self, ConnectError, server_process_id};
use tsremote_platform::process::{
    current_process_id, current_session_id, process_image_path, process_session_id, same_file,
};

/// How long the agent waits for the service's pipe to appear.
const CONNECT_WINDOW: Duration = Duration::from_secs(15);
/// How often the desktop geometry is compared with the last report.
const DESKTOP_POLL: Duration = Duration::from_secs(2);
/// The agent exits when the service is silent for this long.
const SERVICE_SILENCE_LIMIT: Duration = Duration::from_secs(30);

/// Exit code used when the service refuses the agent.
const EXIT_REJECTED: u8 = 2;

#[derive(Parser)]
#[command(
    name = "tsremote-agent",
    version,
    about = "TS Remote desktop agent (started by the service)"
)]
struct Args {
    /// Instance of the service to attach to.
    #[arg(long)]
    instance: Option<String>,
    /// Directory for the agent's log (set by a console-mode service).
    #[arg(long)]
    log_dir: Option<PathBuf>,
    /// Process id of the console-mode service that started this agent.
    #[arg(long)]
    server_pid: Option<u32>,
}

fn desktop_view() -> DesktopView {
    let info = desktop_info();
    DesktopView {
        primary_width: info.primary_width,
        primary_height: info.primary_height,
        virtual_width: info.virtual_width,
        virtual_height: info.virtual_height,
        monitor_count: info.monitor_count,
        remote_session: info.remote_session,
    }
}

/// Makes sure the process at the other end of the pipe really is the
/// TS Remote service and not a program that merely created a pipe with the
/// same name.
fn verify_server(pipe: &NamedPipeClient, expected_pid: Option<u32>) -> anyhow::Result<()> {
    let pid = server_process_id(pipe).context("cannot determine the pipe server")?;
    match expected_pid {
        Some(expected) => {
            ensure!(
                pid == expected,
                "the pipe is served by process {pid}, expected {expected}"
            );
        }
        None => {
            // The installed service runs in session 0, where ordinary users
            // cannot start processes.
            let session = process_session_id(pid).context("cannot inspect the pipe server")?;
            ensure!(
                session == 0,
                "the pipe server does not run as a Windows service"
            );
        }
    }
    let image = process_image_path(pid).context("cannot inspect the pipe server")?;
    let service_exe = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.join(exe::SERVICE)))
        .context("cannot locate the service executable")?;
    ensure!(
        same_file(&image, &service_exe),
        "the pipe is served by {}, not by {}",
        image.display(),
        service_exe.display()
    );
    Ok(())
}

async fn connect(name: &str) -> anyhow::Result<NamedPipeClient> {
    let deadline = Instant::now() + CONNECT_WINDOW;
    loop {
        match pipe::connect(name, Duration::from_secs(2)).await {
            Ok(pipe) => return Ok(pipe),
            Err(ConnectError::NotFound(_) | ConnectError::Busy(_)) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(e) => return Err(e).context("cannot connect to the TS Remote service"),
        }
    }
}

async fn run(args: Args, instance: Option<String>) -> anyhow::Result<ExitCode> {
    let pipe_name = agent_pipe_name(instance.as_deref());
    let pipe = connect(&pipe_name).await?;
    verify_server(&pipe, args.server_pid)?;

    let (read, write) = tokio::io::split(pipe);
    let mut reader = MessageReader::new(read);
    let mut writer = MessageWriter::new(write);

    let mut desktop = desktop_view();
    writer
        .write(&AgentMessage::Hello {
            ipc_version: IPC_VERSION,
            app_version: tsremote_core::version::VERSION.to_owned(),
            process_id: current_process_id(),
            windows_session: current_session_id()
                .context("cannot determine the Windows session")?,
            desktop,
        })
        .await
        .context("cannot greet the service")?;

    match tokio::time::timeout(Duration::from_secs(10), reader.read::<ServiceMessage>()).await {
        Ok(Ok(ServiceMessage::Welcome {
            app_version,
            device_name,
            ..
        })) => {
            tracing::info!(service_version = %app_version, device = %device_name, ?desktop, "attached to the service");
        }
        Ok(Ok(ServiceMessage::Rejected { reason })) => {
            tracing::error!(%reason, "the service refused this agent");
            return Ok(ExitCode::from(EXIT_REJECTED));
        }
        Ok(Ok(other)) => bail!("unexpected answer from the service: {other:?}"),
        Ok(Err(e)) => bail!("the service closed the connection: {e}"),
        Err(_) => bail!("the service did not answer"),
    }

    let mut poll = tokio::time::interval(DESKTOP_POLL);
    let mut last_message = Instant::now();
    loop {
        tokio::select! {
            message = reader.read::<ServiceMessage>() => {
                last_message = Instant::now();
                match message {
                    Ok(ServiceMessage::Ping { nonce }) => {
                        writer.write(&AgentMessage::Pong { nonce }).await.context("cannot answer the service")?;
                    }
                    Ok(ServiceMessage::State { active_sessions, peers }) => {
                        tracing::info!(active_sessions, ?peers, "service activity changed");
                    }
                    Ok(ServiceMessage::Shutdown { reason }) => {
                        tracing::info!(%reason, "the service asked the agent to exit");
                        return Ok(ExitCode::SUCCESS);
                    }
                    Ok(other) => tracing::warn!(?other, "unexpected message from the service"),
                    Err(CodecError::Closed) => {
                        tracing::info!("the service went away; exiting");
                        return Ok(ExitCode::SUCCESS);
                    }
                    Err(e) => bail!("lost the connection to the service: {e}"),
                }
            }
            _ = poll.tick() => {
                if last_message.elapsed() > SERVICE_SILENCE_LIMIT {
                    bail!("the service stopped responding");
                }
                let current = desktop_view();
                if current != desktop {
                    desktop = current;
                    tracing::info!(?desktop, "desktop changed");
                    writer
                        .write(&AgentMessage::DesktopChanged { desktop })
                        .await
                        .context("cannot report the desktop change")?;
                }
            }
        }
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    let instance = match args
        .instance
        .clone()
        .map(Ok)
        .or_else(|| instance_from_env().transpose())
    {
        Some(Ok(instance)) => Some(instance),
        Some(Err(e)) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
        None => None,
    };
    let log_dir = args.log_dir.clone().or_else(|| {
        AppPaths::resolve(DataScope::User, instance.as_deref())
            .ok()
            .map(|paths| paths.log_dir())
    });
    let _log_guard = logging::init(&LogOptions {
        level: "info",
        directory: log_dir.as_deref(),
        file_prefix: "agent",
        max_files: 14,
        console: false,
    })
    .ok();

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::error!(error = %e, "cannot start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(args, instance)) {
        Ok(code) => code,
        Err(e) => {
            tracing::error!("agent failed: {e:#}");
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
