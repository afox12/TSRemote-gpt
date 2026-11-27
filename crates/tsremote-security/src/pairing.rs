//! Device pairing.
//!
//! The accepting device shows a short one-time code; the user types it into
//! the connecting device. SPAKE2 turns that low-entropy code into a strong
//! shared key in a way that gives an attacker exactly one guess per attempt
//! and reveals nothing for offline guessing. The result is bound to
//!
//! * both device identities, so the key is only valid between these two
//!   devices, and
//! * the TLS session (channel binding), so a pairing exchange cannot be
//!   relayed over, or replayed into, a different connection.
//!
//! Both sides then confirm that they derived the same key before either
//! stores the other as trusted.
//!
//! ```text
//! connecting device                               accepting device
//!   PairRequest  { spake message A }  ───────────►  (attempt is counted)
//!                ◄───────────  PairResponse { spake message B, confirm B }
//!   verify confirm B (accepting device knows the code)
//!   PairConfirm  { confirm A }        ───────────►  verify confirm A
//!                ◄───────────  PairComplete
//! ```

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ring::hkdf;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tsremote_core::DeviceId;
use zeroize::Zeroizing;

use crate::CHANNEL_BINDING_LEN;
use crate::error::PairingError;
use crate::random;
use crate::secret::{PairingSecret, constant_time_eq};

/// Length of a key confirmation value.
pub const CONFIRM_LEN: usize = 32;

/// A one-time pairing code: 6 to 12 decimal digits.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingCode(Zeroizing<String>);

impl PairingCode {
    /// Generates a uniformly random code of `digits` digits (clamped to 6..=12).
    pub fn generate(digits: u8) -> Self {
        let digits = digits.clamp(6, 12);
        let mut code = String::with_capacity(digits.into());
        for _ in 0..digits {
            code.push(char::from(b'0' + random::below(10) as u8));
        }
        Self(Zeroizing::new(code))
    }

    /// Parses user input. Spaces and dashes used for grouping are ignored.
    pub fn parse(input: &str) -> Result<Self, PairingError> {
        let digits: String = input
            .chars()
            .filter(|c| !matches!(c, ' ' | '-' | '\t'))
            .collect();
        if !(6..=12).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(PairingError::InvalidCode);
        }
        Ok(Self(Zeroizing::new(digits)))
    }

    /// The code grouped for reading aloud, e.g. `1234 5678`.
    pub fn display_grouped(&self) -> String {
        let group = if self.0.len().is_multiple_of(4) { 4 } else { 3 };
        self.0
            .as_bytes()
            .chunks(group)
            .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingCode(<redacted>)")
    }
}

/// Values both sides of a pairing exchange must agree on.
#[derive(Debug, Clone, Copy)]
pub struct PairingContext<'a> {
    /// Identity of the connecting device, as proven by TLS.
    pub client_id: &'a DeviceId,
    /// Identity of the accepting device, as proven by TLS.
    pub server_id: &'a DeviceId,
    /// Keying material exported from the TLS session.
    pub channel_binding: &'a [u8; CHANNEL_BINDING_LEN],
}

struct OutputLen(usize);

impl hkdf::KeyType for OutputLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// Keys derived from a finished SPAKE2 exchange.
struct DerivedKeys {
    server_confirm: [u8; CONFIRM_LEN],
    client_confirm: [u8; CONFIRM_LEN],
    secret: PairingSecret,
}

fn derive(spake_key: &[u8], ctx: &PairingContext<'_>, msg_a: &[u8], msg_b: &[u8]) -> DerivedKeys {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, ctx.channel_binding).extract(spake_key);
    let len_a = (msg_a.len() as u32).to_be_bytes();
    let len_b = (msg_b.len() as u32).to_be_bytes();
    let expand = |label: &[u8]| {
        let info: [&[u8]; 8] = [
            b"tsremote/pair/v1/",
            label,
            ctx.client_id.as_bytes(),
            ctx.server_id.as_bytes(),
            &len_a,
            msg_a,
            &len_b,
            msg_b,
        ];
        let mut out = Zeroizing::new([0u8; 32]);
        prk.expand(&info, OutputLen(32))
            .and_then(|okm| okm.fill(out.as_mut()))
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        *out
    };
    DerivedKeys {
        server_confirm: expand(b"server-confirm"),
        client_confirm: expand(b"client-confirm"),
        secret: PairingSecret::from_bytes(expand(b"pairing-secret")),
    }
}

