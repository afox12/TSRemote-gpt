//! The TS Remote desktop agent.
//!
//! The agent runs in the interactive session of the logged-on user, with
//! that user's rights. It is started by the TS Remote service (which lives in
//! the isolated session 0 and cannot reach any desktop) and talks to it over
//! a named pipe.
//!
//! This crate is a library. The process is `tsremote.exe agent`: the same
//! file that hosts the service, started by it in another session.
//!
//! The agent does what needs a desktop: it captures and encodes the screen
//! ([`screen`]) while a paired device views it, and performs the keyboard and
//! mouse events that device sends. It acts only on orders of the service,
//! which decides who may view and control.

mod files;
mod screen;
mod sound;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::sync::mpsc;
use tsremote_core::logging::{self, LogOptions};
use tsremote_core::paths::agent_pipe_name;
use tsremote_core::{AppPaths, DataScope};
use tsremote_ipc::IPC_VERSION;
use tsremote_ipc::agent::{AgentMessage, ServiceMessage};
use tsremote_ipc::codec::{CodecError, MessageReader, MessageWriter};
use tsremote_ipc::control::DesktopView;
use tsremote_platform::clipboard::TextWatcher;
use tsremote_platform::display::desktop_info;
use tsremote_platform::pipe::{self, ConnectError, server_process_id};
use tsremote_platform::process::{
    current_process_id, current_session_id, process_image_path, process_session_id, same_file,
};
use tsremote_protocol::limits::MAX_CLIPBOARD_BYTES;

/// How long the agent waits for the service's pipe to appear.
const CONNECT_WINDOW: Duration = Duration::from_secs(15);
/// How often the desktop geometry is compared with the last report.
const DESKTOP_POLL: Duration = Duration::from_secs(2);
/// The agent exits when the service is silent for this long.
const SERVICE_SILENCE_LIMIT: Duration = Duration::from_secs(30);

/// How often the clipboard is checked for new text while the screen is shared.
const CLIPBOARD_POLL: Duration = Duration::from_millis(300);
/// Sound frames that may wait for the pipe (about a third of a second).
const SOUND_QUEUE: usize = 16;
/// Encoded pictures that may wait for the pipe.
const PICTURE_QUEUE: usize = 2;

/// Exit code used when the service refuses the agent.
const EXIT_REJECTED: u8 = 2;

