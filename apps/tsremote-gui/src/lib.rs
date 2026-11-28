//! The window of TS Remote.
//!
//! This crate is a library: the window is shown by `tsremote.exe` when it is
//! started without arguments (a double-click). The window is a client of the
//! TS Remote service - it shows what the service knows and sends it commands
//! over the local control pipe. Closing the window does not end any session.

mod app;
mod backend;
mod home;
mod keyboard;
mod local;
mod microphone;
mod remote;
mod settings;
mod startup;
mod theme;
mod transfers;

use eframe::egui;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;
use tsremote_platform::tray::{TrayEvent, TrayIcon};

type StartupResult = Result<Option<String>, String>;

/// Keeps startup and UAC work off the UI thread. The backend and optional
/// automatic remote view are created only after service preparation ends.
struct StartingWindow {
    app: Option<app::App>,
    startup: Receiver<StartupResult>,
    instance: Option<String>,
    view: Option<String>,
    tray: Option<TrayIcon>,
    tray_error: Option<String>,
    quitting: bool,
}

impl StartingWindow {
    fn new(
        ctx: &egui::Context,
        instance: Option<String>,
        view: Option<String>,
        background: bool,
    ) -> Self {
        let repaint = ctx.clone();
        let (tray, tray_error) = match TrayIcon::new(move || repaint.request_repaint()) {
            Ok(tray) => (Some(tray), None),
            Err(error) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                (
                    None,
                    Some(format!("无法创建托盘图标，窗口保持可见：{error}")),
                )
            }
        };
        let (ready, startup) = mpsc::channel();
        if instance.is_some() {
            let _ = ready.send(Ok(None));
        } else {
            let ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("tsremote-service-startup".to_owned())
                .spawn(move || {
                    let result = if background {
                        startup::ensure_background()
                    } else {
                        startup::ensure_service(None)
                    };
                    let _ = ready.send(result);
                    ctx.request_repaint();
                });
        }
        Self {
            app: None,
            startup,
            instance,
            view,
            tray,
            tray_error,
            quitting: false,
        }
    }

    fn open_app(&mut self, ctx: &egui::Context, result: StartupResult) {
        let repaint = ctx.clone();
        let backend =
            backend::Backend::spawn(self.instance.clone(), move || repaint.request_repaint());
        let preferences =
            settings::Preferences::load(self.instance.as_deref()).unwrap_or_else(|error| {
                backend.notify(false, format!("无法读取窗口设置：{error}"));
                settings::Preferences::default()
            });
        match result {
            Ok(Some(message)) => backend.notify(true, message),
            Err(message) => backend.notify(false, message),
            Ok(None) => {}
        }
        if let Some(error) = self.tray_error.take() {
            backend.notify(false, error);
        }
        self.app = Some(app::App::new(
            backend,
            self.view.take(),
            self.instance.clone(),
            preferences,
        ));
        if let Some(app) = &mut self.app {
            app.set_tray_available(self.tray.is_some());
        }
    }
}

impl eframe::App for StartingWindow {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        while let Some(event) = self.tray.as_ref().and_then(|tray| tray.try_event()) {
            match event {
                TrayEvent::Show => {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::Quit => {
                    self.quitting = true;
                    self.app = None;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if self.quitting {
            return;
        }
        if ui.ctx().input(|i| i.viewport().close_requested())
            && self.tray.is_some()
            && self.app.as_ref().is_none_or(|app| app.close_to_tray())
        {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if self.app.is_none() {
            match self.startup.try_recv() {
                Ok(result) => self.open_app(ui.ctx(), result),
                Err(TryRecvError::Disconnected) => self.open_app(
                    ui.ctx(),
                    Err("无法启动 Windows 服务准备流程，请重新打开 TS Remote。".to_owned()),
                ),
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(app) = &mut self.app {
            eframe::App::ui(app, ui, frame);
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            egui::CentralPanel::default().show(ui, |ui| {
                ui.add_space(80.0);
                ui.vertical_centered(|ui| {
                    ui.heading("正在准备 TS Remote…");
                    ui.add_space(12.0);
                    ui.spinner();
                    ui.label("正在检查本机后台，兼容的运行后台会直接复用。");
                    ui.label("安装、启动或必要更新时，可能需要本机 Windows 管理员授权。");
                });
            });
        }
    }
}

/// Opens the window and runs until it is closed.
///
/// `instance` selects the service instance to talk to (development).
/// With `view`, the window connects to that device and shows its screen as
/// soon as the service is reachable.
pub fn run(instance: Option<String>, view: Option<String>) -> eframe::Result {
    run_with_background(instance, view, false)
}

/// Sign-in startup remains silent and never requests administrator rights.
pub fn run_with_background(
    instance: Option<String>,
    view: Option<String>,
    background: bool,
) -> eframe::Result {
    let title = match &instance {
        Some(instance) => format!("TS Remote [{instance}]"),
        None => "TS Remote".to_owned(),
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_visible(!background)
            .with_inner_size([1200.0, 760.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "TS Remote",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(StartingWindow::new(
                &cc.egui_ctx,
                instance,
                view,
                background,
            )))
        }),
    )
}
