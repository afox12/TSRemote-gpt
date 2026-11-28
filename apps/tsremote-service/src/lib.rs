//! TS Remote background service.
//!
//! The service owns everything that must keep running without a logged-on
//! user: the device identity, the list of trusted devices, the QUIC listener
//! and all sessions. It never touches a desktop itself (it runs in session 0);
//! work that needs one is delegated to the desktop agent it supervises.
//!
//! This crate is a library. The process is `tsremote.exe`, which hosts the
//! daemon when it is started with `service run` (by Windows) or with
//! `service console` (by a person).
//!
//! The same daemon runs in two ways:
//!
//! * as a Windows service started by the service control manager
//!   ([`winservice`]), with machine-wide data under `%ProgramData%`;
//! * in *console mode* as an ordinary process of the current user, with
//!   per-user data. Console mode needs no installation or administrator
//!   rights and is what development and the automated tests use.

mod agent_host;
pub mod console;
mod control;
pub mod daemon;
mod files;
mod listener;
mod monitor;
mod state;
mod targets;
mod viewers;
pub mod winservice;

pub use daemon::{Daemon, DaemonError, DaemonOptions, RunMode, prepare_machine_data_dir};
