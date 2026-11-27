//! The GUI's connection to the TS Remote service.
//!
//! A background thread owns the control-pipe client. The user interface
//! reads a shared [`Model`] and sends [`Command`]s; it never blocks on the
//! service.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tsremote_core::paths::control_pipe_name;
use tsremote_core::timeutil::{format_unix_local, unix_now_secs};
use tsremote_ipc::ControlClient;
use tsremote_ipc::client::ClientError;
use tsremote_ipc::control::{
    AgentView, DeviceView, Event, ListenerView, PairingStarted, Request, Response, SessionView,
    StatusInfo, TrustedView,
};
use tsremote_protocol::input::{InputEvent, MAX_EVENTS};
use tsremote_protocol::message::DisplayDesc;
use tsremote_session::{Direction, SessionEvent};

use crate::remote::{self, DecodeNote, Job, SharedScreen, SoundJob};
use crate::transfers::{self, Transfers};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);
/// Every n-th refresh also reloads status, devices and paired devices.
const FULL_REFRESH_EVERY: u32 = 3;
const MAX_LOG_LINES: usize = 500;

/// Something the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Refresh,
    Connect {
        target: String,
        pairing_code: Option<String>,
    },
    Disconnect {
        local_id: u64,
    },
    /// Connect to a paired device and show its screen.
    Control {
        target: String,
        quality: Quality,
    },
    /// Show the remote screen of a session, or change the picture settings.
    StartVideo {
        local_id: u64,
        quality: Quality,
    },
    StopVideo {
        local_id: u64,
    },
    /// Keyboard and mouse events for the remote device.
    Input {
        local_id: u64,
        events: Vec<InputEvent>,
    },
    /// Text copied on this device, for the clipboard of the remote device.
    Clipboard {
        local_id: u64,
        text: String,
    },
    /// Show another display of the device being viewed.
    SelectDisplay {
        local_id: u64,
        display: u8,
    },
    /// Hear (or no longer hear) the sound of the device being viewed.
    SetAudio {
        local_id: u64,
        enabled: bool,
    },
    SendText {
        local_id: u64,
        text: String,
    },
    Ping {
        target: String,
    },
    StartPairing,
    CancelPairing,
    /// Start the service as a background process of the current user.
    StartUserService,
    /// Stop a service that runs for the current user only.
    StopUserService,
    /// Install the Windows service (asks for administrator rights).
    InstallService {
        firewall: bool,
    },
    /// Remove the Windows service (asks for administrator rights).
    UninstallService,
    Revoke {
        device: String,
    },
    SetIncomingAllowed {
        device: String,
        allowed: bool,
    },
}

/// Picture settings asked of the remote device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    /// Largest picture width; 0 keeps the size of the remote display.
    pub max_width: u16,
    pub fps: u8,
    pub bitrate_kbps: u32,
}

impl Quality {
    /// The choices offered in the window.
    pub const PRESETS: [(&'static str, Quality); 4] = [
        (
            "Smooth (720p)",
            Quality {
                max_width: 1280,
                fps: 30,
                bitrate_kbps: 2500,
            },
        ),
        (
            "Balanced (1080p)",
            Quality {
                max_width: 1920,
                fps: 30,
                bitrate_kbps: 6000,
            },
        ),
        (
            "Sharp (1440p)",
            Quality {
                max_width: 2560,
                fps: 30,
                bitrate_kbps: 12_000,
            },
        ),
        (
            "Original size",
            Quality {
                max_width: 0,
                fps: 30,
                bitrate_kbps: 20_000,
            },
        ),
    ];
    /// Index of the preset used unless the user chooses another.
    pub const DEFAULT_PRESET: usize = 1;

    fn request(self, local_id: u64, display: u8) -> Request {
        Request::StartVideo {
            local_id,
            display,
            max_width: self.max_width,
            fps: self.fps,
            bitrate_kbps: self.bitrate_kbps,
        }
    }
}

/// The remote screen being shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewing {
    pub local_id: u64,
    pub peer: String,
    pub quality: Quality,
    /// The display asked for.
    pub wanted_display: u8,
    /// What the remote device reported: its displays, the one it shares
    /// and the shape of its mouse pointer.
    pub displays: Vec<DisplayDesc>,
    pub display: u8,
    pub cursor: u8,
}

/// Numbers about the remote screen being shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenInfo {
    pub local_id: u64,
    pub width: u32,
    pub height: u32,
    pub pictures: u64,
    pub bytes: u64,
    pub error: Option<String>,
}

/// Outcome of the most recent command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub ok: bool,
    pub text: String,
}

