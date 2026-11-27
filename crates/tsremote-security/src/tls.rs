//! TLS 1.3 configuration with public-key pinning.
//!
//! Both sides present a self-signed certificate. Verification does **not**
//! consult a certificate authority; instead:
//!
//! 1. the TLS handshake signature proves that the peer holds the private key
//!    belonging to the public key in its certificate (checked by rustls with
//!    the functions used here);
//! 2. the SHA-256 digest of that public key is the peer's [`DeviceId`];
//! 3. the connecting side can require a specific `DeviceId` and aborts the
//!    handshake when the peer has a different key;
//! 4. the accepting side learns the client's `DeviceId` and decides at the
//!    application layer (trust store, pairing) whether to talk to it.
//!
//! rustls calls a custom verifier "dangerous" because it replaces the
//! default one. Nothing is disabled here: an unverifiable handshake
//! signature always fails the connection.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{NoServerSessionStorage, ParsedCertificate};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig,
    SignatureScheme,
};
use tsremote_core::DeviceId;
use tsremote_protocol::ALPN;

use crate::error::{Result, SecurityError};
use crate::identity::{DeviceIdentity, device_id_from_spki};

/// The only signature scheme accepted: device keys are Ed25519.
const SCHEMES: [SignatureScheme; 1] = [SignatureScheme::ED25519];

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Device id of the public key inside a certificate.
///
/// This only *names* the key. Possession of the matching private key is
/// proven separately by the TLS handshake signature.
pub fn device_id_from_certificate(
    certificate: &CertificateDer<'_>,
) -> std::result::Result<DeviceId, rustls::Error> {
    let parsed = ParsedCertificate::try_from(certificate)?;
    Ok(device_id_from_spki(
        parsed.subject_public_key_info().as_ref(),
    ))
}

fn check_signature(
    algorithms: &WebPkiSupportedAlgorithms,
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
    if !SCHEMES.contains(&dss.scheme) {
        return Err(rustls::Error::General(
            "only Ed25519 device keys are accepted".into(),
        ));
    }
    verify_tls13_signature(message, cert, dss, algorithms)
}

fn tls12_refused() -> rustls::Error {
    rustls::Error::General("TLS 1.2 is not supported".into())
}