fn identities(ctx: &PairingContext<'_>) -> (Identity, Identity) {
    (
        Identity::new(ctx.client_id.as_bytes()),
        Identity::new(ctx.server_id.as_bytes()),
    )
}

/// Pairing state of the connecting device.
pub struct ClientPairing {
    state: Spake2<Ed25519Group>,
    message: Vec<u8>,
}

impl ClientPairing {
    /// Starts pairing with the code the user entered. Returns the state and
    /// the SPAKE2 message for `PairRequest`.
    pub fn start(code: &PairingCode, ctx: &PairingContext<'_>) -> (Self, Vec<u8>) {
        let (id_a, id_b) = identities(ctx);
        let (state, message) =
            Spake2::<Ed25519Group>::start_a(&Password::new(code.as_bytes()), &id_a, &id_b);
        (
            Self {
                state,
                message: message.clone(),
            },
            message,
        )
    }

    /// Processes `PairResponse`. On success returns the shared secret and the
    /// confirmation for `PairConfirm`.
    ///
    /// Fails with [`PairingError::WrongCode`] when the accepting device does
    /// not know the same code - which is also what an impostor looks like.
    pub fn finish(
        self,
        ctx: &PairingContext<'_>,
        server_message: &[u8],
        server_confirm: &[u8; CONFIRM_LEN],
    ) -> Result<(PairingSecret, [u8; CONFIRM_LEN]), PairingError> {
        let key = Zeroizing::new(
            self.state
                .finish(server_message)
                .map_err(|_| PairingError::Malformed)?,
        );
        let keys = derive(&key, ctx, &self.message, server_message);
        if !constant_time_eq(&keys.server_confirm, server_confirm) {
            return Err(PairingError::WrongCode);
        }
        Ok((keys.secret, keys.client_confirm))
    }
}

/// Pairing state of the accepting device.
pub struct ServerPairing {
    keys: DerivedKeys,
}

impl ServerPairing {
    /// Processes `PairRequest`. Returns the state, the SPAKE2 message and the
    /// confirmation for `PairResponse`.
    pub fn respond(
        code: &PairingCode,
        ctx: &PairingContext<'_>,
        client_message: &[u8],
    ) -> Result<(Self, Vec<u8>, [u8; CONFIRM_LEN]), PairingError> {
        let (id_a, id_b) = identities(ctx);
        let (state, message) =
            Spake2::<Ed25519Group>::start_b(&Password::new(code.as_bytes()), &id_a, &id_b);
        let key = Zeroizing::new(
            state
                .finish(client_message)
                .map_err(|_| PairingError::Malformed)?,
        );
        let keys = derive(&key, ctx, client_message, &message);
        let confirm = keys.server_confirm;
        Ok((Self { keys }, message, confirm))
    }

    /// Processes `PairConfirm`. Returns the shared secret when the connecting
    /// device proved that it knows the code.
    pub fn finish(self, client_confirm: &[u8; CONFIRM_LEN]) -> Result<PairingSecret, PairingError> {
        if !constant_time_eq(&self.keys.client_confirm, client_confirm) {
            return Err(PairingError::WrongCode);
        }
        Ok(self.keys.secret.clone())
    }
}

struct ActiveCode {
    code: PairingCode,
    generation: u64,
    expires_at: Instant,
    attempts_used: u32,
    max_attempts: u32,
}

/// Public view of the active pairing code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingStatus {
    pub expires_in: Duration,
    pub attempts_left: u32,
}

/// Handle for one counted pairing attempt.
#[derive(Debug)]
pub struct PairingAttempt {
    pub code: PairingCode,
    generation: u64,
}

