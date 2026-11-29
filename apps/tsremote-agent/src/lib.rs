//! The TS Remote desktop agent.
//!
//! The agent runs in the interactive session of the logged-on user, with
//! user rights in portable mode, or SYSTEM in installed service mode. It is
//! started by the TS Remote service (which lives in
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

mod desktop_settings;
mod files;
mod input;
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
    current_process_id, current_session_id, process_image_path, process_session_id,
    process_token_info, same_file,
};
use tsremote_protocol::input::InputEvent;
use tsremote_protocol::limits::MAX_CLIPBOARD_BYTES;

/// How long the agent waits for the service's pipe to appear.
const CONNECT_WINDOW: Duration = Duration::from_secs(15);
/// How often the desktop geometry is compared with the last report.
const DESKTOP_POLL: Duration = Duration::from_secs(2);
/// The agent exits when the service is silent for this long.
const SERVICE_SILENCE_LIMIT: Duration = Duration::from_secs(30);

/// How often the clipboard is checked for new text while the screen is shared.
const CLIPBOARD_POLL: Duration = Duration::from_millis(300);
/// A busy clipboard must not keep an old remote value queued indefinitely.
const CLIPBOARD_RETRY_LIMIT: Duration = Duration::from_secs(3);
/// A paste follows its clipboard message within a frame; give a momentarily
/// contended clipboard a short, bounded chance before giving up on the paste.
const CLIPBOARD_INPUT_ATTEMPTS: u32 = 4;
const CLIPBOARD_INPUT_RETRY: Duration = Duration::from_millis(15);
/// Sound frames that may wait for the pipe (about a third of a second).
const SOUND_QUEUE: usize = 16;
/// Encoded pictures that may wait for the pipe.
const PICTURE_QUEUE: usize = 2;
/// Repeated input rejection notices must not flood the pipe or log.
const INPUT_NOTICE_INTERVAL: Duration = Duration::from_secs(5);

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
        elevated: tsremote_platform::security::is_elevated(),
        secure_desktop: tsremote_platform::security::current_token_info()
            .is_ok_and(|info| info.is_system()),
    }
}

#[derive(Default)]
struct InputNotices {
    failure: Option<tsremote_input::InjectionFailure>,
    last_report: Option<Instant>,
}

impl InputNotices {
    fn report(
        &mut self,
        report: tsremote_input::InjectionReport,
        notices: &mpsc::UnboundedSender<AgentMessage>,
    ) {
        if let Some(message) = self.update(report, Instant::now()) {
            if let Some(failure) = report.failure {
                tracing::warn!(
                    ?failure,
                    sent = report.sent,
                    requested = report.requested,
                    "Windows rejected remote input; local privilege confirmation may be needed"
                );
            } else {
                tracing::info!("remote input is accepted again");
            }
            let _ = notices.send(message);
        }
    }

    /// Reports state changes immediately, repeated failures at most once
    /// every five seconds, and never includes the events themselves.
    fn update(
        &mut self,
        report: tsremote_input::InjectionReport,
        now: Instant,
    ) -> Option<AgentMessage> {
        if report.requested == 0 {
            return None;
        }
        let changed = self.failure != report.failure;
        let repeat = report.failure.is_some()
            && self
                .last_report
                .is_none_or(|last| now.duration_since(last) >= INPUT_NOTICE_INTERVAL);
        self.failure = report.failure;
        if !changed && !repeat {
            return None;
        }
        self.last_report = Some(now);
        Some(AgentMessage::InputStatus {
            blocked: report.failure.is_some(),
            reason: report.failure.map(|failure| failure.message().to_owned()),
        })
    }
}

/// Removes the paste chords (Ctrl+V, Shift+Insert) from one input batch while
/// the preceding clipboard update is still busy.
fn strip_paste_trigger(events: &mut Vec<InputEvent>) {
    events.retain(|event| {
        !matches!(
            event,
            InputEvent::Key {
                vk: 0x56 | 0x2d,
                down: true
            }
        )
    });
}

#[derive(Default)]
struct PendingClipboard(Option<(String, Instant)>);

impl PendingClipboard {
    fn replace(&mut self, text: String, now: Instant) {
        self.0 = Some((text, now + CLIPBOARD_RETRY_LIMIT));
    }

    /// True when no pending remote value remains. The caller can then
    /// report local clipboard changes without racing a deferred write.
    fn retry(
        &mut self,
        now: Instant,
        apply: impl FnOnce(&str) -> tsremote_platform::Result<()>,
    ) -> bool {
        let Some((text, deadline)) = self.0.as_ref() else {
            return true;
        };
        if now >= *deadline {
            self.0 = None;
            tracing::warn!("clipboard remained busy; discarding the pending remote update");
            return true;
        }
        match apply(text) {
            Ok(()) => {
                self.0 = None;
                true
            }
            Err(tsremote_platform::PlatformError::InvalidArgument(error)) => {
                self.0 = None;
                tracing::debug!(error, "invalid clipboard update was discarded");
                true
            }
            Err(error) => {
                tracing::debug!(%error, "clipboard is unavailable; retrying the latest update");
                false
            }
        }
    }
}