/// Everything the user interface shows.
#[derive(Default)]
pub struct Model {
    pub connected: bool,
    /// Why the service cannot be reached, when it cannot.
    pub connection_error: Option<String>,
    pub status: Option<StatusInfo>,
    pub devices: Vec<DeviceView>,
    pub devices_error: Option<String>,
    pub sessions: Vec<SessionView>,
    pub trusted: Vec<TrustedView>,
    /// Pairing code obtained by this window, with the time it expires.
    pub pairing: Option<(PairingStarted, Instant)>,
    /// The session whose remote screen is shown.
    pub viewing: Option<Viewing>,
    /// Text copied on the remote device that the window has not put on
    /// the local clipboard yet.
    pub remote_clipboard: Option<String>,
    /// Commands currently in progress.
    pub busy: Vec<String>,
    pub notice: Option<Notice>,
    pub log: VecDeque<String>,
}

impl Model {
    fn log(&mut self, text: impl AsRef<str>) {
        let now = format_unix_local(unix_now_secs());
        self.log
            .push_back(format!("{}  {}", &now[11..], text.as_ref()));
        while self.log.len() > MAX_LOG_LINES {
            self.log.pop_front();
        }
    }

    fn disconnected(&mut self, reason: String) {
        if self.connected {
            self.log("lost the connection to the TS Remote service");
        }
        self.connected = false;
        self.connection_error = Some(reason);
        self.status = None;
        self.devices.clear();
        self.sessions.clear();
        self.trusted.clear();
        self.pairing = None;
        self.viewing = None;
        self.remote_clipboard = None;
        self.busy.clear();
    }
}

type Shared = Arc<Mutex<Model>>;
type Repaint = Arc<dyn Fn() + Send + Sync>;
type Jobs = std::sync::mpsc::Sender<Job>;

fn lock(model: &Shared) -> MutexGuard<'_, Model> {
    model
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Handle used by the user interface.
#[derive(Clone)]
pub struct Backend {
    model: Shared,
    screen: SharedScreen,
    commands: mpsc::UnboundedSender<Command>,
    transfers: Transfers,
}

impl Backend {
    /// Starts the background thread. `repaint` is called whenever the model
    /// changed.
    pub fn spawn(instance: Option<String>, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let model: Shared = Arc::new(Mutex::new(Model::default()));
        let (commands, receiver) = mpsc::unbounded_channel();
        let (thread_model, repaint): (Shared, Repaint) = (model.clone(), Arc::new(repaint));
        let screen = SharedScreen::default();
        let thread_screen = screen.clone();
        let (transfers, file_jobs) = Transfers::new(repaint.clone());
        let thread_transfers = transfers.clone();
        std::thread::Builder::new()
            .name("tsremote-gui-backend".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => runtime.block_on(run(
                        thread_model,
                        thread_screen,
                        repaint,
                        receiver,
                        instance,
                        (thread_transfers, file_jobs),
                    )),
                    Err(e) => lock(&thread_model).connection_error = Some(e.to_string()),
                }
            })
            .expect("cannot start the backend thread");
        Self {
            model,
            screen,
            commands,
            transfers,
        }
    }

    /// Reads the model.
    pub fn read<T>(&self, f: impl FnOnce(&Model) -> T) -> T {
        f(&lock(&self.model))
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Takes the newest picture of the remote screen, if there is one that
    /// was not taken before.
    pub fn take_picture(&self) -> Option<(u64, eframe::egui::ColorImage)> {
        let mut screen = remote::lock_screen(&self.screen);
        let screen = screen.as_mut()?;
        Some((screen.local_id, screen.image.take()?))
    }

    /// Takes text that was copied on the remote device.
    pub fn take_remote_clipboard(&self) -> Option<String> {
        lock(&self.model).remote_clipboard.take()
    }

    pub fn screen_info(&self) -> Option<ScreenInfo> {
        remote::lock_screen(&self.screen)
            .as_ref()
            .map(|screen| ScreenInfo {
                local_id: screen.local_id,
                width: screen.width,
                height: screen.height,
                pictures: screen.pictures,
                bytes: screen.bytes,
                error: screen.error.clone(),
            })
    }

    /// Files being sent to other devices.
    pub fn transfers(&self) -> &Transfers {
        &self.transfers
    }

    /// Shows a message in the status line of the window.
    pub fn notify(&self, ok: bool, text: impl Into<String>) {
        lock(&self.model).notice = Some(Notice {
            ok,
            text: text.into(),
        });
    }

    pub fn clear_notice(&self) {
        lock(&self.model).notice = None;
    }
}