/// Owns the accepting device's pairing code and enforces its rules:
/// limited lifetime, limited number of attempts, single use.
#[derive(Default)]
pub struct PairingManager {
    active: Mutex<Option<ActiveCode>>,
    generations: Mutex<u64>,
}

impl PairingManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<ActiveCode>> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Activates pairing with a fresh code, replacing any previous code.
    pub fn start(&self, ttl: Duration, max_attempts: u32, digits: u8) -> PairingCode {
        let generation = {
            let mut next = self.generations.lock().unwrap_or_else(|p| p.into_inner());
            *next += 1;
            *next
        };
        let code = PairingCode::generate(digits);
        *self.lock() = Some(ActiveCode {
            code: code.clone(),
            generation,
            expires_at: Instant::now() + ttl,
            attempts_used: 0,
            max_attempts: max_attempts.max(1),
        });
        code
    }

    /// Deactivates pairing. Returns whether a code was active.
    pub fn cancel(&self) -> bool {
        self.lock().take().is_some()
    }

    /// State of the active code; `None` when pairing is not active.
    pub fn status(&self) -> Option<PairingStatus> {
        let mut guard = self.lock();
        let now = Instant::now();
        if guard.as_ref().is_some_and(|a| a.expires_at <= now) {
            *guard = None;
        }
        guard.as_ref().map(|a| PairingStatus {
            expires_in: a.expires_at - now,
            attempts_left: a.max_attempts - a.attempts_used,
        })
    }

    pub fn is_active(&self) -> bool {
        self.status().is_some()
    }

    /// Registers an attempt and hands out the code for the exchange.
    ///
    /// The attempt is counted *before* any answer is sent, so a peer that
    /// disconnects after learning whether its guess was right still used up
    /// one attempt.
    pub fn begin_attempt(&self) -> Result<PairingAttempt, PairingError> {
        let mut guard = self.lock();
        let Some(active) = guard.as_mut() else {
            return Err(PairingError::NotActive);
        };
        if active.expires_at <= Instant::now() {
            *guard = None;
            return Err(PairingError::Expired);
        }
        if active.attempts_used >= active.max_attempts {
            *guard = None;
            return Err(PairingError::Locked);
        }
        active.attempts_used += 1;
        Ok(PairingAttempt {
            code: active.code.clone(),
            generation: active.generation,
        })
    }

    /// Records that `attempt` failed. Invalidates the code when it was the
    /// last permitted attempt. Returns `true` when the code is now invalid.
    pub fn attempt_failed(&self, attempt: &PairingAttempt) -> bool {
        let mut guard = self.lock();
        match guard.as_ref() {
            Some(active) if active.generation == attempt.generation => {
                if active.attempts_used >= active.max_attempts {
                    *guard = None;
                    true
                } else {
                    false
                }
            }
            // The code was already replaced, cancelled or used.
            _ => true,
        }
    }

    /// Consumes the code after a successful pairing. Returns `false` when the
    /// code is no longer the active one (for example: another device paired
    /// with it first), in which case the pairing must not be stored.
    pub fn attempt_succeeded(&self, attempt: &PairingAttempt) -> bool {
        let mut guard = self.lock();
        match guard.as_ref() {
            Some(active)
                if active.generation == attempt.generation
                    && active.expires_at > Instant::now() =>
            {
                *guard = None;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BINDING: [u8; 32] = [0x42; 32];

    fn ids() -> (DeviceId, DeviceId) {
        (DeviceId::from_bytes([1; 32]), DeviceId::from_bytes([2; 32]))
    }

    fn ctx<'a>(c: &'a DeviceId, s: &'a DeviceId, binding: &'a [u8; 32]) -> PairingContext<'a> {
        PairingContext {
            client_id: c,
            server_id: s,
            channel_binding: binding,
        }
    }

    type Outcome = (
        Result<PairingSecret, PairingError>,
        Result<PairingSecret, PairingError>,
    );

    /// Runs the whole exchange; either side may use different inputs.
    fn exchange(
        client_code: &PairingCode,
        server_code: &PairingCode,
        client_ctx: &PairingContext<'_>,
        server_ctx: &PairingContext<'_>,
    ) -> Outcome {
        let (client, msg_a) = ClientPairing::start(client_code, client_ctx);
        let (server, msg_b, confirm_b) =
            ServerPairing::respond(server_code, server_ctx, &msg_a).unwrap();
        match client.finish(client_ctx, &msg_b, &confirm_b) {
            Ok((secret, confirm_a)) => (Ok(secret), server.finish(&confirm_a)),
            Err(e) => (Err(e), server.finish(&[0u8; 32])),
        }
    }

    #[test]
    fn code_generation() {
        for digits in [0u8, 6, 8, 12, 99] {
            let code = PairingCode::generate(digits);
            let expected = usize::from(digits.clamp(6, 12));
            assert_eq!(code.as_bytes().len(), expected);
            assert!(code.as_bytes().iter().all(u8::is_ascii_digit));
        }
        // Codes are not constant.
        let codes: std::collections::HashSet<String> = (0..50)
            .map(|_| PairingCode::generate(8).0.to_string())
            .collect();
        assert!(codes.len() > 45);
    }

    #[test]
    fn code_parsing_and_display() {
        let code = PairingCode::parse(" 1234-5678 ").unwrap();
        assert_eq!(code.display_grouped(), "1234 5678");
        assert_eq!(
            PairingCode::parse("123456").unwrap().display_grouped(),
            "123 456"
        );
        assert_eq!(code, PairingCode::parse("12345678").unwrap());
        for bad in ["", "12345", "1234567890123", "12a45678", "１２３４５６"] {
            assert_eq!(
                PairingCode::parse(bad).unwrap_err(),
                PairingError::InvalidCode,
                "{bad}"
            );
        }
        assert_eq!(format!("{code:?}"), "PairingCode(<redacted>)");
    }

    #[test]
    fn matching_codes_yield_the_same_secret() {
        let (c, s) = ids();
        let code = PairingCode::generate(8);
        let context = ctx(&c, &s, &BINDING);
        let (client, server) = exchange(&code, &code, &context, &context);
        assert_eq!(client.unwrap(), server.unwrap());
    }

    #[test]
    fn each_pairing_produces_a_different_secret() {
        let (c, s) = ids();
        let code = PairingCode::generate(8);
        let context = ctx(&c, &s, &BINDING);
        let first = exchange(&code, &code, &context, &context).0.unwrap();
        let second = exchange(&code, &code, &context, &context).0.unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn wrong_code_fails_on_both_sides() {
        let (c, s) = ids();
        let context = ctx(&c, &s, &BINDING);
        let (client, server) = exchange(
            &PairingCode::parse("11111111").unwrap(),
            &PairingCode::parse("22222222").unwrap(),
            &context,
            &context,
        );
        assert_eq!(client.unwrap_err(), PairingError::WrongCode);
        assert_eq!(server.unwrap_err(), PairingError::WrongCode);
    }

    #[test]
    fn exchange_is_bound_to_identities_and_tls_session() {
        let (c, s) = ids();
        let other = DeviceId::from_bytes([9; 32]);
        let code = PairingCode::generate(8);
        let good = ctx(&c, &s, &BINDING);

        // A different TLS session (relay / man in the middle).
        let other_binding = [0x43; 32];
        let (client, server) = exchange(&code, &code, &good, &ctx(&c, &s, &other_binding));
        assert_eq!(client.unwrap_err(), PairingError::WrongCode);
        assert!(server.is_err());

        // A different claimed client identity.
        let (client, _) = exchange(&code, &code, &good, &ctx(&other, &s, &BINDING));
        assert_eq!(client.unwrap_err(), PairingError::WrongCode);

        // A different server identity.
        let (client, _) = exchange(&code, &code, &good, &ctx(&c, &other, &BINDING));
        assert_eq!(client.unwrap_err(), PairingError::WrongCode);
    }

    #[test]
    fn malformed_messages_are_rejected() {
        let (c, s) = ids();
        let code = PairingCode::generate(8);
        let context = ctx(&c, &s, &BINDING);
        for bad in [&[][..], &[0u8; 5], &[0xFFu8; 33], &[0x41u8; 64]] {
            assert!(matches!(
                ServerPairing::respond(&code, &context, bad),
                Err(PairingError::Malformed)
            ));
        }
        // The client's own message replayed back to it is not a valid answer.
        let (client, msg_a) = ClientPairing::start(&code, &context);
        assert_eq!(
            client.finish(&context, &msg_a, &[0u8; 32]).unwrap_err(),
            PairingError::Malformed
        );
    }

    #[test]
    fn a_forged_client_confirmation_is_rejected() {
        let (c, s) = ids();
        let code = PairingCode::generate(8);
        let context = ctx(&c, &s, &BINDING);
        let (_client, msg_a) = ClientPairing::start(&code, &context);
        let (server, _msg_b, confirm_b) = ServerPairing::respond(&code, &context, &msg_a).unwrap();
        // Echoing the server's own confirmation must not work.
        assert_eq!(
            server.finish(&confirm_b).unwrap_err(),
            PairingError::WrongCode
        );
    }

    #[test]
    fn manager_limits_attempts() {
        let manager = PairingManager::new();
        assert_eq!(
            manager.begin_attempt().unwrap_err(),
            PairingError::NotActive
        );
        assert!(manager.status().is_none());

        manager.start(Duration::from_secs(60), 3, 8);
        assert_eq!(manager.status().unwrap().attempts_left, 3);
        for remaining in [2, 1] {
            let attempt = manager.begin_attempt().unwrap();
            assert!(!manager.attempt_failed(&attempt));
            assert_eq!(manager.status().unwrap().attempts_left, remaining);
        }
        // The last permitted attempt invalidates the code when it fails.
        let attempt = manager.begin_attempt().unwrap();
        assert!(manager.attempt_failed(&attempt));
        assert!(!manager.is_active());
        assert_eq!(
            manager.begin_attempt().unwrap_err(),
            PairingError::NotActive
        );
    }

    #[test]
    fn manager_locks_when_attempts_are_abandoned() {
        // Attempts that never report a result (peer vanished) still count.
        let manager = PairingManager::new();
        manager.start(Duration::from_secs(60), 2, 8);
        manager.begin_attempt().unwrap();
        manager.begin_attempt().unwrap();
        assert_eq!(manager.begin_attempt().unwrap_err(), PairingError::Locked);
        assert!(!manager.is_active());
    }

    #[test]
    fn manager_code_is_single_use() {
        let manager = PairingManager::new();
        manager.start(Duration::from_secs(60), 5, 8);
        let first = manager.begin_attempt().unwrap();
        let second = manager.begin_attempt().unwrap();
        assert!(manager.attempt_succeeded(&first));
        assert!(!manager.is_active());
        // A concurrent attempt with the same code cannot complete any more.
        assert!(!manager.attempt_succeeded(&second));
        assert_eq!(
            manager.begin_attempt().unwrap_err(),
            PairingError::NotActive
        );
    }

    #[test]
    fn manager_expires_codes() {
        let manager = PairingManager::new();
        manager.start(Duration::from_millis(30), 5, 8);
        let attempt = manager.begin_attempt().unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            !manager.attempt_succeeded(&attempt),
            "an expired code must not complete"
        );
        manager.start(Duration::from_millis(30), 5, 8);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(manager.begin_attempt().unwrap_err(), PairingError::Expired);
        assert!(manager.status().is_none());
    }

    #[test]
    fn a_new_code_replaces_the_old_one() {
        let manager = PairingManager::new();
        let old = manager.start(Duration::from_secs(60), 5, 8);
        let stale = manager.begin_attempt().unwrap();
        let new = manager.start(Duration::from_secs(60), 5, 8);
        assert_eq!(manager.status().unwrap().attempts_left, 5);
        assert!(!manager.attempt_succeeded(&stale));
        assert!(manager.is_active(), "the new code stays active");
        assert_eq!(manager.begin_attempt().unwrap().code, new);
        // Astronomically unlikely to collide; guards against a constant code.
        assert_ne!(old, new);
        assert!(manager.cancel());
        assert!(!manager.cancel());
    }
}
