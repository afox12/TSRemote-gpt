//! Application-level security of TS Remote.
//!
//! Tailscale authenticates *network nodes*. This crate authenticates
//! *TS Remote devices* on top of that, independently:
//!
//! * [`identity`] - every device owns an Ed25519 key pair; its [`DeviceId`]
//!   is the SHA-256 digest of the public key.
//! * [`tls`] - mutual TLS 1.3 in which each side proves possession of its key.
//!   Certificates are self-signed containers for the public key; trust comes
//!   from pinning the key, not from a certificate authority.
//! * [`pairing`] - first contact: a short one-time code is turned into a
//!   strong shared secret with SPAKE2, bound to both device identities and
//!   to the TLS session.
//! * [`auth`] - later contacts: both sides prove knowledge of that secret.
//! * [`trust`] - the list of paired devices, encrypted at rest with DPAPI.
//!
//! [`DeviceId`]: tsremote_core::DeviceId

#![forbid(unsafe_code)]

pub mod auth;
pub mod error;
pub mod identity;
pub mod pairing;
pub mod random;
pub mod secret;
pub mod storage;
pub mod tls;
pub mod trust;

pub use error::{PairingError, SecurityError};
pub use identity::DeviceIdentity;
pub use pairing::{PairingCode, PairingManager};
pub use secret::PairingSecret;
pub use trust::{TrustStore, TrustedDevice};

/// Length of the TLS channel binding used by pairing and authentication.
pub const CHANNEL_BINDING_LEN: usize = 32;

/// Label for exporting the channel binding from the TLS session (RFC 5705).
pub const CHANNEL_BINDING_LABEL: &[u8] = b"EXPORTER-tsremote-channel-binding-v1";
