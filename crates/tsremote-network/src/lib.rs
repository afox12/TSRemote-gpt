//! QUIC transport of TS Remote (Quinn + rustls + Tokio).
//!
//! This crate moves TSRP frames and datagrams between two devices and
//! establishes *who* the peer is at the TLS level. It makes no authorization
//! decisions; those belong to the session layer.
//!
//! * [`Listener`] accepts connections on one explicit local address. It
//!   refuses to bind to a wildcard address.
//! * [`Connector`] opens connections, optionally pinned to an expected
//!   device identity.
//! * [`PeerConnection`] exposes the peer's [`DeviceId`], the TLS channel
//!   binding, a framed control stream and unreliable datagrams.
//!
//! [`DeviceId`]: tsremote_core::DeviceId

#![forbid(unsafe_code)]

pub mod connection;
pub mod endpoint;
pub mod error;
pub mod framed;
pub mod transport;

pub use connection::{ConnectionStats, PeerConnection, Role};
pub use endpoint::{Connector, IncomingConnection, Listener};
pub use error::NetworkError;
pub use framed::{FrameReader, FrameWriter};
