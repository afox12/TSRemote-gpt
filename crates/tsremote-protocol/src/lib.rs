//! TSRP - the Tailscale Remote Protocol.
//!
//! This crate defines the wire format only. It performs no I/O, so the same
//! code is used by the QUIC transport, by tests and by fuzz-style checks.
//!
//! ```text
//! stream frame = header (32 bytes) | [extension block] | message body
//! ```
//!
//! * The header is fixed-size and big-endian, see [`header`].
//! * The optional extension block carries typed, skippable fields, see
//!   [`extension`].
//! * The message body is a `postcard` encoding of one of the structures in
//!   [`message`].
//!
//! Every length is validated *before* memory is allocated for it, and every
//! decoded message is validated against the limits in [`limits`].

#![forbid(unsafe_code)]

pub mod datagram;
pub mod error;
pub mod extension;
pub mod frame;
pub mod header;
pub mod input;
pub mod limits;
pub mod message;
pub mod types;
pub mod version;

pub use error::ProtocolError;
pub use extension::Extension;
pub use frame::{Frame, decode_frame, decode_payload, encode_frame, encode_frame_with};
pub use header::{FrameFlags, FrameHeader, HEADER_LEN};
pub use message::{Message, MessageType};
pub use types::{Capabilities, ErrorCode, Permissions};
pub use version::Version;

/// Magic bytes at the start of every stream frame.
pub const MAGIC: [u8; 4] = *b"TSRP";

/// TLS ALPN protocol identifier negotiated for TSRP over QUIC.
pub const ALPN: &[u8] = b"tsrp/1";

/// Name placed in the TLS SNI field. Peers are identified by their public
/// key, not by this name.
pub const TLS_SERVER_NAME: &str = "tsremote.internal";

/// QUIC application error codes used when closing a connection.
pub mod close_code {
    /// Orderly shutdown requested by the application.
    pub const NORMAL: u32 = 0;
    /// The peer violated the protocol.
    pub const PROTOCOL_ERROR: u32 = 1;
    /// The peer is not paired, was revoked, or failed authorization.
    pub const UNAUTHORIZED: u32 = 2;
    /// A handshake, authentication or heartbeat deadline expired.
    pub const TIMEOUT: u32 = 3;
    /// The local endpoint is shutting down.
    pub const SHUTDOWN: u32 = 4;
    /// A newer connection from the same device replaced this one.
    pub const REPLACED: u32 = 5;
    /// A connection or rate limit was exceeded.
    pub const LIMIT: u32 = 6;
}