/// Verifies the accepting device from the connecting side.
#[derive(Debug)]
struct PinnedServerVerifier {
    /// When set, the server must own exactly this key.
    expected: Option<DeviceId>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let actual = device_id_from_certificate(end_entity)?;
        match self.expected {
            Some(expected) if expected != actual => Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(tls12_refused())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        check_signature(&self.algorithms, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        SCHEMES.to_vec()
    }
}

/// Requires every client to prove possession of a device key. Which devices
/// are *authorized* is decided after the handshake, from the trust store.
#[derive(Debug)]
struct DeviceKeyClientVerifier {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for DeviceKeyClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        // Rejects anything that is not a parseable certificate.
        device_id_from_certificate(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(tls12_refused())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        check_signature(&self.algorithms, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        SCHEMES.to_vec()
    }
}

fn tls(e: impl std::fmt::Display) -> SecurityError {
    SecurityError::Tls(e.to_string())
}

/// TLS configuration for the accepting side.
///
/// Client authentication is mandatory, session tickets and early data are
/// off, so every connection performs a full mutually authenticated handshake.
pub fn server_config(identity: &DeviceIdentity) -> Result<ServerConfig> {
    let provider = provider();
    let verifier = DeviceKeyClientVerifier {
        algorithms: provider.signature_verification_algorithms,
    };
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .with_client_cert_verifier(Arc::new(verifier))
        .with_single_cert(vec![identity.certificate()], identity.private_key())
        .map_err(tls)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    Ok(config)
}

/// TLS configuration for the connecting side.
///
/// `expected_server` pins the accepting device: pass the `DeviceId` of a
/// paired device, or `None` only when pairing with a not yet known device
/// (pairing then authenticates the peer through the pairing code).
pub fn client_config(
    identity: &DeviceIdentity,
    expected_server: Option<DeviceId>,
) -> Result<ClientConfig> {
    let provider = provider();
    let verifier = PinnedServerVerifier {
        expected: expected_server,
        algorithms: provider.signature_verification_algorithms,
    };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_auth_cert(vec![identity.certificate()], identity.private_key())
        .map_err(tls)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.resumption = rustls::client::Resumption::disabled();
    config.enable_early_data = false;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use rustls::{ClientConnection, ServerConnection};

    use super::*;

    /// Runs a complete in-memory TLS handshake between the two configs.
    fn handshake(
        client: ClientConfig,
        server: ServerConfig,
    ) -> std::result::Result<(ClientConnection, ServerConnection), rustls::Error> {
        let name = ServerName::try_from(tsremote_protocol::TLS_SERVER_NAME).unwrap();
        let mut client = ClientConnection::new(Arc::new(client), name)?;
        let mut server = ServerConnection::new(Arc::new(server))?;
        for _ in 0..20 {
            let mut buf = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut buf).unwrap();
            }
            let mut slice = buf.as_slice();
            while !slice.is_empty() {
                server.read_tls(&mut slice).unwrap();
                server.process_new_packets()?;
            }
            let mut buf = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut buf).unwrap();
            }
            let mut slice = buf.as_slice();
            while !slice.is_empty() {
                client.read_tls(&mut slice).unwrap();
                client.process_new_packets()?;
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                return Ok((client, server));
            }
        }
        panic!("handshake did not finish");
    }

    fn peer_id(certs: Option<&[CertificateDer<'_>]>) -> DeviceId {
        device_id_from_certificate(&certs.unwrap()[0]).unwrap()
    }

    #[test]
    fn mutual_authentication_reveals_both_identities() {
        let a = DeviceIdentity::generate().unwrap();
        let b = DeviceIdentity::generate().unwrap();
        let (mut client, mut server) = handshake(
            client_config(&a, Some(b.device_id())).unwrap(),
            server_config(&b).unwrap(),
        )
        .unwrap();
        assert_eq!(peer_id(client.peer_certificates()), b.device_id());
        assert_eq!(peer_id(server.peer_certificates()), a.device_id());
        assert_eq!(
            client.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
        assert_eq!(client.alpn_protocol(), Some(ALPN));

        // Application data flows.
        client.writer().write_all(b"hello").unwrap();
        let mut buf = Vec::new();
        client.write_tls(&mut buf).unwrap();
        server.read_tls(&mut buf.as_slice()).unwrap();
        server.process_new_packets().unwrap();
        let mut plain = [0u8; 5];
        server.reader().read_exact(&mut plain).unwrap();
        assert_eq!(&plain, b"hello");
    }

    #[test]
    fn unpinned_client_accepts_any_device_key() {
        let a = DeviceIdentity::generate().unwrap();
        let b = DeviceIdentity::generate().unwrap();
        let (client, _) =
            handshake(client_config(&a, None).unwrap(), server_config(&b).unwrap()).unwrap();
        assert_eq!(peer_id(client.peer_certificates()), b.device_id());
    }

    #[test]
    fn wrong_server_key_aborts_the_handshake() {
        let a = DeviceIdentity::generate().unwrap();
        let b = DeviceIdentity::generate().unwrap();
        let impostor = DeviceIdentity::generate().unwrap();
        let err = handshake(
            client_config(&a, Some(b.device_id())).unwrap(),
            server_config(&impostor).unwrap(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
            ),
            "{err:?}"
        );
    }

    #[test]
    fn client_without_certificate_is_rejected() {
        let b = DeviceIdentity::generate().unwrap();
        // A client that verifies nothing special and offers no certificate.
        let provider = provider();
        let verifier = PinnedServerVerifier {
            expected: None,
            algorithms: provider.signature_verification_algorithms,
        };
        let mut anonymous = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        anonymous.alpn_protocols = vec![ALPN.to_vec()];
        let err = handshake(anonymous, server_config(&b).unwrap()).unwrap_err();
        assert!(
            matches!(
                err,
                rustls::Error::NoCertificatesPresented | rustls::Error::AlertReceived(_)
            ),
            "{err:?}"
        );
    }

    #[test]
    fn certificate_for_a_key_the_peer_does_not_hold_is_rejected() {
        // The impostor presents the victim's certificate but signs with its
        // own key: the handshake signature cannot verify.
        let a = DeviceIdentity::generate().unwrap();
        let victim = DeviceIdentity::generate().unwrap();
        let impostor = DeviceIdentity::generate().unwrap();
        let provider = provider();
        let verifier = DeviceKeyClientVerifier {
            algorithms: provider.signature_verification_algorithms,
        };
        let key = rustls::crypto::ring::sign::any_eddsa_type(&match impostor.private_key() {
            rustls::pki_types::PrivateKeyDer::Pkcs8(k) => k,
            _ => unreachable!(),
        })
        .unwrap();
        let certified = rustls::sign::CertifiedKey::new(vec![victim.certificate()], key);
        let mut forged = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(Arc::new(verifier))
            .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
        forged.alpn_protocols = vec![ALPN.to_vec()];

        let err =
            handshake(client_config(&a, Some(victim.device_id())).unwrap(), forged).unwrap_err();
        assert!(
            matches!(
                err,
                rustls::Error::InvalidCertificate(CertificateError::BadSignature)
            ),
            "{err:?}"
        );
    }

    #[test]
    fn non_ed25519_keys_are_not_accepted() {
        let a = DeviceIdentity::generate().unwrap();
        // A server with an ECDSA P-256 certificate.
        let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let cert = rcgen::CertificateParams::new(vec!["x".to_owned()])
            .unwrap()
            .self_signed(&key_pair)
            .unwrap();
        let provider = provider();
        let verifier = DeviceKeyClientVerifier {
            algorithms: provider.signature_verification_algorithms,
        };
        let mut ecdsa = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(Arc::new(verifier))
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key_pair.serialize_der().into()),
            )
            .unwrap();
        ecdsa.alpn_protocols = vec![ALPN.to_vec()];
        assert!(handshake(client_config(&a, None).unwrap(), ecdsa).is_err());
    }

    #[test]
    fn garbage_is_not_a_certificate() {
        assert!(device_id_from_certificate(&CertificateDer::from(vec![1, 2, 3])).is_err());
    }
}
