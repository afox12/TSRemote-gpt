//! Protocol version and negotiation.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A TSRP protocol version.
///
/// * A different `major` means the wire format is incompatible.
/// * A higher `minor` only adds message types or extensions; peers negotiate
///   the highest version both support during the hello exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
}

impl Version {
    /// TSRP 1.0, the version shipped with TS Remote V0.1.
    pub const V1_0: Version = Version { major: 1, minor: 0 };

    /// Newest version implemented by this build.
    pub const CURRENT: Version = Version { major: 1, minor: 5 };

    /// Oldest version this build still accepts.
    pub const MIN_SUPPORTED: Version = Self::V1_0;

    pub const fn new(major: u8, minor: u8) -> Self {
        Self { major, minor }
    }

    /// Returns `true` when this build can parse frames of `self`.
    pub fn is_supported(self) -> bool {
        self >= Self::MIN_SUPPORTED && self.major <= Self::CURRENT.major
    }

    /// Picks the highest version contained in both `[local_min, local_max]`
    /// and `[peer_min, peer_max]`, or `None` when the ranges do not overlap or
    /// a range is inverted.
    pub fn negotiate(
        local_min: Version,
        local_max: Version,
        peer_min: Version,
        peer_max: Version,
    ) -> Option<Version> {
        if local_min > local_max || peer_min > peer_max {
            return None;
        }
        let highest = local_max.min(peer_max);
        let lowest = local_min.max(peer_min);
        (highest >= lowest).then_some(highest)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: fn(u8, u8) -> Version = Version::new;

    #[test]
    fn ordering_is_major_then_minor() {
        assert!(V(1, 9) < V(2, 0));
        assert!(V(1, 1) > V(1, 0));
    }

    #[test]
    fn negotiation_picks_highest_common() {
        assert_eq!(
            Version::negotiate(V(1, 0), V(1, 3), V(1, 1), V(1, 2)),
            Some(V(1, 2))
        );
        assert_eq!(
            Version::negotiate(V(1, 0), V(1, 0), V(1, 0), V(1, 5)),
            Some(V(1, 0))
        );
    }

    #[test]
    fn negotiation_fails_without_overlap() {
        assert_eq!(Version::negotiate(V(1, 0), V(1, 0), V(2, 0), V(2, 1)), None);
        assert_eq!(Version::negotiate(V(1, 2), V(1, 3), V(1, 0), V(1, 1)), None);
    }

    #[test]
    fn inverted_ranges_are_rejected() {
        assert_eq!(Version::negotiate(V(1, 0), V(1, 0), V(1, 5), V(1, 0)), None);
    }

    #[test]
    fn support_check() {
        assert!(Version::CURRENT.is_supported());
        assert!(!V(0, 9).is_supported());
        assert!(!V(2, 0).is_supported());
    }
}