/// Options of `tsremote agent`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct AgentArgs {
    /// Directory for the agent's log (set by a console-mode service).
    #[arg(long)]
    pub log_dir: Option<PathBuf>,
    /// Process id of the console-mode service that started this agent.
    #[arg(long)]
    pub server_pid: Option<u32>,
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
    // Service and agent are the same file started in different roles.
    let image = process_image_path(pid).context("cannot inspect the pipe server")?;
    let own = std::env::current_exe().context("cannot locate this executable")?;
    ensure!(
        same_file(&image, &own),
        "the pipe is served by {}, not by {}",
        image.display(),
        own.display()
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

async fn serve(args: AgentArgs, instance: Option<String>) -> anyhow::Result<ExitCode> {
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

    // Everything the agent sends goes through one task. The loop below
    // therefore never waits for the pipe and always keeps reading, whatever
    // the service is busy with. Pictures wait in a short queue (which slows
    // the capture down when the viewer's network is slow); everything else
    // goes first.
    let (notices, mut notice_queue) = mpsc::unbounded_channel::<AgentMessage>();
    let (pictures, mut picture_queue) = mpsc::channel::<AgentMessage>(PICTURE_QUEUE);
    let (sound_frames, mut sound_queue) = mpsc::channel::<AgentMessage>(SOUND_QUEUE);
    let mut writer_task = tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                biased;
                message = notice_queue.recv() => message,
                Some(message) = sound_queue.recv() => Some(message),
                message = picture_queue.recv() => message,
            };
            let Some(message) = message else { break };
            if writer.write(&message).await.is_err() {
                break;
            }
        }
    });
    let shared_display = screen::SharedDisplay::default();
    let screen = screen::ScreenShare::spawn(pictures, notices.clone(), shared_display.clone())
        .context("cannot start the capture thread")?;
    let sound = sound::SoundShare::spawn(sound_frames).context("cannot start the sound thread")?;

    // Files other devices send to this desktop.
    let mut receiver = files::FileReceiver::default();
    // The clipboard is followed only while the screen is shared.
    let mut clipboard: Option<TextWatcher> = None;
    let mut clipboard_poll = tokio::time::interval(CLIPBOARD_POLL);
    let mut poll = tokio::time::interval(DESKTOP_POLL);
    let mut last_message = Instant::now();
    loop {
        tokio::select! {
            _ = &mut writer_task => bail!("lost the connection to the service"),
            message = reader.read::<ServiceMessage>() => {
                last_message = Instant::now();
                match message {
                    Ok(ServiceMessage::Ping { nonce }) => {
                        let _ = notices.send(AgentMessage::Pong { nonce });
                    }
                    Ok(ServiceMessage::StartCapture { request }) => {
                        screen.start(request);
                        clipboard.get_or_insert_with(|| TextWatcher::new(MAX_CLIPBOARD_BYTES));
                    }
                    Ok(ServiceMessage::StartAudio) => sound.start(),
                    Ok(ServiceMessage::StopAudio) => sound.stop(),
                    Ok(ServiceMessage::StopCapture) => {
                        screen.stop();
                        sound.stop();
                        clipboard = None;
                    }
                    Ok(ServiceMessage::FileBegin { id, name, size, from }) => {
                        match receiver.begin(id, &name, size) {
                            Ok(()) => tracing::info!(%from, size, "receiving a file"),
                            Err(message) => {
                                tracing::warn!(%from, reason = %message, "cannot receive a file");
                                let _ = notices.send(AgentMessage::FileDone { id, ok: false, message });
                            }
                        }
                    }
                    Ok(ServiceMessage::FileData { id, data }) => {
                        if let Err(message) = receiver.data(id, &data) {
                            let _ = notices.send(AgentMessage::FileDone { id, ok: false, message });
                        }
                    }
                    Ok(ServiceMessage::FileEnd { id }) => {
                        let (ok, message) = match receiver.end(id) {
                            Ok(message) => (true, message),
                            Err(message) => (false, message),
                        };
                        tracing::info!(ok, "file transfer finished");
                        let _ = notices.send(AgentMessage::FileDone { id, ok, message });
                    }
                    Ok(ServiceMessage::FileAbort { id }) => receiver.abort(id),
                    Ok(ServiceMessage::SetClipboard { text }) => {
                        // Never logged: it is what the remote user copied.
                        if let Some(watcher) = clipboard.as_mut()
                            && let Err(e) = watcher.apply(&text)
                        {
                            tracing::debug!(error = %e, "cannot set the clipboard");
                        }
                    }
                    Ok(ServiceMessage::Input { events }) => {
                        // Never logged: the events are what the remote user types.
                        // Pointer positions refer to the display being shared.
                        let display = *screen::lock_display(&shared_display);
                        match display {
                            Some(display) => tsremote_input::inject_at(&events, display),
                            None => tsremote_input::inject(&events),
                        };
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
            _ = clipboard_poll.tick() => {
                if let Some(text) = clipboard.as_mut().and_then(TextWatcher::poll) {
                    let _ = notices.send(AgentMessage::Clipboard { text });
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
                    let _ = notices.send(AgentMessage::DesktopChanged { desktop });
                }
            }
        }
    }
}

/// Runs the agent until the service tells it to exit or goes away.
///
/// `instance` selects the service instance to attach to.
pub fn run(args: AgentArgs, instance: Option<String>) -> ExitCode {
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

    // Screen sizes and pointer positions must be real pixels.
    tsremote_input::enable_dpi_awareness();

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
    match runtime.block_on(serve(args, instance)) {
        Ok(code) => code,
        Err(e) => {
            tracing::error!("agent failed: {e:#}");
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
