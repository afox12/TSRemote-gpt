//! Cryptographically secure random values (operating system generator).

use ring::rand::{SecureRandom, SystemRandom};
use tsremote_core::SessionId;

/// Fills `out` with random bytes.
///
/// # Panics
///
/// Panics when the operating system generator fails. Continuing with
/// predictable values would silently break every security property.
pub fn fill(out: &mut [u8]) {
    SystemRandom::new()
        .fill(out)
        .expect("the operating system random generator failed");
}

/// `N` random bytes.
pub fn bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    fill(&mut out);
    out
}

/// A fresh random session identifier (never all-zero).
pub fn session_id() -> SessionId {
    loop {
        let id = SessionId::from_bytes(bytes());
        if !id.is_zero() {
            return id;
        }
    }
}

/// A uniformly distributed integer in `0..bound` (rejection sampling, so
/// there is no modulo bias). `bound` must be non-zero.
pub fn below(bound: u64) -> u64 {
    assert!(bound > 0, "bound must be non-zero");
    let zone = u64::MAX - (u64::MAX % bound);
    loop {
        let value = u64::from_le_bytes(bytes());
        if value < zone {
            return value % bound;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_differ() {
        assert_ne!(bytes::<32>(), bytes::<32>());
        assert_ne!(session_id(), session_id());
        assert!(!session_id().is_zero());
    }

    #[test]
    fn below_respects_the_bound() {
        for bound in [1u64, 2, 10, 1_000_000, u64::MAX] {
            for _ in 0..200 {
                assert!(below(bound) < bound);
            }
        }
        // Every value of a small range shows up.
        let mut seen = [false; 10];
        for _ in 0..2000 {
            seen[below(10) as usize] = true;
        }
        assert!(seen.iter().all(|s| *s));
    }
}
