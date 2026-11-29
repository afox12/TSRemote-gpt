//! Local inter-process communication of TS Remote.
//!
//! Three processes cooperate on one machine:
//!
//! ```text
//!  GUI / CLI ──(control pipe)──►  Service  ◄──(agent pipe)── Desktop Agent
//! ```
//!
//! Both pipes carry JSON messages, one per line ([`codec`]). The message
//! types are defined in [`control`] and [`agent`]; [`client`] is the client
//! used by the GUI and the CLI, [`server`] the accept loop used by the
//! service.
//!
//! Secrets (device key, pairing secrets) never cross these pipes. The only
//! sensitive value that does is a freshly generated pairing code, which is
//! returned to the local user who asked for it.

#![forbid(unsafe_code)]

pub mod agent;
pub mod client;
pub mod codec;
pub mod control;
pub mod media;
pub mod server;
pub mod transfer;

pub use client::ControlClient;
pub use codec::{CodecError, MessageReader, MessageWriter};
pub use control::{Event, IpcError, Request, Response};
pub use media::VideoFrameMsg;

/// Version of the local IPC protocol. Clients and service must agree.
pub const IPC_VERSION: u32 = 2;
