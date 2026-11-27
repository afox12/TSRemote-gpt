//! The long-term secret two paired devices share.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

/// 32 bytes derived during pairing and known only to the two paired devices.
///
/// The value is wiped from memory when dropped and never printed. It is only
/// serialised into files that are encrypted with DPAPI.
#[derive(Clone)]
pub struct PairingSecret([u8; 32]);

impl Drop for PairingSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl PairingSecret {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl PartialEq for PairingSecret {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for PairingSecret {}

impl fmt::Debug for PairingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingSecret(<redacted>)")
    }
}

impl Serialize for PairingSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut text = hex::encode(self.0);
        let result = serializer.serialize_str(&text);
        text.zeroize();
        result
    }
}

impl<'de> Deserialize<'de> for PairingSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut text = String::deserialize(deserializer)?;
        let mut bytes = [0u8; 32];
        let result = hex::decode_to_slice(&text, &mut bytes)
            .map_err(|_| serde::de::Error::custom("pairing secret must be 64 hex characters"));
        text.zeroize();
        result.map(|()| Self(bytes))
    }
}

/// Compares two byte strings in constant time.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_reveals_the_secret() {
        let secret = PairingSecret::from_bytes([0xAB; 32]);
        let text = format!("{secret:?}");
        assert_eq!(text, "PairingSecret(<redacted>)");
        assert!(!text.to_lowercase().contains("ab"));
    }

    #[test]
    fn serde_round_trip() {
        let secret = PairingSecret::from_bytes([7; 32]);
        let json = serde_json::to_string(&secret).unwrap();
        assert_eq!(
            serde_json::from_str::<PairingSecret>(&json).unwrap(),
            secret
        );
        assert!(serde_json::from_str::<PairingSecret>("\"abcd\"").is_err());
        assert!(
            serde_json::from_str::<PairingSecret>(&format!("\"{}\"", "zz".repeat(32))).is_err()
        );
    }

    #[test]
    fn comparison() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert_ne!(
            PairingSecret::from_bytes([1; 32]),
            PairingSecret::from_bytes([2; 32])
        );
    }
}
