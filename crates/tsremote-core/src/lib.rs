//! Shared foundation for TS Remote.
//!
//! This crate deliberately has no dependency on networking, cryptography or
//! Windows APIs so that every other crate in the workspace can depend on it.

#![forbid(unsafe_code)]

pub mod config;
pub mod error;
pub mod ids;
pub mod logging;
pub mod paths;
pub mod timeutil;
pub mod version;

pub use config::Config;
pub use error::{Error, Result};
pub use ids::{DeviceId, SessionId};
pub use paths::{AppPaths, DataScope};
