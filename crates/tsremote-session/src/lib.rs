//! Session layer of TS Remote.
//!
//! A *session* is the authenticated, long-lived relationship between two
//! devices. It outlives individual QUIC connections: when the network drops,
//! the initiating side reconnects and resumes the same session.
//!
//! Responsibilities of this crate:
//!
//! * the TSRP handshake on a fresh connection ([`handshake`]): hello, version
//!   negotiation, Tailscale node verification, pairing or authentication;
//! * authorization of every incoming session against the trust store;
//! * heartbeats, round-trip time and loss statistics ([`runner`]);
//! * detection of dead connections, reconnect with back-off, session
//!   resumption and clean-up ([`manager`]);
//! * isolation between the sessions of different devices.

#![forbid(unsafe_code)]

pub mod backoff;
mod entry;
pub mod error;
pub mod event;
pub mod files;
mod handshake;
pub mod manager;
mod runner;
pub mod verify;

pub use error::{FailureKind, SessionError};
pub use event::{AudioFrame, Direction, RttStats, SessionEvent, SessionInfo, SessionState};
pub use files::{FileEvent, FileSender, IncomingFile};
pub use manager::{ConnectRequest, SessionManager, SessionSettings, TargetResolver};
pub use verify::{NoNodeVerification, NodeInfo, NodeVerifier, TailscaleNodeVerifier};
