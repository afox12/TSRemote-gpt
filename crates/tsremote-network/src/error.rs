//! Transport errors.

use std::net::SocketAddr;
use std::time::Duration;

use quinn::ConnectionError;
use tsremote_protocol::ProtocolError;

/// TLS alert `access_denied`, raised by the pinning verifier when the peer's
/// device key is not the expected one.
const ALERT_ACCESS_DENIED: u8 = 0x31;

/// Failure of a transport operation.
#[derive(Debug, thiserror::Error)]
pub enum NetworkError {
    /// The UDP socket could not be bound.
    #[error("cannot bind UDP {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },

    /// The configuration cannot be used.
    #[error("invalid network configuration: {0}")]
    Config(String),

    /// The connection attempt could not be started.
    #[error("cannot start a connection to {addr}: {reason}")]
    Connect { addr: SocketAddr, reason: String },

    /// No connection was established in time.
    #[error("no answer from {addr} within {} ms", .after.as_millis())]
    ConnectTimeout { addr: SocketAddr, after: Duration },

    /// The peer proved possession of a device key, but not the expected one.
    #[error("the peer's device key does not match the expected device")]
    IdentityMismatch,

    /// The TLS handshake failed.
    #[error("TLS handshake failed (alert {alert:#04x}, raised by {}): {detail}", if *.by_peer { "peer" } else { "this side" })]
    Tls {
        alert: u8,
        by_peer: bool,
        detail: String,
    },

    /// The peer presented no usable certificate.
    #[error("the peer did not present a device certificate")]
    NoPeerIdentity,

    /// The peer closed the connection with an application error code.
    #[error("connection closed by peer (code {code}): {reason}")]
    ClosedByPeer { code: u32, reason: String },

    /// This side closed the connection.
    #[error("connection closed locally")]
    ClosedLocally,

    /// The peer stopped answering (QUIC idle timeout).
    #[error("connection timed out")]
    TimedOut,

    /// The connection ended for another reason.
    #[error("connection lost: {0}")]
    Lost(String),

    /// The peer finished the stream at a frame boundary.
    #[error("the peer closed the stream")]
    StreamFinished,

    /// The peer sent data that violates TSRP.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),

    /// A datagram could not be sent.
    #[error("datagram error: {0}")]
    Datagram(String),
}

/// Result alias of the transport layer.
pub type Result<T> = std::result::Result<T, NetworkError>;

fn classify_transport(code: u64, detail: String, by_peer: bool) -> NetworkError {
    // QUIC carries TLS alerts as CRYPTO_ERROR codes 0x0100..=0x01ff.
    if (0x100..0x200).contains(&code) {
        let alert = (code & 0xff) as u8;
        if alert == ALERT_ACCESS_DENIED && !by_peer {
            return NetworkError::IdentityMismatch;
        }
        return NetworkError::Tls {
            alert,
            by_peer,
            detail,
        };
    }
    NetworkError::Lost(format!("transport error {code:#x}: {detail}"))
}

impl From<ConnectionError> for NetworkError {
    fn from(error: ConnectionError) -> Self {
        match error {
            ConnectionError::TransportError(e) => {
                classify_transport(u64::from(e.code), e.reason, false)
            }
            ConnectionError::ConnectionClosed(close) => classify_transport(
                u64::from(close.error_code),
                String::from_utf8_lossy(&close.reason).into_owned(),
                true,
            ),
            ConnectionError::ApplicationClosed(close) => NetworkError::ClosedByPeer {
                code: u32::try_from(close.error_code.into_inner()).unwrap_or(u32::MAX),
                reason: String::from_utf8_lossy(&close.reason)
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(256)
                    .collect(),
            },
            ConnectionError::TimedOut => NetworkError::TimedOut,
            ConnectionError::LocallyClosed => NetworkError::ClosedLocally,
            other => NetworkError::Lost(other.to_string()),
        }
    }
}

impl NetworkError {
    /// Whether trying again later can reasonably succeed.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            NetworkError::ConnectTimeout { .. }
                | NetworkError::TimedOut
                | NetworkError::Lost(_)
                | NetworkError::Connect { .. }
                | NetworkError::StreamFinished
        )
    }

    /// Application close code sent by the peer, if that is what happened.
    pub fn peer_close_code(&self) -> Option<u32> {
        match self {
            NetworkError::ClosedByPeer { code, .. } => Some(*code),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_alerts_are_classified() {
        assert!(matches!(
            classify_transport(0x131, String::new(), false),
            NetworkError::IdentityMismatch
        ));
        // The same alert raised by the peer is not an identity decision of ours.
        assert!(matches!(
            classify_transport(0x131, String::new(), true),
            NetworkError::Tls {
                alert: 0x31,
                by_peer: true,
                ..
            }
        ));
        assert!(matches!(
            classify_transport(0x133, "bad signature".into(), false),
            NetworkError::Tls {
                alert: 0x33,
                by_peer: false,
                ..
            }
        ));
        assert!(matches!(
            classify_transport(0x0a, String::new(), true),
            NetworkError::Lost(_)
        ));
    }

    #[test]
    fn transient_errors() {
        assert!(NetworkError::TimedOut.is_transient());
        assert!(!NetworkError::IdentityMismatch.is_transient());
        assert!(
            !NetworkError::ClosedByPeer {
                code: 2,
                reason: String::new()
            }
            .is_transient()
        );
        assert_eq!(
            NetworkError::ClosedByPeer {
                code: 2,
                reason: String::new()
            }
            .peer_close_code(),
            Some(2)
        );
    }
}
