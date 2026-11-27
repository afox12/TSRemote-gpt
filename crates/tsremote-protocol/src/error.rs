//! Protocol-level errors.

/// Everything that can go wrong while encoding or decoding TSRP data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    /// Fewer bytes than required were available.
    #[error("truncated input: need {needed} bytes, have {available}")]
    Truncated { needed: usize, available: usize },

    /// The frame does not start with `TSRP`.
    #[error("bad magic {0:02x?}")]
    BadMagic([u8; 4]),

    /// The peer speaks a protocol version this build does not understand.
    #[error("unsupported protocol version {major}.{minor}")]
    UnsupportedVersion { major: u8, minor: u8 },

    /// The message type is not assigned.
    #[error("unknown message type {0:#06x}")]
    UnknownMessageType(u16),

    /// The message type is reserved for a later version and not implemented.
    #[error("message type {0:#06x} is reserved and not supported by this version")]
    ReservedMessageType(u16),

    /// Flag bits outside the defined set are present.
    #[error("unknown header flags {0:#06x}")]
    UnknownFlags(u16),

    /// A reserved header field is not zero.
    #[error("reserved header field is not zero")]
    NonZeroReserved,

    /// The announced payload is larger than permitted.
    #[error("payload of {len} bytes exceeds the limit of {max} bytes")]
    PayloadTooLarge { len: u64, max: u64 },

    /// The body could not be decoded.
    #[error("malformed message body: {0}")]
    Malformed(String),

    /// Bytes remained after the message body.
    #[error("{0} unexpected trailing bytes after message body")]
    TrailingBytes(usize),

    /// A variable-length field is longer than allowed.
    #[error("field {field} is too long: {len} > {max}")]
    FieldTooLong {
        field: &'static str,
        len: usize,
        max: usize,
    },

    /// A field has a value that is not acceptable.
    #[error("invalid field {field}: {reason}")]
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },

    /// The extension block is malformed or contains an unknown critical extension.
    #[error("extension error: {0}")]
    Extension(String),

    /// The message could not be serialised.
    #[error("encoding failed: {0}")]
    Encode(String),

    /// The datagram is malformed.
    #[error("malformed datagram: {0}")]
    Datagram(&'static str),
}
