//! `tsremote-gui.exe` - the graphical user interface of TS Remote.
//!
//! The window is a client of the TS Remote service: it shows what the
//! service knows and sends it commands over the local control pipe. Closing
//! the window does not end any session.

// No console window for release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;

use eframe::egui;
use tsremote_core::paths::{instance_from_env, validate_instance_name};

/// Reads `--instance <name>`; everything else is ignored.
fn instance_argument() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--instance" {
            return args.next();
        }
        if let Some(value) = arg.strip_prefix("--instance=") {
            return Some(value.to_owned());
        }
    }
    None
}

fn main() -> eframe::Result {
    let instance = instance_argument()
        .filter(|name| validate_instance_name(name).is_ok())
        .or_else(|| instance_from_env().ok().flatten());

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
            Ok(Box::new(app::App::new(backend)))
        }),
    )
}
