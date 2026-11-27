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
use tsremote_session::{Direction, SessionEvent};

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
        self.busy.clear();
    }
}

type Shared = Arc<Mutex<Model>>;
type Repaint = Arc<dyn Fn() + Send + Sync>;

fn lock(model: &Shared) -> MutexGuard<'_, Model> {
    model
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Handle used by the user interface.
#[derive(Clone)]
pub struct Backend {
    model: Shared,
    commands: mpsc::UnboundedSender<Command>,
}

impl Backend {
    /// Starts the background thread. `repaint` is called whenever the model
    /// changed.
    pub fn spawn(instance: Option<String>, repaint: impl Fn() + Send + Sync + 'static) -> Self {
        let model: Shared = Arc::new(Mutex::new(Model::default()));
        let (commands, receiver) = mpsc::unbounded_channel();
        let (thread_model, repaint): (Shared, Repaint) = (model.clone(), Arc::new(repaint));
        std::thread::Builder::new()
            .name("tsremote-gui-backend".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => runtime.block_on(run(thread_model, repaint, receiver, instance)),
                    Err(e) => lock(&thread_model).connection_error = Some(e.to_string()),
                }
            })
            .expect("cannot start the backend thread");
        Self { model, commands }
    }

    /// Reads the model.
    pub fn read<T>(&self, f: impl FnOnce(&Model) -> T) -> T {
        f(&lock(&self.model))
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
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

async fn execute(client: Arc<ControlClient>, model: Shared, repaint: Repaint, command: Command) {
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
        Command::StartUserService | Command::InstallService { .. } | Command::UninstallService => {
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
    repaint: Repaint,
    mut commands: mpsc::UnboundedReceiver<Command>,
    instance: Option<String>,
) {
    let pipe = control_pipe_name(instance.as_deref());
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
                    }
                },
                _ = ticker.tick() => {
                    tick = tick.wrapping_add(1);
                    if let Err(e) = refresh(&client, &model, tick.is_multiple_of(FULL_REFRESH_EVERY)).await {
                        break e.to_string();
                    }
                },
                command = commands.recv() => match command {
                    None => return,
                    Some(command) => {
                        if let Some(command) = run_local(&model, &repaint, &instance, command) {
                            tokio::spawn(execute(client.clone(), model.clone(), repaint.clone(), command));
                        }
                    }
                },
            }
            repaint();
        };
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