struct ClipboardSync {
    watcher: TextWatcher,
    pending: PendingClipboard,
}

impl ClipboardSync {
    fn new() -> Self {
        Self {
            watcher: TextWatcher::new(MAX_CLIPBOARD_BYTES),
            pending: PendingClipboard::default(),
        }
    }

    fn poll(&mut self) -> Option<String> {
        // Each access attempts OpenClipboard once: retries never sleep on
        // the agent loop that must keep accepting StopCapture and input.
        if !self
            .pending
            .retry(Instant::now(), |text| self.watcher.try_apply(text))
        {
            return None;
        }
        self.watcher.try_poll()
    }

    fn receive(&mut self, text: String) {
        self.pending.replace(text, Instant::now());
        // A paste can follow in the next pipe message. Applying only on the
        // 300 ms poll would inject Ctrl+V against the previous clipboard.
        self.pending
            .retry(Instant::now(), |text| self.watcher.try_apply(text));
    }

    fn ready_for_input(&mut self) -> bool {
        // Brief normal retries are allowed at this ordering barrier only.
        // Never let a contended or expired write turn a paste into stale
        // clipboard data. `PendingClipboard::retry` intentionally reports an
        // expired value as settled, so handle this barrier explicitly.
        let Some((text, deadline)) = self.pending.0.as_ref() else {
            return true;
        };
        if Instant::now() >= *deadline {
            self.pending.0 = None;
            tracing::warn!("clipboard update expired before input; dropping the paste");
            return false;
        }
        // A paste arrives within a frame of the clipboard message, and other
        // programs hold the clipboard only for a few milliseconds. Retry here
        // for a bounded time instead of failing the user's paste outright.
        for attempt in 0..CLIPBOARD_INPUT_ATTEMPTS {
            match self.watcher.try_apply(text) {
                Ok(()) => {
                    self.pending.0 = None;
                    return true;
                }
                Err(error) => {
                    if attempt + 1 == CLIPBOARD_INPUT_ATTEMPTS {
                        tracing::debug!(%error, "clipboard is unavailable before input");
                    } else {
                        std::thread::sleep(CLIPBOARD_INPUT_RETRY);
                    }
                }
            }
        }
        false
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
            ensure!(
                process_token_info(pid)
                    .context("cannot inspect the service identity")?
                    .is_system(),
                "the installed desktop agent requires a LocalSystem service"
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
    let journal_dir = args
        .log_dir
        .clone()
        .or_else(|| {
            AppPaths::resolve(DataScope::User, instance.as_deref())
                .ok()
                .map(|paths| paths.log_dir())
        })
        .context("cannot locate the display recovery directory")?
        .join("display-recovery");
    let screen = screen::ScreenShare::spawn_with_journal(
        pictures,
        notices.clone(),
        shared_display.clone(),
        journal_dir,
    )
    .context("cannot start the capture thread")?;
    let sound = sound::SoundShare::spawn(sound_frames).context("cannot start the sound thread")?;
    let microphone = sound::MicrophoneSink::spawn(notices.clone())
        .context("cannot start the microphone output thread")?;

    // Files other devices send to this desktop.
    let mut receiver = files::FileReceiver::default();
    // The clipboard is followed only while the screen is shared.
    let mut clipboard: Option<ClipboardSync> = None;
    let mut clipboard_poll = tokio::time::interval(CLIPBOARD_POLL);
    let mut poll = tokio::time::interval(DESKTOP_POLL);
    let mut last_message = Instant::now();
    let input =
        input::InputWorker::spawn(notices.clone()).context("cannot start the input thread")?;
    let mut input_active = false;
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
                        input_active = true;
                        screen.start(request);
                        clipboard.get_or_insert_with(ClipboardSync::new);
                    }
                    Ok(ServiceMessage::StartAudio) => { if !microphone.is_active() { sound.start(); } },
                    Ok(ServiceMessage::ConfigureMicrophone { command }) => {
                        if input_active {
                            if matches!(command, tsremote_protocol::message::MicrophoneCommand::Start { .. }) { sound.stop(); }
                            microphone.configure(command);
                        }
                    }
                    Ok(ServiceMessage::MicrophoneFrame { sequence, data }) => {
                        if input_active { microphone.frame(sequence, data); }
                    }
                    Ok(ServiceMessage::ConfigureDesktop { request }) => screen.configure(request),
                    Ok(ServiceMessage::ConfigureSecurity { request }) => screen.configure_security(request),
                    Ok(ServiceMessage::ConfigureHostDevices { request }) => screen.configure_host_devices(request),
                    Ok(ServiceMessage::ConfigureHostDisplay { request }) => screen.configure_host_display(request),
                    Ok(ServiceMessage::StopAudio) => sound.stop(),
                    Ok(ServiceMessage::StopCapture) => {
                        input_active = false;
                        input.release()?;
                        screen.stop();
                        sound.stop();
                        microphone.stop();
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
                        if tsremote_platform::desktop::input_is_default().unwrap_or(false)
                            && let Some(sync) = clipboard.as_mut() {
                            sync.receive(text);
                        } else {
                            clipboard = None;
                        }
                    }
                    Ok(ServiceMessage::Input { mut events }) => {
                        // Never logged: the events are what the remote user types.
                        // Pointer positions refer to the display being shared.
                        if input_active {
                            if let Some(sync) = clipboard.as_mut()
                                && !sync.ready_for_input() {
                                // The clipboard write is still contended. A
                                // paste would use the previous clipboard, so
                                // drop only its trigger; typing and key
                                // releases must still reach the desktop.
                                strip_paste_trigger(&mut events);
                                if events.is_empty() {
                                    input.release()?;
                                    continue;
                                }
                                tracing::warn!("paste suppressed while the clipboard update remains busy");
                            }
                            let display = *screen::lock_display(&shared_display);
                            input.inject(events, display)?;
                        }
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
                if !tsremote_platform::desktop::input_is_default().unwrap_or(false) {
                    clipboard = None;
                } else if input_active && clipboard.is_none() {
                    clipboard = Some(ClipboardSync::new());
                }
                if let Some(text) = clipboard.as_mut().and_then(ClipboardSync::poll) {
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

#[cfg(test)]
mod input_notice_tests {
    use super::*;
    use tsremote_input::{InjectionFailure, InjectionReport};

    #[test]
    fn input_rejection_is_throttled_and_recovery_is_immediate() {
        let now = Instant::now();
        let mut notices = InputNotices::default();
        let rejected = InjectionReport {
            requested: 2,
            sent: 0,
            failure: Some(InjectionFailure::HigherIntegrityForeground),
        };
        assert!(matches!(
            notices.update(rejected, now),
            Some(AgentMessage::InputStatus { blocked: true, .. })
        ));
        assert!(
            notices
                .update(rejected, now + Duration::from_millis(1))
                .is_none()
        );
        assert!(
            notices
                .update(rejected, now + INPUT_NOTICE_INTERVAL)
                .is_some()
        );
        let accepted = InjectionReport {
            requested: 2,
            sent: 2,
            failure: None,
        };
        assert!(matches!(
            notices.update(accepted, now + INPUT_NOTICE_INTERVAL),
            Some(AgentMessage::InputStatus {
                blocked: false,
                reason: None
            })
        ));
        assert!(
            notices
                .update(accepted, now + INPUT_NOTICE_INTERVAL)
                .is_none()
        );
        let empty = InjectionReport {
            requested: 0,
            sent: 0,
            failure: None,
        };
        assert!(notices.update(empty, now + INPUT_NOTICE_INTERVAL).is_none());
    }

    #[test]
    fn clipboard_retries_only_the_latest_update_and_expires_without_another_write() {
        let now = Instant::now();
        let mut pending = PendingClipboard::default();
        pending.replace("old value".into(), now);
        assert!(!pending.retry(now, |text| {
            assert_eq!(text, "old value");
            Err(tsremote_platform::PlatformError::Timeout(
                "clipboard busy".into(),
            ))
        }));
        pending.replace("latest value".into(), now + Duration::from_secs(1));
        assert!(pending.retry(now + CLIPBOARD_RETRY_LIMIT, |text| {
            assert_eq!(text, "latest value");
            Ok(())
        }));
        assert!(pending.retry(now + CLIPBOARD_RETRY_LIMIT, |_| {
            panic!("a completed update must not be written twice")
        }));
        pending.replace("expired value".into(), now);
        assert!(pending.retry(now + CLIPBOARD_RETRY_LIMIT, |_| {
            panic!("an expired update must not change the clipboard")
        }));
    }

    #[test]
    fn a_contended_clipboard_drops_only_the_paste_trigger_of_one_batch() {
        let mut events = vec![
            InputEvent::Key {
                vk: 0xa2,
                down: true,
            },
            InputEvent::Key {
                vk: 0x43,
                down: true,
            },
            InputEvent::Key {
                vk: 0x43,
                down: false,
            },
            InputEvent::Key {
                vk: 0x56,
                down: true,
            },
            InputEvent::Key {
                vk: 0x56,
                down: false,
            },
        ];
        strip_paste_trigger(&mut events);
        // Typing and every release still reach the controlled desktop; only
        // the paste key press is removed so it cannot paste stale text.
        assert_eq!(
            events,
            [
                InputEvent::Key {
                    vk: 0xa2,
                    down: true
                },
                InputEvent::Key {
                    vk: 0x43,
                    down: true
                },
                InputEvent::Key {
                    vk: 0x43,
                    down: false
                },
                InputEvent::Key {
                    vk: 0x56,
                    down: false
                },
            ]
        );
        let mut shift_insert = vec![InputEvent::Key {
            vk: 0x2d,
            down: true,
        }];
        strip_paste_trigger(&mut shift_insert);
        assert!(shift_insert.is_empty());
    }
}