fn describe_event(event: &Event, states: &mut HashMap<u64, String>) -> Option<String> {
    match event {
        Event::Session(SessionEvent::Updated { session }) => {
            let key = format!("{}|{}", session.state.name(), session.reconnects);
            if states.get(&session.local_id) == Some(&key) {
                return None;
            }
            states.insert(session.local_id, key);
            if session.state.is_closed() {
                states.remove(&session.local_id);
            }
            let detail = match &session.state {
                tsremote_session::SessionState::Closed { reason } => format!("closed - {reason}"),
                other => other.name().to_owned(),
            };
            let peer = if session.peer_name.is_empty() {
                "?"
            } else {
                &session.peer_name
            };
            Some(format!(
                "session {} with {peer}: {detail}",
                session.local_id
            ))
        }
        Event::Session(SessionEvent::Text {
            peer_name, text, ..
        }) => Some(format!("message from {peer_name}: {text}")),
        Event::Session(SessionEvent::Paired {
            name, direction, ..
        }) => Some(match direction {
            Direction::Incoming => format!("paired: {name} may now connect to this device"),
            Direction::Outgoing => format!("paired: this device may now connect to {name}"),
        }),
        Event::Session(SessionEvent::Rejected { remote, reason, .. }) => {
            Some(format!("rejected a connection from {remote}: {reason}"))
        }
        Event::Session(SessionEvent::Notice { local_id, message }) => {
            Some(format!("session {local_id}: {message}"))
        }
        // Shown by the code that follows the remote screen.
        Event::Session(SessionEvent::VideoStopped { .. }) => None,
        // Never sent to the window: they concern the desktop agent only.
        Event::Session(
            SessionEvent::VideoRequested { .. }
            | SessionEvent::Input { .. }
            | SessionEvent::AudioRequested { .. }
            | SessionEvent::ScreenInfo { .. }
            | SessionEvent::Clipboard { .. },
        ) => None,
        Event::PathChanged {
            peer_name,
            old,
            new,
            ..
        } => Some(format!(
            "Tailscale path to {peer_name} changed: {old} -> {new}"
        )),
        Event::Listener(ListenerView::Listening { addr }) => Some(format!("listening on {addr}")),
        Event::Listener(ListenerView::Waiting { reason }) => {
            Some(format!("not listening: {reason}"))
        }
        Event::Listener(ListenerView::Starting) => None,
        Event::Agent(AgentView::Connected { user, .. }) => {
            Some(format!("desktop agent connected (user {user})"))
        }
        Event::Agent(AgentView::Failed { reason }) => Some(format!("desktop agent: {reason}")),
        Event::Agent(_) => None,
        Event::TrustChanged => Some("the list of paired devices changed".to_owned()),
        Event::PairingChanged { active } => Some(format!(
            "pairing mode {}",
            if *active { "enabled" } else { "ended" }
        )),
    }
}

/// Carries out a command that does not go through the service. Returns the
/// command back when it is not a local one.
fn run_local(
    model: &Shared,
    repaint: &Repaint,
    instance: &Option<String>,
    command: Command,
) -> Option<Command> {
    type Job = Box<dyn FnOnce() -> Result<String, String> + Send>;
    let (label, job): (&str, Job) = match command {
        Command::StartUserService => {
            let instance = instance.clone();
            (
                "Starting TS Remote...",
                Box::new(move || crate::local::start_user_service(instance.as_deref())),
            )
        }
        Command::InstallService { firewall } => (
            "Waiting for administrator approval...",
            Box::new(move || crate::local::install_service(firewall)),
        ),
        Command::UninstallService => (
            "Waiting for administrator approval...",
            Box::new(crate::local::uninstall_service),
        ),
        other => return Some(other),
    };
    let label = label.to_owned();
    lock(model).busy.push(label.clone());
    repaint();
    let (model, repaint) = (model.clone(), repaint.clone());
    // The UAC prompt blocks, so this must not run on the runtime thread.
    std::thread::spawn(move || {
        let result = job();
        let mut guard = lock(&model);
        guard.busy.retain(|b| *b != label);
        let notice = match result {
            Ok(text) => Notice { ok: true, text },
            Err(text) => Notice { ok: false, text },
        };
        guard.log(format!(
            "{} {}",
            if notice.ok { "ok:" } else { "failed:" },
            notice.text
        ));
        guard.notice = Some(notice);
        drop(guard);
        repaint();
    });
    None
}

