//! Strongly typed identifiers shared across the workspace.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::Error;

macro_rules! byte_id {
    ($(#[$meta:meta])* $name:ident, $len:expr) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name([u8; $len]);

        impl $name {
            /// Length of the identifier in bytes.
            pub const LEN: usize = $len;

            /// The all-zero identifier, used on the wire to mean "none".
            pub const ZERO: Self = Self([0u8; $len]);

            /// Wraps raw bytes.
            pub const fn from_bytes(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }

            /// Builds the identifier from a slice of exactly [`Self::LEN`] bytes.
            pub fn from_slice(bytes: &[u8]) -> Option<Self> {
                <[u8; $len]>::try_from(bytes).ok().map(Self)
            }

            /// Raw bytes of the identifier.
            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }

            /// Returns `true` for the all-zero identifier.
            pub fn is_zero(&self) -> bool {
                self.0.iter().all(|b| *b == 0)
            }

            /// Lower-case hexadecimal representation.
            pub fn to_hex(&self) -> String {
                hex::encode(self.0)
            }

            /// First eight hexadecimal characters, for log output.
            pub fn short(&self) -> String {
                hex::encode(&self.0[..4])
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.to_hex())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.short())
            }
        }

        impl FromStr for $name {
            type Err = Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let cleaned: String =
                    s.chars().filter(|c| !matches!(c, '-' | ':' | ' ')).collect();
                if cleaned.len() != $len * 2 {
                    return Err(Error::InvalidValue(format!(
                        "{} must be {} hexadecimal characters",
                        stringify!($name),
                        $len * 2
                    )));
                }
                let mut out = [0u8; $len];
                hex::decode_to_slice(&cleaned, &mut out).map_err(|e| {
                    Error::InvalidValue(format!("{} is not valid hex: {e}", stringify!($name)))
                })?;
                Ok(Self(out))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                if serializer.is_human_readable() {
                    serializer.serialize_str(&self.to_hex())
                } else {
                    self.0.serialize(serializer)
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                if deserializer.is_human_readable() {
                    let s = String::deserialize(deserializer)?;
                    s.parse().map_err(serde::de::Error::custom)
                } else {
                    <[u8; $len]>::deserialize(deserializer).map(Self)
                }
            }
        }
    };
}

byte_id!(
    /// Application-level identity of a device.
    ///
    /// It is the SHA-256 digest of the device's public key
    /// (DER-encoded `SubjectPublicKeyInfo`), so it is stable for as long as the
    /// device keeps its key pair and cannot be chosen freely by a peer.
    DeviceId,
    32
);

byte_id!(
    /// Identifier of one remote-control session.
    SessionId,
    16
);

impl DeviceId {
    /// Human comparable fingerprint: upper-case hex in groups of four,
    /// e.g. `A1B2-C3D4-...` (16 groups).
    pub fn fingerprint(&self) -> String {
        let hex = hex::encode_upper(self.0);
        let mut out = String::with_capacity(hex.len() + hex.len() / 4);
        for (i, ch) in hex.chars().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push('-');
            }
            out.push(ch);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let id = DeviceId::from_bytes([0xAB; 32]);
        let parsed: DeviceId = id.to_hex().parse().unwrap();
        assert_eq!(id, parsed);
        assert_eq!(id.short(), "abababab");
    }

    #[test]
    fn fingerprint_is_grouped_and_parses_back() {
        let mut raw = [0u8; 32];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = i as u8;
        }
        let id = DeviceId::from_bytes(raw);
        let fp = id.fingerprint();
        assert_eq!(fp.split('-').count(), 16);
        assert!(fp.starts_with("0001-0203"));
        assert_eq!(fp.parse::<DeviceId>().unwrap(), id);
    }

    #[test]
    fn rejects_bad_input() {
        assert!("zz".parse::<DeviceId>().is_err());
        assert!("abcd".parse::<SessionId>().is_err());
        let not_hex = "g".repeat(32);
        assert!(not_hex.parse::<SessionId>().is_err());
    }

    #[test]
    fn zero_detection() {
        assert!(SessionId::ZERO.is_zero());
        assert!(!SessionId::from_bytes([1; 16]).is_zero());
    }

    #[test]
    fn slice_conversion_checks_length() {
        assert!(SessionId::from_slice(&[0u8; 16]).is_some());
        assert!(SessionId::from_slice(&[0u8; 15]).is_none());
    }
}
