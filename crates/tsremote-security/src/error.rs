//! Errors of the security layer.

/// Why a pairing attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    /// Pairing mode is not active on the accepting device.
    #[error("no pairing code is active")]
    NotActive,
    /// The pairing code is past its validity.
    #[error("the pairing code has expired")]
    Expired,
    /// Too many wrong codes were tried; the code was invalidated.
    #[error("too many failed attempts; the pairing code was invalidated")]
    Locked,
    /// The code entered does not match.
    #[error("the pairing code is wrong")]
    WrongCode,
    /// A protocol message was malformed.
    #[error("malformed pairing message")]
    Malformed,
    /// The text is not a pairing code.
    #[error("a pairing code consists of 6 to 12 digits")]
    InvalidCode,
}

/// Failure of a security operation.
#[derive(Debug, thiserror::Error)]
pub enum SecurityError {
    /// A cryptographic operation failed.
    #[error("cryptographic failure: {0}")]
    Crypto(String),

    /// A protected file could not be read or written.
    #[error("secure storage error: {0}")]
    Storage(String),

    /// A protected file exists but its content is not usable. The file is
    /// never replaced automatically, because that would silently discard the
    /// device identity or the list of trusted devices.
    #[error("{path} is damaged or belongs to another account: {reason}")]
    Corrupt { path: String, reason: String },

    /// TLS configuration failed.
    #[error("TLS configuration error: {0}")]
    Tls(String),

    #[error(transparent)]
    Pairing(#[from] PairingError),

    #[error(transparent)]
    Platform(#[from] tsremote_platform::PlatformError),

    #[error(transparent)]
    Core(#[from] tsremote_core::Error),
}

/// Result alias of the security layer.
pub type Result<T> = std::result::Result<T, SecurityError>;