async fn refresh(client: &ControlClient, model: &Shared, full: bool) -> Result<(), ClientError> {
    if let Response::Sessions(sessions) =
        client.call(Request::ListSessions, REQUEST_TIMEOUT).await?
    {
        lock(model).sessions = sessions;
    }
    if !full {
        return Ok(());
    }
    if let Response::Status(status) = client.call(Request::GetStatus, REQUEST_TIMEOUT).await? {
        let mut model = lock(model);
        if status.pairing.is_none() {
            model.pairing = None;
        }
        model.status = Some(*status);
    }
    if let Response::Trusted(trusted) = client.call(Request::ListTrusted, REQUEST_TIMEOUT).await? {
        lock(model).trusted = trusted;
    }
    match client
        .call(Request::ListDevices { refresh: false }, REQUEST_TIMEOUT)
        .await
    {
        Ok(Response::Devices(devices)) => {
            let mut model = lock(model);
            model.devices = devices;
            model.devices_error = None;
        }
        Ok(_) => {}
        // Tailscale being unavailable is a state to show, not a lost service.
        Err(ClientError::Service(e)) => {
            let mut model = lock(model);
            model.devices.clear();
            model.devices_error = Some(e.message);
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// Records the outcome of a command.
fn report(model: &Shared, label: &str, result: Result<String, String>) {
    let mut model = lock(model);
    model.busy.retain(|b| b != label);
    let notice = match result {
        Ok(text) => Notice { ok: true, text },
        Err(text) => Notice { ok: false, text },
    };
    model.log(format!(
        "{} {}",
        if notice.ok { "ok:" } else { "failed:" },
        notice.text
    ));
    model.notice = Some(notice);
}

/// Asks the remote device of a session for its screen (or for other picture
/// settings when it is shown already).
async fn view(
    client: &ControlClient,
    model: &Shared,
    repaint: &Repaint,
    jobs: &Jobs,
    local_id: u64,
    quality: Quality,
    display: Option<u8>,
) {
    let label = "Asking for the remote screen...".to_owned();
    let previous = {
        let mut model = lock(model);
        model.busy.push(label.clone());
        model.viewing.clone()
    };
    repaint();
    // One remote screen at a time.
    if let Some(previous) = previous.as_ref().filter(|v| v.local_id != local_id) {
        let stop = Request::StopVideo {
            local_id: previous.local_id,
        };
        let _ = client.call(stop, REQUEST_TIMEOUT).await;
        lock(model).viewing = None;
        let _ = jobs.send(Job::Reset);
    }
    // The display that is shown already, unless another one was chosen.
    let shown = previous.as_ref().filter(|v| v.local_id == local_id);
    let wanted_display = display.unwrap_or_else(|| shown.map_or(0, |v| v.wanted_display));
    let result = client
        .call(quality.request(local_id, wanted_display), REQUEST_TIMEOUT)
        .await;
    let _ = refresh(client, model, false).await;
    let result = match result {
        Ok(_) => {
            let mut model = lock(model);
            let peer = model
                .sessions
                .iter()
                .find(|s| s.session.local_id == local_id)
                .map(|s| s.session.peer_name.clone())
                .unwrap_or_default();
            // What the remote device said about its screen stays known.
            let known = model.viewing.take().filter(|v| v.local_id == local_id);
            let (displays, display, cursor) =
                known.map_or((Vec::new(), 0, 0), |v| (v.displays, v.display, v.cursor));
            model.viewing = Some(Viewing {
                local_id,
                peer: peer.clone(),
                quality,
                wanted_display,
                displays,
                display,
                cursor,
            });
            Ok(format!("Showing the screen of {peer}."))
        }
        Err(e) => Err(e.to_string()),
    };
    report(model, &label, result);
    repaint();
}

/// The active session this device opened to `target` (a device name, node
/// id or address), if there is one.
fn existing_session(model: &Model, target: &str) -> Option<u64> {
    let outgoing = |local_id: u64| {
        model.sessions.iter().any(|s| {
            s.session.local_id == local_id
                && s.session.direction == Direction::Outgoing
                && s.session.state.is_active()
        })
    };
    let by_device = model
        .devices
        .iter()
        .filter(|view| {
            let d = &view.device;
            d.stable_id == target
                || d.name.eq_ignore_ascii_case(target)
                || d.dns_name.eq_ignore_ascii_case(target)
                || d.preferred_address()
                    .is_some_and(|a| a.to_string() == target)
        })
        .filter_map(|view| view.session_local_id)
        .find(|id| outgoing(*id));
    by_device.or_else(|| {
        model
            .sessions
            .iter()
            .filter(|s| outgoing(s.session.local_id))
            .find(|s| {
                s.session.peer_name.eq_ignore_ascii_case(target)
                    || s.session
                        .remote_addr
                        .is_some_and(|a| a.to_string() == target)
            })
            .map(|s| s.session.local_id)
    })
}

/// Connects to a device and shows its screen.
async fn control(
    client: &ControlClient,
    model: &Shared,
    repaint: &Repaint,
    jobs: &Jobs,
    target: String,
    quality: Quality,
) {
    // A session this device already opened to that device is used as it is.
    let _ = refresh(client, model, true).await;
    let existing = existing_session(&lock(model), &target);
    if let Some(local_id) = existing {
        view(client, model, repaint, jobs, local_id, quality, None).await;
        return;
    }
    let label = format!("Connecting to {target}...");
    lock(model).busy.push(label.clone());
    repaint();
    let connect = Request::Connect {
        target,
        pairing_code: None,
    };
    match client.call(connect, CONNECT_TIMEOUT).await {
        Ok(Response::Session(session)) => {
            lock(model).busy.retain(|b| *b != label);
            view(
                client,
                model,
                repaint,
                jobs,
                session.session.local_id,
                quality,
                None,
            )
            .await;
        }
        Ok(_) => report(
            model,
            &label,
            Err("unexpected answer from the service".into()),
        ),
        Err(e) => report(model, &label, Err(e.to_string())),
    }
    repaint();
}

async fn stop_viewing(
    client: &ControlClient,
    model: &Shared,
    repaint: &Repaint,
    jobs: &Jobs,
    local_id: u64,
) {
    let _ = client
        .call(Request::StopVideo { local_id }, REQUEST_TIMEOUT)
        .await;
    {
        let mut model = lock(model);
        if model
            .viewing
            .as_ref()
            .is_some_and(|v| v.local_id == local_id)
        {
            model.viewing = None;
        }
    }
    let _ = jobs.send(Job::Reset);
    repaint();
}

/// What the window sends to the device it controls.
enum Outgoing {
    Input(Vec<InputEvent>),
    Clipboard(String),
}

/// Sends keyboard and mouse events and copied text in the order they were
/// made: text copied here must be on the remote clipboard before the Ctrl+V
/// that follows it.
async fn forward_input(
    client: Arc<ControlClient>,
    mut queue: mpsc::UnboundedReceiver<(u64, Outgoing)>,
) {
    while let Some((local_id, outgoing)) = queue.recv().await {
        // A session that just ended is not worth a message.
        match outgoing {
            Outgoing::Input(events) => {
                for chunk in events.chunks(MAX_EVENTS) {
                    let request = Request::Input {
                        local_id,
                        events: chunk.to_vec(),
                    };
                    let _ = client.call(request, REQUEST_TIMEOUT).await;
                }
            }
            Outgoing::Clipboard(text) => {
                let request = Request::Clipboard { local_id, text };
                let _ = client.call(request, REQUEST_TIMEOUT).await;
            }
        }
    }
}

async fn execute(
    client: Arc<ControlClient>,
    model: Shared,
    repaint: Repaint,
    jobs: Jobs,
    command: Command,
) {
    let command = match command {
        Command::Control { target, quality } => {
            control(&client, &model, &repaint, &jobs, target, quality).await;
            return;
        }
        Command::StartVideo { local_id, quality } => {
            view(&client, &model, &repaint, &jobs, local_id, quality, None).await;
            return;
        }
        Command::SelectDisplay { local_id, display } => {
            let quality = lock(&model)
                .viewing
                .as_ref()
                .filter(|v| v.local_id == local_id)
                .map(|v| v.quality);
            if let Some(quality) = quality {
                view(
                    &client,
                    &model,
                    &repaint,
                    &jobs,
                    local_id,
                    quality,
                    Some(display),
                )
                .await;
            }
            return;
        }
        Command::StopVideo { local_id } => {
            stop_viewing(&client, &model, &repaint, &jobs, local_id).await;
            return;
        }
        Command::SetAudio { local_id, enabled } => {
            // A refusal arrives as a notice from the remote device.
            let request = Request::SetAudio { local_id, enabled };
            let _ = client.call(request, REQUEST_TIMEOUT).await;
            return;
        }
        other => other,
    };
    let (label, request, timeout) = match &command {
        Command::Refresh => {
            let _ = refresh(&client, &model, true).await;
            repaint();
            return;
        }
        Command::Connect {
            target,
            pairing_code,
        } => (
            format!("Connecting to {target}..."),
            Request::Connect {
                target: target.clone(),
                pairing_code: pairing_code.clone(),
            },
            CONNECT_TIMEOUT,
        ),
        Command::Disconnect { local_id } => (
            "Disconnecting...".to_owned(),
            Request::Disconnect {
                local_id: *local_id,
            },
            REQUEST_TIMEOUT,
        ),
        Command::SendText { local_id, text } => (
            "Sending...".to_owned(),
            Request::SendText {
                local_id: *local_id,
                text: text.clone(),
            },
            REQUEST_TIMEOUT,
        ),
        Command::Ping { target } => (
            format!("Measuring the connection to {target}..."),
            Request::Ping {
                target: target.clone(),
                count: 5,
            },
            CONNECT_TIMEOUT,
        ),
        Command::StopUserService => (
            "Stopping TS Remote...".to_owned(),
            Request::Shutdown,
            REQUEST_TIMEOUT,
        ),
        // Local commands are handled before they get here.
        Command::StartUserService
        | Command::InstallService { .. }
        | Command::UninstallService
        | Command::Control { .. }
        | Command::StartVideo { .. }
        | Command::StopVideo { .. }
        | Command::Input { .. }
        | Command::SelectDisplay { .. }
        | Command::SetAudio { .. }
        | Command::Clipboard { .. } => {
            return;
        }
        Command::StartPairing => (
            "Enabling pairing...".to_owned(),
            Request::StartPairing,
            REQUEST_TIMEOUT,
        ),
        Command::CancelPairing => (
            "Cancelling pairing...".to_owned(),
            Request::CancelPairing,
            REQUEST_TIMEOUT,
        ),
        Command::Revoke { device } => (
            format!("Revoking {device}..."),
            Request::Revoke {
                device: device.clone(),
            },
            REQUEST_TIMEOUT,
        ),
        Command::SetIncomingAllowed { device, allowed } => (
            "Updating permissions...".to_owned(),
            Request::SetIncomingAllowed {
                device: device.clone(),
                allowed: *allowed,
            },
            REQUEST_TIMEOUT,
        ),
    };
    lock(&model).busy.push(label.clone());
    repaint();
    let result = client.call(request, timeout).await;

    let notice = {
        let mut model = lock(&model);
        model.busy.retain(|b| *b != label);
        let notice = match result {
            Ok(Response::Session(view)) => Notice {
                ok: true,
                text: format!(
                    "Connected to {} (session {}).",
                    view.session.peer_name, view.session.local_id
                ),
            },
            Ok(Response::Pairing(started)) => {
                let expires = Instant::now() + Duration::from_secs(started.expires_in_secs);
                model.pairing = Some((started, expires));
                Notice {
                    ok: true,
                    text: "Pairing is enabled; read the code to the other device.".to_owned(),
                }
            }
            Ok(Response::Ping(result)) => Notice {
                ok: true,
                text: format!(
                    "{}: round trip avg {:.2} ms (min {:.2}, max {:.2}), {} of {} heartbeats answered, Tailscale path {}",
                    result.peer_name,
                    result.rtt.avg_micros.unwrap_or(0) as f64 / 1000.0,
                    result.rtt.min_micros.unwrap_or(0) as f64 / 1000.0,
                    result.rtt.max_micros.unwrap_or(0) as f64 / 1000.0,
                    result.heartbeats_acked,
                    result.heartbeats_sent,
                    result.path
                ),
            },
            Ok(Response::Revoked {
                name,
                sessions_closed,
                ..
            }) => Notice {
                ok: true,
                text: format!("Revoked {name}; {sessions_closed} session(s) closed."),
            },
            Ok(Response::TextSent { seq }) => Notice {
                ok: true,
                text: format!("Message #{seq} sent."),
            },
            Ok(_) => {
                if matches!(command, Command::CancelPairing) {
                    model.pairing = None;
                }
                Notice {
                    ok: true,
                    text: "Done.".to_owned(),
                }
            }
            Err(e) => Notice {
                ok: false,
                text: e.to_string(),
            },
        };
        model.log(format!(
            "{} {}",
            if notice.ok { "ok:" } else { "failed:" },
            notice.text
        ));
        model.notice = Some(notice.clone());
        notice
    };
    if notice.ok {
        let _ = refresh(&client, &model, true).await;
    }
    repaint();
}

async fn run(
    model: Shared,
    screen: SharedScreen,
    repaint: Repaint,
    mut commands: mpsc::UnboundedReceiver<Command>,
    instance: Option<String>,
    (transfers, file_jobs): (Transfers, mpsc::UnboundedReceiver<transfers::Job>),
) {
    let pipe = control_pipe_name(instance.as_deref());
    // Files are sent on connections of their own.
    tokio::spawn(transfers::worker(pipe.clone(), transfers, file_jobs));
    // Pictures are decoded on a thread of their own.
    let (notes_tx, mut notes) = mpsc::unbounded_channel();
    let jobs = remote::spawn_decoder(screen, repaint.clone(), notes_tx);
    // So is the sound.
    let sound = remote::spawn_sound();
    loop {
        // ---- connect -------------------------------------------------------
        let connected = async {
            let client = ControlClient::connect(&pipe, Duration::from_secs(3)).await?;
            let events = client.subscribe(REQUEST_TIMEOUT).await?;
            Ok::<_, ClientError>((Arc::new(client), events))
        }
        .await;
        let (client, mut events) = match connected {
            Ok(connected) => connected,
            Err(e) => {
                lock(&model).disconnected(e.to_string());
                repaint();
                // Commands issued while disconnected cannot be carried out.
                let retry = tokio::time::sleep(RETRY_INTERVAL);
                tokio::pin!(retry);
                loop {
                    tokio::select! {
                        () = &mut retry => break,
                        command = commands.recv() => match command {
                            None => return,
                            Some(Command::Refresh) => break,
                            Some(Command::Input { .. } | Command::Clipboard { .. }) => {}
                            Some(command) => {
                                if run_local(&model, &repaint, &instance, command).is_some() {
                                    lock(&model).notice = Some(Notice {
                                        ok: false,
                                        text: "TS Remote is not running on this computer.".to_owned(),
                                    });
                                    repaint();
                                }
                            }
                        },
                    }
                }
                continue;
            }
        };
        {
            let mut model = lock(&model);
            model.connected = true;
            model.connection_error = None;
            model.log("connected to the TS Remote service");
        }
        if let Err(e) = refresh(&client, &model, true).await {
            lock(&model).disconnected(e.to_string());
            continue;
        }
        repaint();

        // Pictures of the remote screen go straight to the decoding thread.
        let video_task = client.take_video().await.map(|mut video| {
            let jobs = jobs.clone();
            tokio::spawn(async move {
                while let Some((local_id, frame)) = video.recv().await {
                    if jobs.send(Job::Picture(local_id, frame)).is_err() {
                        break;
                    }
                }
            })
        });
        let sound_task = client.take_audio().await.map(|mut frames| {
            let (model, sound) = (model.clone(), sound.clone());
            tokio::spawn(async move {
                while let Some((local_id, _, data)) = frames.recv().await {
                    let viewed = lock(&model)
                        .viewing
                        .as_ref()
                        .is_some_and(|v| v.local_id == local_id);
                    if viewed && sound.send(SoundJob::Frame(data)).is_err() {
                        break;
                    }
                }
            })
        });
        let clipboard_task = client.take_clipboard().await.map(|mut copied| {
            let (model, repaint) = (model.clone(), repaint.clone());
            tokio::spawn(async move {
                while let Some((local_id, text)) = copied.recv().await {
                    let mut model = lock(&model);
                    if model
                        .viewing
                        .as_ref()
                        .is_some_and(|v| v.local_id == local_id)
                    {
                        model.remote_clipboard = Some(text);
                        drop(model);
                        repaint();
                    }
                }
            })
        });
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let input_task = tokio::spawn(forward_input(client.clone(), input_rx));

        // ---- serve ---------------------------------------------------------
        let mut ticker = tokio::time::interval(REFRESH_INTERVAL);
        let mut tick = 0u32;
        let mut states = HashMap::new();
        let reason = loop {
            tokio::select! {
                event = events.recv() => match event {
                    None => break "the TS Remote service closed the connection".to_owned(),
                    Some(event) => {
                        if let Some(line) = describe_event(&event, &mut states) {
                            lock(&model).log(line);
                        }
                        if matches!(event, Event::PairingChanged { active: false }) {
                            lock(&model).pairing = None;
                        }
                        match &event {
                            Event::Session(SessionEvent::VideoStopped { local_id }) => {
                                let mut model = lock(&model);
                                if model.viewing.as_ref().is_some_and(|v| v.local_id == *local_id) {
                                    let peer = model.viewing.take().map(|v| v.peer).unwrap_or_default();
                                    model.log(format!("{peer} no longer shares its screen"));
                                    // Keep the reason, if the remote device gave one.
                                    if model.notice.as_ref().is_none_or(|n| n.ok) {
                                        model.notice = Some(Notice {
                                            ok: false,
                                            text: format!("{peer} stopped sharing its screen."),
                                        });
                                    }
                                    let _ = jobs.send(Job::Reset);
                                }
                            }
                            Event::Session(SessionEvent::ScreenInfo { local_id, info }) => {
                                let mut model = lock(&model);
                                if let Some(viewing) =
                                    model.viewing.as_mut().filter(|v| v.local_id == *local_id)
                                {
                                    viewing.displays = info.displays.clone();
                                    viewing.display = info.display;
                                    viewing.cursor = info.cursor;
                                }
                            }
                            Event::Session(SessionEvent::Notice { message, .. }) => {
                                lock(&model).notice = Some(Notice {
                                    ok: false,
                                    text: message.clone(),
                                });
                            }
                            _ => {}
                        }
                    }
                },
                _ = ticker.tick() => {
                    tick = tick.wrapping_add(1);
                    if let Err(e) = refresh(&client, &model, tick.is_multiple_of(FULL_REFRESH_EVERY)).await {
                        break e.to_string();
                    }
                    // The session that is being viewed may have ended.
                    let mut model = lock(&model);
                    let ended = model.viewing.as_ref().is_some_and(|viewing| {
                        !model.sessions.iter().any(|s| {
                            s.session.local_id == viewing.local_id && !s.session.state.is_closed()
                        })
                    });
                    if ended {
                        model.viewing = None;
                        let _ = jobs.send(Job::Reset);
                    }
                },
                Some(DecodeNote::NeedKeyframe(local_id)) = notes.recv() => {
                    let wanted = lock(&model)
                        .viewing
                        .as_ref()
                        .filter(|v| v.local_id == local_id)
                        .map(|v| (v.quality, v.wanted_display));
                    if let Some((quality, display)) = wanted {
                        let client = client.clone();
                        tokio::spawn(async move {
                            let request = quality.request(local_id, display);
                            let _ = client.call(request, REQUEST_TIMEOUT).await;
                        });
                    }
                    continue;
                },
                command = commands.recv() => match command {
                    None => return,
                    Some(Command::Input { local_id, events }) => {
                        let _ = input_tx.send((local_id, Outgoing::Input(events)));
                        continue;
                    }
                    Some(Command::Clipboard { local_id, text }) => {
                        let _ = input_tx.send((local_id, Outgoing::Clipboard(text)));
                        continue;
                    }
                    Some(command) => {
                        if let Some(command) = run_local(&model, &repaint, &instance, command) {
                            tokio::spawn(execute(
                                client.clone(),
                                model.clone(),
                                repaint.clone(),
                                jobs.clone(),
                                command,
                            ));
                        }
                    }
                },
            }
            repaint();
        };
        input_task.abort();
        for task in [video_task, clipboard_task, sound_task]
            .into_iter()
            .flatten()
        {
            task.abort();
        }
        let _ = sound.send(SoundJob::Reset);
        let _ = jobs.send(Job::Reset);
        lock(&model).disconnected(reason);
        repaint();
        tokio::time::sleep(RETRY_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    use tsremote_core::config::BindMode;
    use tsremote_core::{AppPaths, Config, DataScope};
    use tsremote_service::{Daemon, DaemonOptions, RunMode};

    use super::*;

    fn unique_instance() -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        format!(
            "guitest-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        )
    }

    async fn wait_for(what: &str, backend: &Backend, check: impl Fn(&Model) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !backend.read(&check) {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The GUI backend against a real service daemon over the real pipe.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gui_backend_talks_to_a_running_service() {
        let instance = unique_instance();
        let dir = std::env::temp_dir().join(format!("tsremote-{instance}"));
        let paths = AppPaths::with_data_dir(DataScope::User, &dir, Some(&instance)).unwrap();
        let mut config = Config::default();
        config.network.bind = BindMode::Loopback;
        config.network.port = 50_300 + (std::process::id() % 500) as u16;
        config.agent.auto_start = false;

        let repaints = Arc::new(AtomicUsize::new(0));
        let counter = repaints.clone();
        let backend = Backend::spawn(Some(instance.clone()), move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        // 1. No service yet: the GUI shows that instead of failing.
        wait_for("the disconnected state", &backend, |m| {
            m.connection_error.is_some()
        })
        .await;
        assert!(!backend.read(|m| m.connected));
        backend.send(Command::StartPairing);
        wait_for("the refusal", &backend, |m| {
            m.notice.as_ref().is_some_and(|n| !n.ok)
        })
        .await;
        backend.clear_notice();

        // 2. The service starts: the GUI connects by itself.
        let daemon = Daemon::start(DaemonOptions::new(RunMode::Console, paths, config))
            .await
            .unwrap();
        wait_for("the connection", &backend, |m| {
            m.connected && m.status.is_some()
        })
        .await;
        let status = backend.read(|m| m.status.clone().unwrap());
        assert_eq!(status.device_id, daemon.device_id());
        assert_eq!(status.mode, "console");
        assert_eq!(status.bind, "loopback");
        wait_for("the listener", &backend, |m| {
            matches!(
                m.status.as_ref().map(|s| &s.listener),
                Some(ListenerView::Listening { .. })
            )
        })
        .await;

        // 3. A command changes service state and the GUI reflects it.
        backend.send(Command::StartPairing);
        wait_for("the pairing code", &backend, |m| m.pairing.is_some()).await;
        let code = backend.read(|m| m.pairing.as_ref().unwrap().0.code.clone());
        assert_eq!(code.chars().filter(char::is_ascii_digit).count(), 8);
        wait_for("pairing in the status", &backend, |m| {
            m.status.as_ref().is_some_and(|s| s.pairing.is_some())
        })
        .await;
        backend.send(Command::CancelPairing);
        wait_for("pairing to end", &backend, |m| {
            m.pairing.is_none() && m.status.as_ref().is_some_and(|s| s.pairing.is_none())
        })
        .await;

        // 4. A failing command is reported, not swallowed.
        backend.clear_notice();
        backend.send(Command::Connect {
            target: "127.0.0.1:9".into(),
            pairing_code: None,
        });
        wait_for("the error", &backend, |m| {
            m.notice.as_ref().is_some_and(|n| !n.ok)
        })
        .await;
        assert!(backend.read(|m| m.busy.is_empty()));
        assert!(backend.read(|m| m.log.iter().any(|l| l.contains("failed:"))));

        // 5. The service stops: the GUI notices and shows it.
        daemon.shutdown().await;
        wait_for("the disconnect", &backend, |m| {
            !m.connected && m.status.is_none()
        })
        .await;
        assert!(repaints.load(Ordering::SeqCst) > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
