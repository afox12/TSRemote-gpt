//! The window of TS Remote.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use tsremote_core::timeutil::format_unix_local;
use tsremote_ipc::control::{AgentView, DeviceView, ListenerView, SessionView, StatusInfo};
use tsremote_platform::clipboard::TextWatcher;
use tsremote_protocol::limits::MAX_CLIPBOARD_BYTES;
use tsremote_session::{Direction, SessionState};

use crate::backend::{Backend, Command, Quality, Viewing};
use crate::remote::{self, InputMapper, RateMeter};
use crate::transfers::TransferState;

const GREEN: Color32 = Color32::from_rgb(64, 160, 88);
const AMBER: Color32 = Color32::from_rgb(200, 140, 30);
const RED: Color32 = Color32::from_rgb(210, 72, 72);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Devices,
    Sessions,
    Paired,
    Log,
    /// The screen of the device being controlled.
    Screen,
}

pub struct App {
    backend: Backend,
    tab: Tab,
    /// Device (Tailscale node id) whose pairing form is open.
    pair_target: Option<String>,
    pair_code: String,
    manual_target: String,
    manual_code: String,
    selected_session: Option<u64>,
    message: String,
    /// Device waiting for a second click on "Revoke".
    confirm_revoke: Option<String>,
    /// Add the firewall rule when installing the service.
    install_firewall: bool,
    /// Waiting for a second click on "Uninstall".
    confirm_uninstall: bool,
    /// Device to control as soon as the service is reachable
    /// (`tsremote view <device>`).
    auto_view: Option<String>,
    /// Session whose remote screen was shown in the previous frame.
    viewed: Option<u64>,
    /// The remote picture as drawn.
    texture: Option<egui::TextureHandle>,
    /// Translates what happens over the picture into remote input.
    mapper: InputMapper,
    /// Follows the local clipboard while a remote screen is controlled.
    clipboard: Option<TextWatcher>,
    meter: RateMeter,
    /// Index of the chosen entry of [`Quality::PRESETS`].
    quality: usize,
    /// Send keyboard and mouse to the remote device (off: only watch).
    control: bool,
    /// Play the sound of the remote device.
    sound: bool,
    fullscreen: bool,
}

fn millis(micros: Option<u64>) -> String {
    match micros {
        Some(m) if m < 10_000 => format!("{:.2} ms", m as f64 / 1000.0),
        Some(m) => format!("{:.1} ms", m as f64 / 1000.0),
        None => "-".to_owned(),
    }
}

fn dot(ui: &mut egui::Ui, color: Color32, text: impl Into<String>) {
    ui.label(RichText::new("●").color(color));
    ui.label(text.into());
}

fn state_label(state: &SessionState) -> (Color32, String) {
    match state {
        SessionState::Active => (GREEN, "active".to_owned()),
        SessionState::Connecting => (AMBER, "connecting".to_owned()),
        SessionState::Reconnecting { attempt, .. } => {
            (AMBER, format!("reconnecting (attempt {attempt})"))
        }
        SessionState::AwaitingPeer { remaining_ms } => (
            AMBER,
            format!("peer disconnected ({} s left)", remaining_ms / 1000),
        ),
        SessionState::Closed { reason } => (RED, format!("closed: {reason}")),
    }
}

/// Identifier the service accepts for a tailnet device.
fn device_target(view: &DeviceView) -> String {
    if view.device.stable_id.is_empty() {
        view.device.name.clone()
    } else {
        view.device.stable_id.clone()
    }
}

impl App {
    pub fn new(backend: Backend, view: Option<String>) -> Self {
        Self {
            backend,
            tab: Tab::Devices,
            pair_target: None,
            pair_code: String::new(),
            manual_target: String::new(),
            manual_code: String::new(),
            selected_session: None,
            message: String::new(),
            confirm_revoke: None,
            install_firewall: true,
            confirm_uninstall: false,
            auto_view: view,
            viewed: None,
            texture: None,
            mapper: InputMapper::default(),
            clipboard: None,
            meter: RateMeter::default(),
            quality: Quality::DEFAULT_PRESET,
            control: true,
            sound: false,
            fullscreen: false,
        }
    }

    /// The session selected in the list, when files can be sent on it.
    fn selected_outgoing(&self) -> Option<(u64, String)> {
        let selected = self.selected_session?;
        self.backend.read(|m| {
            m.sessions
                .iter()
                .map(|s| &s.session)
                .find(|s| {
                    s.local_id == selected
                        && s.direction == Direction::Outgoing
                        && s.state.is_active()
                })
                .map(|s| (s.local_id, s.peer_name.clone()))
        })
    }

