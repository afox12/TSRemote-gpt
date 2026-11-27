//! Tailscale integration for TS Remote.
//!
//! Tailscale owns the network: device discovery, WireGuard encryption, NAT
//! traversal and the choice between a direct path, DERP and peer relays.
//! This crate only *observes* Tailscale through its officially supported
//! command line interface and never changes its configuration.
//!
//! Nothing outside this crate parses Tailscale output. Callers work with the
//! types in [`model`] through the [`TailscaleProvider`] trait, so a different
//! back end (for example the LocalAPI) can be added without touching them.

#![forbid(unsafe_code)]

pub mod cli;
pub mod error;
pub mod model;
pub mod parse;
pub mod provider;
pub mod testing;

pub use cli::CliProvider;
pub use error::TailscaleError;
pub use model::{
    BackendState, ConnectionPath, Device, PingOptions, PingReply, PingReport, TailnetSnapshot,
    WhoisInfo,
};
pub use provider::{CachingProvider, TailscaleProvider};
