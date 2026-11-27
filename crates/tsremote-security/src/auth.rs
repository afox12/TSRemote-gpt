//! Mutual authentication of paired devices.
//!
//! TLS already proves that each side holds its device key. On top of that,
//! both sides prove that they hold the secret created during pairing. The
//! proof covers both identities, a fresh nonce from each side and the TLS
//! channel binding, so it is useless on any other connection.

use ring::hmac;
use tsremote_core::DeviceId;

use crate::CHANNEL_BINDING_LEN;
use crate::secret::{PairingSecret, constant_time_eq};

/// Length of an authentication proof.
pub const PROOF_LEN: usize = 32;

/// Everything an authentication proof is bound to.
#[derive(Debug, Clone, Copy)]
pub struct AuthContext<'a> {
    pub client_id: &'a DeviceId,
    pub server_id: &'a DeviceId,
    pub client_nonce: &'a [u8; 32],
    pub server_nonce: &'a [u8; 32],
    pub channel_binding: &'a [u8; CHANNEL_BINDING_LEN],
}

fn proof(secret: &PairingSecret, role: &[u8], ctx: &AuthContext<'_>) -> [u8; PROOF_LEN] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut mac = hmac::Context::with_key(&key);
    for part in [
        &b"tsremote/auth/v1/"[..],
        role,
        ctx.client_id.as_bytes(),
        ctx.server_id.as_bytes(),
        ctx.client_nonce,
        ctx.server_nonce,
        ctx.channel_binding,
    ] {
        mac.update(part);
    }
    let mut out = [0u8; PROOF_LEN];
    out.copy_from_slice(mac.sign().as_ref());
    out
}

/// Proof sent by the connecting device in `AuthRequest`.
pub fn client_proof(secret: &PairingSecret, ctx: &AuthContext<'_>) -> [u8; PROOF_LEN] {
    proof(secret, b"client", ctx)
}

/// Proof sent by the accepting device in `AuthResponse`.
pub fn server_proof(secret: &PairingSecret, ctx: &AuthContext<'_>) -> [u8; PROOF_LEN] {
    proof(secret, b"server", ctx)
}

/// Checks the connecting device's proof in constant time.
pub fn verify_client_proof(secret: &PairingSecret, ctx: &AuthContext<'_>, given: &[u8]) -> bool {
    constant_time_eq(&client_proof(secret, ctx), given)
}

/// Checks the accepting device's proof in constant time.
pub fn verify_server_proof(secret: &PairingSecret, ctx: &AuthContext<'_>, given: &[u8]) -> bool {
    constant_time_eq(&server_proof(secret, ctx), given)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        client: DeviceId,
        server: DeviceId,
        cn: [u8; 32],
        sn: [u8; 32],
        binding: [u8; 32],
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                client: DeviceId::from_bytes([1; 32]),
                server: DeviceId::from_bytes([2; 32]),
                cn: [3; 32],
                sn: [4; 32],
                binding: [5; 32],
            }
        }

        fn ctx(&self) -> AuthContext<'_> {
            AuthContext {
                client_id: &self.client,
                server_id: &self.server,
                client_nonce: &self.cn,
                server_nonce: &self.sn,
                channel_binding: &self.binding,
            }
        }
    }

    #[test]
    fn proofs_verify_with_the_same_secret_and_context() {
        let f = Fixture::new();
        let secret = PairingSecret::from_bytes([9; 32]);
        assert!(verify_client_proof(
            &secret,
            &f.ctx(),
            &client_proof(&secret, &f.ctx())
        ));
        assert!(verify_server_proof(
            &secret,
            &f.ctx(),
            &server_proof(&secret, &f.ctx())
        ));
    }

    #[test]
    fn roles_are_not_interchangeable() {
        // Reflecting the peer's proof back must not authenticate.
        let f = Fixture::new();
        let secret = PairingSecret::from_bytes([9; 32]);
        assert!(!verify_server_proof(
            &secret,
            &f.ctx(),
            &client_proof(&secret, &f.ctx())
        ));
        assert!(!verify_client_proof(
            &secret,
            &f.ctx(),
            &server_proof(&secret, &f.ctx())
        ));
    }

    #[test]
    fn wrong_secret_fails() {
        let f = Fixture::new();
        let good = PairingSecret::from_bytes([9; 32]);
        let bad = PairingSecret::from_bytes([8; 32]);
        assert!(!verify_client_proof(
            &good,
            &f.ctx(),
            &client_proof(&bad, &f.ctx())
        ));
    }

    #[test]
    fn every_context_field_is_covered() {
        let secret = PairingSecret::from_bytes([9; 32]);
        let base = Fixture::new();
        let reference = client_proof(&secret, &base.ctx());

        let mut f = Fixture::new();
        f.client = DeviceId::from_bytes([7; 32]);
        assert_ne!(client_proof(&secret, &f.ctx()), reference);
        let mut f = Fixture::new();
        f.server = DeviceId::from_bytes([7; 32]);
        assert_ne!(client_proof(&secret, &f.ctx()), reference);
        let mut f = Fixture::new();
        f.cn = [7; 32];
        assert_ne!(client_proof(&secret, &f.ctx()), reference);
        // A replayed proof fails against a fresh server nonce ...
        let mut f = Fixture::new();
        f.sn = [7; 32];
        assert_ne!(client_proof(&secret, &f.ctx()), reference);
        // ... and on a different TLS session.
        let mut f = Fixture::new();
        f.binding = [7; 32];
        assert_ne!(client_proof(&secret, &f.ctx()), reference);
    }

    #[test]
    fn truncated_or_empty_proofs_fail() {
        let f = Fixture::new();
        let secret = PairingSecret::from_bytes([9; 32]);
        let proof = client_proof(&secret, &f.ctx());
        assert!(!verify_client_proof(&secret, &f.ctx(), &proof[..31]));
        assert!(!verify_client_proof(&secret, &f.ctx(), &[]));
    }
}
