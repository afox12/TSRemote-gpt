//! Windows platform layer for TS Remote.
//!
//! Everything that calls the Win32 API directly lives here, so that the rest
//! of the workspace stays free of `unsafe` code:
//!
//! * [`clipboard`] - the text clipboard of the current session;
//! * [`dpapi`] - protecting secrets at rest with the Data Protection API;
//! * [`security`] - security descriptors, token and SID queries;
//! * [`fs_security`] - ownership checks and access control of directories;
//! * [`pipe`] - named pipes with explicit access control and peer identity;
//! * [`process`] - process queries;
//! * [`session`] - interactive sessions and starting a process inside one;
//! * [`display`] - desktop metrics of the current session;
//! * [`shell`] - known folders and the file picker;
//! * [`service`] - managing the Windows service through the SCM.

#[cfg(not(windows))]
compile_error!("TS Remote targets Windows 10/11 only");

pub mod autostart;
pub mod clipboard;
pub mod console;
pub mod desktop;
pub mod display;
pub mod display_mode;
pub mod dpapi;
pub mod elevate;
pub mod error;
pub mod fs_security;
pub mod instance;
pub mod keyboard;
pub mod pipe;
pub mod power;
pub mod process;
pub mod security;
pub mod service;
pub mod session;
pub mod shell;
pub mod tray;
mod util;
pub mod virtual_display;

pub use error::{PlatformError, Result};
