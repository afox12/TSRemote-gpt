//! Why a session could not be established or ended.

use serde::{Deserialize, Serialize};
use tsremote_network::NetworkError;
use tsremote_protocol::message::ErrorMessage;
use tsremote_protocol::types::CloseReason;
use tsremote_protocol::{ErrorCode, close_code};
use tsremote_security::PairingError;

/// Category of a session failure. Stable across the local IPC boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The network path failed or the peer is unreachable.
    Network,
    /// A deadline expired (connect, handshake or heartbeat).
    Timeout,
    /// The peer's device key or claimed identity is not the expected one.
    IdentityMismatch,
    /// The devices are not paired (never paired, or revoked).
    NotPaired,
    /// A proof of the pairing secret did not verify.
    AuthFailed,
    /// The device is paired but may not open a session.
    PermissionDenied,
    PairingUnavailable,
    PairingFailed,
    PairingLocked,
    PairingExpired,
    /// The connection does not come from the expected Tailscale node.
    TailscaleIdentity,
    UnsupportedVersion,
    /// The peer violated the protocol.
    Protocol,
    LimitReached,
    /// One of the two devices is shutting down.
    ShuttingDown,
    /// The pairing was revoked while the session was active.
    Revoked,
    /// A newer connection took over the session.
    Replaced,
    ClosedByPeer,
    ClosedByUser,
    /// A short-lived session (probe) finished normally.
    Completed,
    /// The request cannot be served in the current state.
    InvalidRequest,
    Internal,
}

/// A session failure with a human readable explanation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct SessionError {
    pub kind: FailureKind,
    pub message: String,
}

impl SessionError {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Whether reconnecting later can reasonably succeed without any change
    /// by the user.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.kind,
            FailureKind::Network | FailureKind::Timeout | FailureKind::ShuttingDown
        )
    }

    /// The failure reported by the peer in an `Error` message.
    pub fn from_peer(error: &ErrorMessage) -> Self {
        let kind = match error.code {
            ErrorCode::PROTOCOL_VIOLATION
            | ErrorCode::UNEXPECTED_MESSAGE
            | ErrorCode::MESSAGE_TOO_LARGE => FailureKind::Protocol,
            ErrorCode::UNSUPPORTED_VERSION => FailureKind::UnsupportedVersion,
            ErrorCode::NOT_PAIRED => FailureKind::NotPaired,
            ErrorCode::AUTH_FAILED => FailureKind::AuthFailed,
            ErrorCode::PERMISSION_DENIED => FailureKind::PermissionDenied,
            ErrorCode::PAIRING_UNAVAILABLE => FailureKind::PairingUnavailable,
            ErrorCode::PAIRING_FAILED => FailureKind::PairingFailed,
            ErrorCode::PAIRING_LOCKED => FailureKind::PairingLocked,
            ErrorCode::PAIRING_EXPIRED => FailureKind::PairingExpired,
            ErrorCode::LIMIT_REACHED => FailureKind::LimitReached,
            ErrorCode::TIMEOUT => FailureKind::Timeout,
            ErrorCode::SHUTTING_DOWN => FailureKind::ShuttingDown,
            ErrorCode::TAILSCALE_IDENTITY => FailureKind::TailscaleIdentity,
            ErrorCode::IDENTITY_MISMATCH => FailureKind::IdentityMismatch,
            _ => FailureKind::Internal,
        };
        Self::new(
            kind,
            format!(
                "the remote device answered: {} ({})",
                error.message, error.code
            ),
        )
    }

    /// The outcome of a `SessionClose` sent by the peer.
    pub fn from_peer_close(reason: CloseReason, message: &str) -> Self {
        let kind = match reason {
            CloseReason::SHUTDOWN => FailureKind::ShuttingDown,
            CloseReason::REVOKED => FailureKind::Revoked,
            CloseReason::REPLACED => FailureKind::Replaced,
            CloseReason::TIMEOUT => FailureKind::Timeout,
            CloseReason::COMPLETED => FailureKind::Completed,
            _ => FailureKind::ClosedByPeer,
        };
        let detail = if message.is_empty() {
            String::new()
        } else {
            format!(": {message}")
        };
        Self::new(
            kind,
            format!("the remote device closed the session ({reason}){detail}"),
        )
    }

    /// The outcome of a close requested on this device.
    pub fn from_local_close(reason: CloseReason) -> Self {
        let (kind, text) = match reason {
            CloseReason::SHUTDOWN => (FailureKind::ShuttingDown, "TS Remote is shutting down"),
            CloseReason::REVOKED => (FailureKind::Revoked, "the pairing was revoked"),
            CloseReason::REPLACED => (
                FailureKind::Replaced,
                "a newer connection took over the session",
            ),
            CloseReason::COMPLETED => (FailureKind::Completed, "finished"),
            _ => (FailureKind::ClosedByUser, "closed on this device"),
        };
        Self::new(kind, text)
    }

    pub(crate) fn protocol(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Protocol, message)
    }
}

