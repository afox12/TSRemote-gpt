//! The window of TS Remote.
//!
//! This crate is a library: the window is shown by `tsremote.exe` when it is
//! started without arguments (a double-click). The window is a client of the
//! TS Remote service - it shows what the service knows and sends it commands
//! over the local control pipe. Closing the window does not end any session.

mod app;
mod backend;
mod local;
mod remote;
mod transfers;

use eframe::egui;

/// Opens the window and runs until it is closed.
///
/// `instance` selects the service instance to talk to (development).
/// With `view`, the window connects to that device and shows its screen as
/// soon as the service is reachable.
pub fn run(instance: Option<String>, view: Option<String>) -> eframe::Result {
    let title = match &instance {
        Some(instance) => format!("TS Remote [{instance}]"),
        None => "TS Remote".to_owned(),
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([1040.0, 620.0])
            .with_min_inner_size([760.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "TS Remote",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let backend = backend::Backend::spawn(instance, move || ctx.request_repaint());
            Ok(Box::new(app::App::new(backend, view)))
        }),
    )
}
