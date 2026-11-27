//! The device's own identity.

use std::fmt;
use std::path::Path;

use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ED25519, PublicKeyData};
use ring::digest::{SHA256, digest};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tsremote_core::DeviceId;
use tsremote_protocol::TLS_SERVER_NAME;
use zeroize::Zeroizing;

use crate::error::{Result, SecurityError};
use crate::storage;

const PURPOSE: &str = "identity";

/// Device id belonging to a public key (DER `SubjectPublicKeyInfo`).
pub fn device_id_from_spki(spki_der: &[u8]) -> DeviceId {
    let hash = digest(&SHA256, spki_der);
    DeviceId::from_slice(hash.as_ref()).expect("SHA-256 output is 32 bytes")
}

/// An Ed25519 key pair with the self-signed certificate that carries its
/// public key in TLS handshakes.
///
/// Only the private key is persisted (PKCS#8, encrypted with DPAPI). The
/// certificate is rebuilt on load; peers identify the device by its public
/// key, so the certificate's other fields carry no meaning.
pub struct DeviceIdentity {
    device_id: DeviceId,
    pkcs8: Zeroizing<Vec<u8>>,
    certificate: CertificateDer<'static>,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

fn crypto(e: impl fmt::Display) -> SecurityError {
    SecurityError::Crypto(e.to_string())
}

impl DeviceIdentity {
    /// Creates a new identity with a fresh key pair.
    pub fn generate() -> Result<Self> {
        let key_pair = KeyPair::generate_for(&PKCS_ED25519).map_err(crypto)?;
        Self::from_key_pair(key_pair)
    }

    /// Restores an identity from a PKCS#8 encoded Ed25519 private key.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> {
        let der = PrivatePkcs8KeyDer::from(pkcs8.to_vec());
        let key_pair =
            KeyPair::from_pkcs8_der_and_sign_algo(&der, &PKCS_ED25519).map_err(crypto)?;
        Self::from_key_pair(key_pair)
    }

    fn from_key_pair(key_pair: KeyPair) -> Result<Self> {
        let mut params =
            CertificateParams::new(vec![TLS_SERVER_NAME.to_owned()]).map_err(crypto)?;
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "TS Remote device");
        params.distinguished_name = name;
        let certificate = params.self_signed(&key_pair).map_err(crypto)?.der().clone();
        Ok(Self {
            device_id: device_id_from_spki(&key_pair.subject_public_key_info()),
            pkcs8: Zeroizing::new(key_pair.serialize_der()),
            certificate,
        })
    }

    /// Loads the identity stored at `path`, or creates and stores a new one
    /// when the file does not exist. Returns whether it was newly created.
    ///
    /// An existing file that cannot be decrypted is an error: generating a
    /// replacement would silently change the device's identity and orphan
    /// every pairing.
    pub fn load_or_create(path: &Path) -> Result<(Self, bool)> {
        if let Some(pkcs8) = storage::open_from_file(path, PURPOSE)? {
            let identity = Self::from_pkcs8(&pkcs8).map_err(|e| SecurityError::Corrupt {
                path: path.display().to_string(),
                reason: e.to_string(),
            })?;
            return Ok((identity, false));
        }
        let identity = Self::generate()?;
        storage::seal_to_file(path, PURPOSE, &identity.pkcs8)?;
        Ok((identity, true))
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// The self-signed certificate presented in TLS handshakes.
    pub fn certificate(&self) -> CertificateDer<'static> {
        self.certificate.clone()
    }

    /// The private key in the form rustls expects.
    pub(crate) fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.pkcs8.to_vec()))
    }

    #[cfg(test)]
    pub(crate) fn pkcs8_for_tests(&self) -> &[u8] {
        &self.pkcs8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tls::device_id_from_certificate;

    #[test]
    fn identities_are_unique() {
        let a = DeviceIdentity::generate().unwrap();
        let b = DeviceIdentity::generate().unwrap();
        assert_ne!(a.device_id(), b.device_id());
        assert!(!a.device_id().is_zero());
    }

    #[test]
    fn restoring_the_key_restores_the_identity() {
        let a = DeviceIdentity::generate().unwrap();
        let b = DeviceIdentity::from_pkcs8(a.pkcs8_for_tests()).unwrap();
        assert_eq!(a.device_id(), b.device_id());
        assert!(DeviceIdentity::from_pkcs8(b"not a key").is_err());
    }

    #[test]
    fn certificate_carries_the_same_public_key() {
        let identity = DeviceIdentity::generate().unwrap();
        let from_cert = device_id_from_certificate(&identity.certificate()).unwrap();
        assert_eq!(from_cert, identity.device_id());
    }

    #[test]
    fn debug_output_has_no_key_material() {
        let identity = DeviceIdentity::generate().unwrap();
        let text = format!("{identity:?}");
        assert!(text.contains("device_id"));
        assert!(!text.contains("pkcs8"));
    }

    #[test]
    fn load_or_create_persists_and_protects_the_key() {
        let dir = storage::test_dir("identity");
        let path = dir.join("secure").join("identity.dpapi");
        let (first, created) = DeviceIdentity::load_or_create(&path).unwrap();
        assert!(created);
        let (second, created_again) = DeviceIdentity::load_or_create(&path).unwrap();
        assert!(!created_again);
        assert_eq!(first.device_id(), second.device_id());

        // The private key must not be readable from the file.
        let on_disk = std::fs::read(&path).unwrap();
        let key = first.pkcs8_for_tests();
        assert!(!on_disk.windows(key.len()).any(|w| w == key));
        // Not even its 32-byte seed (last part of the PKCS#8 v1 prefix + seed).
        assert!(!on_disk.windows(32).any(|w| key.windows(32).any(|k| k == w)));

        // A damaged file is reported, never replaced.
        std::fs::write(&path, b"garbage").unwrap();
        assert!(matches!(
            DeviceIdentity::load_or_create(&path),
            Err(SecurityError::Corrupt { .. })
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"garbage");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