impl From<NetworkError> for SessionError {
    fn from(error: NetworkError) -> Self {
        let kind = match &error {
            NetworkError::ConnectTimeout { .. } | NetworkError::TimedOut => FailureKind::Timeout,
            NetworkError::IdentityMismatch => {
                // The peer proved a different device key than the one pinned
                // for its Tailscale node: it was reinstalled, or it now runs
                // from a different data directory. Re-pairing replaces the pin.
                return Self::new(
                    FailureKind::IdentityMismatch,
                    format!(
                        "{error}。对方设备身份与本机记录不一致（对方可能更换了数据目录、重装或切换了数据来源）。恢复方法：在对方运行 tsremote.exe pair 取得配对码，再在本机执行 tsremote.exe connect --pair <配对码> <对方设备名>。"
                    ),
                );
            }
            NetworkError::NoPeerIdentity => FailureKind::IdentityMismatch,
            NetworkError::Protocol(_) => FailureKind::Protocol,
            NetworkError::Config(_) => FailureKind::InvalidRequest,
            NetworkError::ClosedByPeer { code, .. } => match *code {
                close_code::UNAUTHORIZED => FailureKind::NotPaired,
                close_code::PROTOCOL_ERROR => FailureKind::Protocol,
                close_code::TIMEOUT => FailureKind::Timeout,
                close_code::SHUTDOWN => FailureKind::ShuttingDown,
                close_code::REPLACED => FailureKind::Replaced,
                close_code::LIMIT => FailureKind::LimitReached,
                _ => FailureKind::ClosedByPeer,
            },
            _ => FailureKind::Network,
        };
        Self::new(kind, error.to_string())
    }
}

impl From<PairingError> for SessionError {
    fn from(error: PairingError) -> Self {
        let kind = match error {
            PairingError::NotActive => FailureKind::PairingUnavailable,
            PairingError::Expired => FailureKind::PairingExpired,
            PairingError::Locked => FailureKind::PairingLocked,
            PairingError::WrongCode | PairingError::Malformed | PairingError::InvalidCode => {
                FailureKind::PairingFailed
            }
        };
        Self::new(kind, error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_kinds() {
        for kind in [
            FailureKind::Network,
            FailureKind::Timeout,
            FailureKind::ShuttingDown,
        ] {
            assert!(SessionError::new(kind, "x").is_retryable());
        }
        for kind in [
            FailureKind::NotPaired,
            FailureKind::AuthFailed,
            FailureKind::IdentityMismatch,
            FailureKind::Revoked,
            FailureKind::Replaced,
            FailureKind::ClosedByUser,
            FailureKind::Protocol,
            FailureKind::PairingFailed,
        ] {
            assert!(!SessionError::new(kind, "x").is_retryable(), "{kind:?}");
        }
    }

    #[test]
    fn close_codes_map_to_kinds() {
        let closed = |code| {
            SessionError::from(NetworkError::ClosedByPeer {
                code,
                reason: String::new(),
            })
            .kind
        };
        assert_eq!(closed(close_code::UNAUTHORIZED), FailureKind::NotPaired);
        assert_eq!(closed(close_code::REPLACED), FailureKind::Replaced);
        assert_eq!(closed(close_code::SHUTDOWN), FailureKind::ShuttingDown);
        assert_eq!(closed(close_code::NORMAL), FailureKind::ClosedByPeer);
        assert_eq!(
            SessionError::from(NetworkError::TimedOut).kind,
            FailureKind::Timeout
        );
        assert_eq!(
            SessionError::from(NetworkError::IdentityMismatch).kind,
            FailureKind::IdentityMismatch
        );
    }

    #[test]
    fn peer_errors_map_to_kinds() {
        let kind = |code| SessionError::from_peer(&ErrorMessage::fatal(code, "m")).kind;
        assert_eq!(kind(ErrorCode::NOT_PAIRED), FailureKind::NotPaired);
        assert_eq!(kind(ErrorCode::PAIRING_LOCKED), FailureKind::PairingLocked);
        assert_eq!(
            kind(ErrorCode::TAILSCALE_IDENTITY),
            FailureKind::TailscaleIdentity
        );
        assert_eq!(kind(ErrorCode(60000)), FailureKind::Internal);
        assert_eq!(
            SessionError::from_peer_close(CloseReason::REVOKED, "").kind,
            FailureKind::Revoked
        );
        assert_eq!(
            SessionError::from_local_close(CloseReason::USER).kind,
            FailureKind::ClosedByUser
        );
    }

    #[test]
    fn serialises_with_snake_case_kind() {
        let json = serde_json::to_string(&SessionError::new(FailureKind::NotPaired, "m")).unwrap();
        assert_eq!(json, r#"{"kind":"not_paired","message":"m"}"#);
    }
}