    fn quality(&self) -> Quality {
        Quality::PRESETS[self.quality.min(Quality::PRESETS.len() - 1)].1
    }

    fn header(&mut self, ui: &mut egui::Ui, status: &StatusInfo) {
        ui.horizontal_wrapped(|ui| {
            ui.heading("TS Remote");
            ui.label(format!("v{}", status.app_version));
            ui.separator();
            ui.label(format!(
                "{}  [{}]",
                status.device_name,
                status.device_id.short()
            ))
            .on_hover_text(format!(
                "Device id (compare when pairing):\n{}",
                status.fingerprint
            ));
            if status.mode == "service" {
                ui.label(RichText::new("Windows service").color(GREEN))
                    .on_hover_text("TS Remote starts with Windows and runs while nobody is logged on.");
                if self.confirm_uninstall {
                    if ui
                        .small_button(RichText::new("Really uninstall").color(RED))
                        .clicked()
                    {
                        self.backend.send(Command::UninstallService);
                        self.confirm_uninstall = false;
                    }
                    if ui.small_button("Keep").clicked() {
                        self.confirm_uninstall = false;
                    }
                } else if ui.small_button("Uninstall...").clicked() {
                    self.confirm_uninstall = true;
                }
            } else {
                ui.label(RichText::new("running for this user only").color(AMBER))
                    .on_hover_text(
                        "TS Remote stops at logoff. Install it as a Windows service to keep this computer reachable.",
                    );
                if ui.small_button("Stop").clicked() {
                    self.backend.send(Command::StopUserService);
                }
                if ui
                    .small_button("Install as service...")
                    .on_hover_text("Windows asks for administrator rights. Adds a firewall rule for Tailscale addresses.")
                    .clicked()
                {
                    self.backend.send(Command::StopUserService);
                    self.backend.send(Command::InstallService { firewall: true });
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let ts = &status.tailscale;
            if !ts.available {
                dot(
                    ui,
                    RED,
                    format!(
                        "Tailscale unavailable: {}",
                        ts.error.clone().unwrap_or_default()
                    ),
                );
            } else if ts.backend == "running" {
                dot(
                    ui,
                    GREEN,
                    format!(
                        "Tailscale: {} ({}), {} of {} devices online",
                        ts.self_name.clone().unwrap_or_default(),
                        ts.self_address.clone().unwrap_or_default(),
                        ts.peers_online,
                        ts.peers_total
                    ),
                );
            } else {
                dot(
                    ui,
                    AMBER,
                    format!("Tailscale is {}. {}", ts.backend, ts.hint),
                );
            }
            ui.separator();
            match &status.listener {
                ListenerView::Listening { addr } => dot(ui, GREEN, format!("Listening on {addr}")),
                ListenerView::Starting => dot(ui, AMBER, "Listener starting"),
                ListenerView::Waiting { reason } => {
                    dot(ui, RED, format!("Not listening: {reason}"))
                }
            }
            ui.separator();
            match &status.agent {
                AgentView::Connected { user, desktop, .. } => dot(
                    ui,
                    GREEN,
                    format!(
                        "Desktop agent: {user}, {}x{}",
                        desktop.primary_width, desktop.primary_height
                    ),
                ),
                AgentView::Starting { .. } => dot(ui, AMBER, "Desktop agent starting"),
                AgentView::NoInteractiveSession => {
                    dot(ui, AMBER, "Desktop agent: nobody is logged on")
                }
                AgentView::Disabled => dot(ui, AMBER, "Desktop agent disabled"),
                AgentView::Failed { reason } => dot(ui, RED, format!("Desktop agent: {reason}")),
            }
        });
    }

    fn pairing_box(&mut self, ui: &mut egui::Ui) {
        let pairing = self.backend.read(|m| m.pairing.clone());
        let active = self
            .backend
            .read(|m| m.status.as_ref().and_then(|s| s.pairing));
        ui.group(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Let another device pair with this one:");
                match (pairing, active) {
                    (Some((started, expires)), _) => {
                        ui.label(RichText::new(&started.code).monospace().size(22.0).strong());
                        let left = expires.saturating_duration_since(Instant::now()).as_secs();
                        ui.label(format!("valid {}:{:02}", left / 60, left % 60));
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(started.code.replace(' ', ""));
                        }
                        if ui.button("Stop").clicked() {
                            self.backend.send(Command::CancelPairing);
                        }
                    }
                    (None, Some(view)) => {
                        ui.label(format!(
                            "pairing is active ({} attempt(s) left); the code is shown where it was requested",
                            view.attempts_left
                        ));
                        if ui.button("Stop").clicked() {
                            self.backend.send(Command::CancelPairing);
                        }
                        if ui.button("New code").clicked() {
                            self.backend.send(Command::StartPairing);
                        }
                    }
                    (None, None) => {
                        if ui.button("Allow pairing").clicked() {
                            self.backend.send(Command::StartPairing);
                        }
                        ui.weak("Shows a one-time code to type on the other device.");
                    }
                }
            });
        });
    }

    fn devices_tab(&mut self, ui: &mut egui::Ui) {
        self.pairing_box(ui);
        ui.add_space(6.0);
        let (devices, error) = self
            .backend
            .read(|m| (m.devices.clone(), m.devices_error.clone()));
        // Sessions this device opened; their remote screen can be shown.
        let outgoing: Vec<u64> = self.backend.read(|m| {
            m.sessions
                .iter()
                .filter(|s| {
                    s.session.direction == Direction::Outgoing && s.session.state.is_active()
                })
                .map(|s| s.session.local_id)
                .collect()
        });
        let quality = self.quality();
        if let Some(error) = error {
            ui.colored_label(RED, format!("The device list is unavailable: {error}"));
        }
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .max_height(ui.available_height() - 70.0)
            .show(ui, |ui| {
                egui::Grid::new("devices")
                    .striped(true)
                    .num_columns(7)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for title in [
                            "Device",
                            "Address",
                            "OS",
                            "Status",
                            "Tailscale path",
                            "Paired",
                            "",
                        ] {
                            ui.strong(title);
                        }
                        ui.end_row();
                        for view in &devices {
                            let d = &view.device;
                            ui.label(&d.name).on_hover_text(&d.dns_name);
                            ui.monospace(
                                d.preferred_address()
                                    .map(|a| a.to_string())
                                    .unwrap_or_else(|| "-".into()),
                            );
                            ui.label(&d.os);
                            if d.is_self {
                                ui.label("this device");
                            } else if d.key_expired {
                                ui.colored_label(RED, "key expired");
                            } else if d.online {
                                ui.colored_label(GREEN, "online");
                            } else {
                                ui.weak(match d.last_seen_unix {
                                    Some(seen) => {
                                        format!("offline since {}", format_unix_local(seen))
                                    }
                                    None => "offline".to_owned(),
                                });
                            }
                            ui.label(if d.is_self {
                                "-".to_owned()
                            } else {
                                d.path.to_string()
                            });
                            ui.label(match (d.is_self, view.paired, view.incoming_allowed) {
                                (true, ..) => "-",
                                (_, false, _) => "no",
                                (_, true, true) => "yes, may connect here",
                                (_, true, false) => "yes",
                            });
                            ui.horizontal(|ui| {
                                if d.is_self {
                                    return;
                                }
                                let target = device_target(view);
                                if let Some(local_id) = view.session_local_id {
                                    ui.label(view.session_state.clone().unwrap_or_default());
                                    if view.paired
                                        && ui
                                            .button(RichText::new("Remote control").strong())
                                            .clicked()
                                    {
                                        self.backend.send(if outgoing.contains(&local_id) {
                                            Command::StartVideo { local_id, quality }
                                        } else {
                                            // That session was opened by the other device.
                                            Command::Control {
                                                target: target.clone(),
                                                quality,
                                            }
                                        });
                                    }
                                    if ui.button("Disconnect").clicked() {
                                        self.backend.send(Command::Disconnect { local_id });
                                    }
                                } else if view.paired {
                                    if ui
                                        .add_enabled(
                                            d.online,
                                            egui::Button::new(
                                                RichText::new("Remote control").strong(),
                                            ),
                                        )
                                        .on_hover_text(
                                            "Connect and show the screen of this device.",
                                        )
                                        .clicked()
                                    {
                                        self.backend.send(Command::Control {
                                            target: target.clone(),
                                            quality,
                                        });
                                    }
                                    if ui
                                        .add_enabled(d.online, egui::Button::new("Connect"))
                                        .clicked()
                                    {
                                        self.backend.send(Command::Connect {
                                            target: target.clone(),
                                            pairing_code: None,
                                        });
                                    }
                                    if ui
                                        .add_enabled(d.online, egui::Button::new("Ping"))
                                        .clicked()
                                    {
                                        self.backend.send(Command::Ping {
                                            target: target.clone(),
                                        });
                                    }
                                }
                                if self.pair_target.as_deref() == Some(target.as_str()) {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.pair_code)
                                            .hint_text("code")
                                            .desired_width(90.0),
                                    );
                                    if ui.button("Pair and connect").clicked()
                                        && !self.pair_code.trim().is_empty()
                                    {
                                        self.backend.send(Command::Connect {
                                            target: target.clone(),
                                            pairing_code: Some(self.pair_code.trim().to_owned()),
                                        });
                                        self.pair_target = None;
                                        self.pair_code.clear();
                                    }
                                    if ui.button("Cancel").clicked() {
                                        self.pair_target = None;
                                    }
                                } else if view.session_local_id.is_none()
                                    && ui
                                        .add_enabled(
                                            d.online,
                                            egui::Button::new(if view.paired {
                                                "Pair again"
                                            } else {
                                                "Pair..."
                                            }),
                                        )
                                        .clicked()
                                {
                                    self.pair_target = Some(target);
                                    self.pair_code.clear();
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Connect to:");
            ui.add(
                egui::TextEdit::singleline(&mut self.manual_target)
                    .hint_text("name or address")
                    .desired_width(190.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.manual_code)
                    .hint_text("pairing code (optional)")
                    .desired_width(150.0),
            );
            let target = self.manual_target.trim().to_owned();
            if ui
                .add_enabled(!target.is_empty(), egui::Button::new("Connect"))
                .clicked()
            {
                let code = self.manual_code.trim();
                self.backend.send(Command::Connect {
                    target,
                    pairing_code: (!code.is_empty()).then(|| code.to_owned()),
                });
                self.manual_code.clear();
            }
        });
    }

    fn sessions_tab(&mut self, ui: &mut egui::Ui) {
        let sessions: Vec<SessionView> = self.backend.read(|m| m.sessions.clone());
        let quality = self.quality();
        if sessions.is_empty() {
            ui.weak("No sessions. Connect to a paired device from the Devices tab.");
            return;
        }
        if self
            .selected_session
            .is_none_or(|id| !sessions.iter().any(|s| s.session.local_id == id))
        {
            self.selected_session = sessions.first().map(|s| s.session.local_id);
        }
        egui::Grid::new("sessions")
            .striped(true)
            .num_columns(9)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for title in [
                    "",
                    "Peer",
                    "Direction",
                    "State",
                    "RTT",
                    "RTT avg",
                    "Tailscale path",
                    "Reconnects",
                    "",
                ] {
                    ui.strong(title);
                }
                ui.end_row();
                for view in &sessions {
                    let s = &view.session;
                    ui.radio_value(
                        &mut self.selected_session,
                        Some(s.local_id),
                        s.local_id.to_string(),
                    );
                    ui.label(if s.peer_name.is_empty() {
                        s.peer_device_id.short()
                    } else {
                        s.peer_name.clone()
                    })
                    .on_hover_text(format!(
                        "Device id: {}\nRemote: {}",
                        s.peer_device_id.fingerprint(),
                        s.remote_addr.map(|a| a.to_string()).unwrap_or_default()
                    ));
                    ui.label(format!("{:?}", s.direction).to_lowercase());
                    let (color, text) = state_label(&s.state);
                    ui.colored_label(
                        color,
                        format!(
                            "{text}{}",
                            if s.resumed && s.state.is_active() {
                                " (resumed)"
                            } else {
                                ""
                            }
                        ),
                    );
                    ui.monospace(millis(s.rtt.last_micros));
                    ui.monospace(millis(s.rtt.avg_micros));
                    ui.label(view.path.to_string());
                    ui.label(s.reconnects.to_string());
                    ui.horizontal(|ui| {
                        if s.direction == Direction::Outgoing
                            && s.state.is_active()
                            && ui.button("View screen").clicked()
                        {
                            self.backend.send(Command::StartVideo {
                                local_id: s.local_id,
                                quality,
                            });
                        }
                        if s.direction == Direction::Outgoing
                            && s.state.is_active()
                            && ui.button("Send files...").clicked()
                        {
                            self.backend
                                .transfers()
                                .pick(s.local_id, format!("Send files to {}", s.peer_name));
                        }
                        if ui.button("Disconnect").clicked() {
                            self.backend.send(Command::Disconnect {
                                local_id: s.local_id,
                            });
                        }
                    });
                    ui.end_row();
                }
            });
        ui.separator();
        if let Some(local_id) = self.selected_session {
            ui.horizontal(|ui| {
                ui.label(format!("Message on session {local_id}:"));
                let edit =
                    ui.add(egui::TextEdit::singleline(&mut self.message).desired_width(360.0));
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Send").clicked() || enter) && !self.message.is_empty() {
                    self.backend.send(Command::SendText {
                        local_id,
                        text: std::mem::take(&mut self.message),
                    });
                }
            });
            ui.weak("Received messages appear in the Log tab.");
        }
        ui.add_space(6.0);
        self.transfers_strip(ui);
    }

    /// Sends keyboard and mouse events to the device whose screen is shown.
    fn send_input(&self, local_id: u64, events: Vec<tsremote_protocol::input::InputEvent>) {
        if !events.is_empty() {
            self.backend.send(Command::Input { local_id, events });
        }
    }

    /// Lets go of every key and button that is held down on the remote
    /// device.
    fn release_remote_input(&mut self, local_id: u64) {
        if self.mapper.holds_anything() {
            let events = self.mapper.release_all();
            self.send_input(local_id, events);
        }
    }

    /// Follows the remote screen being shown: opens its tab when it appears
    /// and tidies up when it goes away.
    fn follow_viewing(&mut self, ui: &egui::Ui, viewing: Option<&Viewing>) {
        let current = viewing.map(|v| v.local_id);
        if current == self.viewed {
            return;
        }
        self.viewed = current;
        self.mapper = InputMapper::default();
        self.meter = RateMeter::default();
        self.texture = None;
        self.clipboard = None;
        match current {
            Some(local_id) => {
                self.tab = Tab::Screen;
                // With both ends on this computer the sound would be
                // captured again and again, so it starts switched off.
                let same_computer = self.backend.read(|m| {
                    m.sessions
                        .iter()
                        .find(|s| s.session.local_id == local_id)
                        .and_then(|s| s.session.remote_addr)
                        .is_some_and(|addr| addr.ip().is_loopback())
                });
                self.sound = !same_computer;
                if self.sound {
                    self.backend.send(Command::SetAudio {
                        local_id,
                        enabled: true,
                    });
                }
            }
            None => {
                if self.tab == Tab::Screen {
                    self.tab = Tab::Devices;
                }
                if self.fullscreen {
                    self.fullscreen = false;
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
            }
        }
    }

    /// Queues files for the device of a session, or says why not.
    fn send_files(&mut self, target: Option<(u64, String)>, paths: Vec<PathBuf>) {
        match target {
            Some((local_id, peer)) => {
                self.backend
                    .notify(true, format!("Sending {} file(s) to {peer}.", paths.len()));
                self.backend.transfers().enqueue(local_id, paths);
            }
            None => self.backend.notify(
                false,
                "Connect to a device first; files are sent to the device you control.",
            ),
        }
    }

    /// The files on their way: one line each, with progress.
    fn transfers_strip(&mut self, ui: &mut egui::Ui) {
        let transfers = self.backend.transfers().snapshot();
        if transfers.is_empty() {
            return;
        }
        let megabytes = |bytes: u64| bytes as f64 / 1_048_576.0;
        // The newest few; the rest is history.
        let shown = transfers.len().saturating_sub(4);
        for transfer in &transfers[shown..] {
            ui.horizontal(|ui| {
                ui.label(&transfer.name);
                match &transfer.state {
                    TransferState::Waiting => {
                        ui.weak("waiting");
                    }
                    TransferState::Sending => {
                        let fraction = if transfer.size == 0 {
                            0.0
                        } else {
                            transfer.sent as f32 / transfer.size as f32
                        };
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .desired_width(160.0)
                                .show_percentage(),
                        );
                        ui.weak(format!(
                            "{:.1} of {:.1} MB",
                            megabytes(transfer.sent),
                            megabytes(transfer.size)
                        ));
                    }
                    TransferState::Done(answer) => {
                        ui.colored_label(GREEN, answer);
                    }
                    TransferState::Failed(reason) => {
                        ui.colored_label(RED, format!("not sent: {reason}"));
                    }
                }
                if !transfer.state.is_finished() && ui.small_button("Cancel").clicked() {
                    self.backend.transfers().cancel(transfer.id);
                }
            });
        }
        if transfers.iter().any(|t| t.state.is_finished())
            && ui.small_button("Clear list").clicked()
        {
            self.backend.transfers().clear_finished();
        }
        ui.separator();
    }

    fn screen_tab(&mut self, ui: &mut egui::Ui, viewing: &Viewing) {
        let local_id = viewing.local_id;
        let info = self
            .backend
            .screen_info()
            .filter(|info| info.local_id == local_id);

        ui.horizontal_wrapped(|ui| {
            ui.strong(&viewing.peer);
            if let Some(info) = &info {
                self.meter.update(info.pictures, info.bytes);
                if info.width > 0 {
                    ui.weak(format!(
                        "{}x{}   {:.0} fps   {:.0} kbit/s",
                        info.width, info.height, self.meter.fps, self.meter.kbps
                    ));
                }
            }
            ui.separator();
            let current = Quality::PRESETS
                .iter()
                .find(|(_, quality)| *quality == viewing.quality)
                .map_or("Custom", |(name, _)| *name);
            egui::ComboBox::from_id_salt("quality")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for (index, (name, quality)) in Quality::PRESETS.iter().enumerate() {
                        if ui
                            .selectable_label(*quality == viewing.quality, *name)
                            .clicked()
                            && *quality != viewing.quality
                        {
                            self.quality = index;
                            self.backend.send(Command::StartVideo {
                                local_id,
                                quality: *quality,
                            });
                        }
                    }
                });
            if ui
                .checkbox(&mut self.control, "Control")
                .on_hover_text(
                    "Off: only watch. On: what you type and click here goes to the remote device, and copied text is shared between the two clipboards.",
                )
                .changed()
                && !self.control
            {
                self.release_remote_input(local_id);
            }
            // Another display of the remote device.
            if viewing.displays.len() > 1 {
                let label = |index: usize, display: &tsremote_protocol::message::DisplayDesc| {
                    format!(
                        "Display {} ({}x{}{})",
                        index + 1,
                        display.width,
                        display.height,
                        if display.primary { ", main" } else { "" }
                    )
                };
                let shown = usize::from(viewing.display);
                let current = viewing
                    .displays
                    .get(shown)
                    .map_or_else(|| format!("Display {}", shown + 1), |d| label(shown, d));
                egui::ComboBox::from_id_salt("display")
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        for (index, display) in viewing.displays.iter().enumerate() {
                            if ui
                                .selectable_label(index == shown, label(index, display))
                                .clicked()
                                && index != shown
                            {
                                self.release_remote_input(local_id);
                                self.backend.send(Command::SelectDisplay {
                                    local_id,
                                    display: index as u8,
                                });
                            }
                        }
                    });
            }
            if ui
                .checkbox(&mut self.sound, "Sound")
                .on_hover_text("Hear what the remote device plays. Starts switched off when both ends are this computer, where the sound would feed back into itself.")
                .changed()
            {
                self.backend.send(Command::SetAudio {
                    local_id,
                    enabled: self.sound,
                });
            }
            ui.add_enabled_ui(self.control, |ui| {
                ui.menu_button("Send keys", |ui| {
                    // Combinations that Windows keeps for this computer.
                    let combinations: [(&str, &[u16]); 6] = [
                        ("Windows key", &[remote::VK_LWIN]),
                        ("Alt + Tab", &[remote::VK_ALT_L, remote::VK_TAB]),
                        ("Alt + F4", &[remote::VK_ALT_L, remote::VK_F4]),
                        (
                            "Ctrl + Shift + Esc (Task Manager)",
                            &[remote::VK_CONTROL_L, remote::VK_SHIFT_L, remote::VK_ESCAPE],
                        ),
                        ("Windows + D (show desktop)", &[remote::VK_LWIN, 0x44]),
                        ("Print Screen", &[remote::VK_SNAPSHOT]),
                    ];
                    for (name, keys) in combinations {
                        if ui.button(name).clicked() {
                            self.send_input(local_id, remote::chord(keys));
                            ui.close();
                        }
                    }
                });
            });
            if ui
                .selectable_label(self.fullscreen, "Full screen")
                .clicked()
            {
                self.fullscreen = !self.fullscreen;
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            }
            if ui
                .button("Send files...")
                .on_hover_text("Files are saved in the Downloads\\TS Remote folder of the remote device. You can also drop files on this window.")
                .clicked()
            {
                self.backend
                    .transfers()
                    .pick(local_id, format!("Send files to {}", viewing.peer));
            }
            if ui.button("Stop viewing").clicked() {
                self.release_remote_input(local_id);
                self.backend.send(Command::StopVideo { local_id });
            }
        });
        self.transfers_strip(ui);

        // The newest picture becomes the texture that is drawn.
        if let Some((picture_of, image)) = self.backend.take_picture()
            && picture_of == local_id
        {
            match &mut self.texture {
                Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ui.ctx().load_texture(
                        "remote-screen",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }

        let (area, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0.0, Color32::from_gray(16));
        let Some(texture) = &self.texture else {
            let text = match info.and_then(|info| info.error) {
                Some(error) => format!("The picture cannot be shown: {error}"),
                None => "Waiting for the first picture...".to_owned(),
            };
            painter.text(
                area.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(16.0),
                Color32::from_gray(190),
            );
            return;
        };
        // As large as fits, keeping the shape of the remote display.
        let size = texture.size_vec2();
        let scale = (area.width() / size.x).min(area.height() / size.y);
        let picture = egui::Rect::from_center_size(area.center(), size * scale);
        painter.image(
            texture.id(),
            picture,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        if !self.control {
            // Watching only: nothing is exchanged with the remote device.
            self.clipboard = None;
            let _ = self.backend.take_remote_clipboard();
            return;
        }
        // The clipboards follow each other. Text copied here is sent before
        // this frame's keys, so that a Ctrl+V finds it there.
        let watcher = self
            .clipboard
            .get_or_insert_with(|| TextWatcher::new(MAX_CLIPBOARD_BYTES));
        if let Some(text) = self.backend.take_remote_clipboard() {
            let _ = watcher.apply(&text);
        }
        if let Some(text) = watcher.poll() {
            self.backend.send(Command::Clipboard { local_id, text });
        }
        // The pointer takes the shape it has on the remote device.
        if response.hovered() {
            ui.ctx()
                .set_cursor_icon(remote::cursor_icon(viewing.cursor));
        }
        // The picture keeps the keyboard: Tab, arrows and Escape belong to
        // the remote device and must not move the focus in this window.
        ui.memory_mut(|memory| {
            memory.request_focus(response.id);
            memory.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
        let events = ui.input(|input| input.events.clone());
        let events = self.mapper.translate(&events, picture);
        self.send_input(local_id, events);
    }

    fn paired_tab(&mut self, ui: &mut egui::Ui) {
        let trusted = self.backend.read(|m| m.trusted.clone());
        if trusted.is_empty() {
            ui.weak("No paired devices yet.");
            return;
        }
        egui::Grid::new("paired")
            .striped(true)
            .num_columns(6)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for title in [
                    "Device",
                    "Device id",
                    "Tailscale node",
                    "Paired",
                    "Last seen",
                    "May connect to this device",
                ] {
                    ui.strong(title);
                }
                ui.end_row();
                for device in &trusted {
                    let id = device.device_id.to_hex();
                    ui.label(&device.name);
                    ui.monospace(device.device_id.short())
                        .on_hover_text(&device.fingerprint);
                    ui.label(device.tailscale_name.clone().unwrap_or_else(|| "-".into()));
                    ui.label(format_unix_local(device.paired_at_unix));
                    ui.label(format_unix_local(device.last_seen_unix));
                    ui.horizontal(|ui| {
                        let mut allowed = device.incoming_allowed;
                        if ui.checkbox(&mut allowed, "").changed() {
                            self.backend.send(Command::SetIncomingAllowed {
                                device: id.clone(),
                                allowed,
                            });
                        }
                        if self.confirm_revoke.as_deref() == Some(id.as_str()) {
                            if ui
                                .button(RichText::new("Really revoke").color(RED))
                                .clicked()
                            {
                                self.backend.send(Command::Revoke { device: id.clone() });
                                self.confirm_revoke = None;
                            }
                            if ui.button("Keep").clicked() {
                                self.confirm_revoke = None;
                            }
                        } else if ui.button("Revoke").clicked() {
                            self.confirm_revoke = Some(id);
                        }
                    });
                    ui.end_row();
                }
            });
    }

    fn log_tab(&self, ui: &mut egui::Ui) {
        let lines: Vec<String> = self.backend.read(|m| m.log.iter().cloned().collect());
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &lines {
                    ui.monospace(line);
                }
            });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Countdowns and "x s left" texts need a steady refresh.
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        let (connected, error, status) = self
            .backend
            .read(|m| (m.connected, m.connection_error.clone(), m.status.clone()));
        if connected
            && status.is_some()
            && let Some(target) = self.auto_view.take()
        {
            let quality = self.quality();
            self.backend.send(Command::Control { target, quality });
        }
        let viewing = self.backend.read(|m| m.viewing.clone());
        self.follow_viewing(ui, viewing.as_ref());
        // Files dropped on the window go to the device that is controlled,
        // or else to the session selected in the list.
        let dropped: Vec<PathBuf> = ui.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            let target = viewing
                .as_ref()
                .map(|v| (v.local_id, v.peer.clone()))
                .or_else(|| self.selected_outgoing());
            self.send_files(target, dropped);
        }
        // Keys must not stay pressed on the remote device while its
        // picture is not in front.
        if let Some(viewing) = &viewing
            && self.tab != Tab::Screen
        {
            self.release_remote_input(viewing.local_id);
        }
        // In full screen the remote picture gets the whole window.
        let immersive = self.fullscreen && self.tab == Tab::Screen && viewing.is_some();
        let mut chrome = !immersive;

        egui::Panel::top("header").show_collapsible(ui, &mut chrome, |ui| {
            ui.add_space(4.0);
            match &status {
                Some(status) => self.header(ui, status),
                None => {
                    ui.heading("TS Remote");
                }
            }
            ui.add_space(4.0);
        });

        egui::Panel::bottom("footer").show_collapsible(ui, &mut chrome, |ui| {
            let (busy, notice) = self.backend.read(|m| (m.busy.clone(), m.notice.clone()));
            ui.horizontal_wrapped(|ui| {
                if let Some(label) = busy.first() {
                    ui.spinner();
                    ui.label(label);
                } else if let Some(notice) = notice {
                    ui.colored_label(if notice.ok { GREEN } else { RED }, &notice.text);
                    if ui.small_button("x").clicked() {
                        self.backend.clear_notice();
                    }
                } else {
                    ui.weak("Ready.");
                }
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            if !connected || status.is_none() {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    ui.heading("TS Remote is not running on this computer");
                    ui.add_space(8.0);
                    ui.weak(error.unwrap_or_else(|| "Connecting...".to_owned()));
                    ui.add_space(16.0);
                    if ui
                        .add_sized([320.0, 34.0], egui::Button::new("Start TS Remote"))
                        .on_hover_text(
                            "Runs in the background for the current user. No administrator rights needed.",
                        )
                        .clicked()
                    {
                        self.backend.send(Command::StartUserService);
                    }
                    ui.add_space(14.0);
                    ui.label(
                        "To keep this computer reachable after a restart and while nobody is logged on:",
                    );
                    ui.add_space(4.0);
                    ui.checkbox(
                        &mut self.install_firewall,
                        "Allow incoming connections in Windows Firewall (Tailscale addresses only)",
                    );
                    if ui
                        .add_sized(
                            [320.0, 30.0],
                            egui::Button::new("Install as Windows service..."),
                        )
                        .on_hover_text("Windows asks for administrator rights.")
                        .clicked()
                    {
                        self.backend.send(Command::InstallService {
                            firewall: self.install_firewall,
                        });
                    }
                    ui.add_space(12.0);
                    if ui.button("Try again").clicked() {
                        self.backend.send(Command::Refresh);
                    }
                });
                return;
            }
            ui.horizontal(|ui| {
                let counts = self
                    .backend
                    .read(|m| (m.devices.len(), m.sessions.len(), m.trusted.len()));
                ui.selectable_value(
                    &mut self.tab,
                    Tab::Devices,
                    format!("Devices ({})", counts.0),
                );
                ui.selectable_value(
                    &mut self.tab,
                    Tab::Sessions,
                    format!("Sessions ({})", counts.1),
                );
                ui.selectable_value(
                    &mut self.tab,
                    Tab::Paired,
                    format!("Paired devices ({})", counts.2),
                );
                ui.selectable_value(&mut self.tab, Tab::Log, "Log");
                if let Some(viewing) = &viewing {
                    ui.selectable_value(
                        &mut self.tab,
                        Tab::Screen,
                        RichText::new(format!("Screen: {}", viewing.peer)).strong(),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        self.backend.send(Command::Refresh);
                    }
                });
            });
            ui.separator();
            match self.tab {
                Tab::Devices => self.devices_tab(ui),
                Tab::Sessions => self.sessions_tab(ui),
                Tab::Paired => self.paired_tab(ui),
                Tab::Log => self.log_tab(ui),
                Tab::Screen => match &viewing {
                    Some(viewing) => self.screen_tab(ui, viewing),
                    None => self.tab = Tab::Devices,
                },
            }
        });
    }
}
