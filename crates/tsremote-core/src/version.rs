//! Product name and version constants.

use std::cmp::Ordering;

/// Human readable product name.
pub const APP_NAME: &str = "TS Remote";

/// Directory name used below `%ProgramData%` / `%LOCALAPPDATA%`.
pub const APP_DIR_NAME: &str = "TSRemote";

/// Name of the Windows service.
pub const SERVICE_NAME: &str = "TSRemoteService";

/// Display name of the Windows service.
pub const SERVICE_DISPLAY_NAME: &str = "TS Remote Service";

/// Description shown in the Windows service manager.
pub const SERVICE_DESCRIPTION: &str = "Peer-to-peer remote control over Tailscale (QUIC). Handles networking, device \
     authentication and sessions for TS Remote.";

/// Semantic version of this build (from `Cargo.toml`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Oldest background this window/CLI can reuse. Bump this only when background
/// behavior or protocol support is required, not for presentation-only changes.
/// IPC compatibility and background/desktop-agent consistency are checked too.
pub const MIN_BACKGROUND_VERSION: &str = "0.2.12";

/// Whether a recognized background version meets this build's minimum.
/// Unknown versions are errors, never a reason to replace a running background.
pub fn background_compatible(background: &str, minimum: &str) -> Result<bool, String> {
    compare_versions(background, minimum).map(|order| order != Ordering::Less)
}

fn parse_version(version: &str) -> Result<([u64; 3], Option<&str>), String> {
    let invalid = || format!("Unrecognized TS Remote version: {version}");
    let valid_identifiers = |text: &str| {
        !text.is_empty()
            && text.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    let base = match version.split_once('+') {
        Some((base, build)) if valid_identifiers(build) => base,
        Some(_) => return Err(invalid()),
        None => version,
    };
    let (numbers, prerelease) = match base.split_once('-') {
        Some((numbers, prerelease)) if valid_identifiers(prerelease) => (numbers, Some(prerelease)),
        Some(_) => return Err(invalid()),
        None => (base, None),
    };
    let parts: Vec<_> = numbers.split('.').collect();
    if parts.len() != 3 {
        return Err(invalid());
    }
    let mut parsed = [0; 3];
    for (index, part) in parts.into_iter().enumerate() {
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return Err(invalid());
        }
        parsed[index] = part.parse().map_err(|_| invalid())?;
    }
    if prerelease.is_some_and(|text| {
        text.split('.').any(|part| {
            part.len() > 1 && part.starts_with('0') && part.bytes().all(|b| b.is_ascii_digit())
        })
    }) {
        return Err(invalid());
    }
    Ok((parsed, prerelease))
}

/// Compare recognized semantic versions without depending on the app version
/// currently being built. Build metadata does not affect precedence.
pub fn compare_versions(left: &str, right: &str) -> Result<Ordering, String> {
    let (left_numbers, left_pre) = parse_version(left)?;
    let (right_numbers, right_pre) = parse_version(right)?;
    let numbers = left_numbers.cmp(&right_numbers);
    if numbers != Ordering::Equal {
        return Ok(numbers);
    }
    Ok(match (left_pre, right_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left), Some(right)) => {
            let compare_part = |left: &str, right: &str| {
                let numeric = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
                match (numeric(left), numeric(right)) {
                    (true, true) => left.len().cmp(&right.len()).then_with(|| left.cmp(right)),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    _ => left.cmp(right),
                }
            };
            let mut left = left.split('.');
            let mut right = right.split('.');
            loop {
                match (left.next(), right.next()) {
                    (Some(left), Some(right)) => {
                        let order = compare_part(left, right);
                        if order != Ordering::Equal {
                            break order;
                        }
                    }
                    (Some(_), None) => break Ordering::Greater,
                    (None, Some(_)) => break Ordering::Less,
                    (None, None) => break Ordering::Equal,
                }
            }
        }
    })
}

/// File name of the product.
pub mod exe {
    /// The only program: window, command line tool, Windows service and
    /// desktop agent. The role is chosen by the arguments (none: window;
    /// `service run`, `service console`, `agent`, or a command).
    pub const MAIN: &str = "tsremote.exe";
}

/// `"TS Remote 0.1.0"`.
pub fn banner() -> String {
    format!("{APP_NAME} {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatibility_is_independent_of_a_later_window_release() {
        assert!(background_compatible(VERSION, MIN_BACKGROUND_VERSION).unwrap());
        assert!(background_compatible("0.2.7", "0.2.7").unwrap());
        assert!(background_compatible("0.2.10", "0.2.7").unwrap());
        assert!(!background_compatible("0.2.6", "0.2.7").unwrap());
        assert!(!background_compatible("0.2.7-beta.1", "0.2.7").unwrap());
    }

    #[test]
    fn semantic_precedence_preserves_prereleases_and_ignores_build_metadata() {
        for (left, right, wanted) in [
            ("0.2.4", "0.2.4-beta.1", Ordering::Greater),
            ("0.2.4-beta.10", "0.2.4-beta.2", Ordering::Greater),
            ("0.2.4+build.2", "0.2.4", Ordering::Equal),
            ("0.2.7-alpha.1", "0.2.7-alpha", Ordering::Greater),
            ("0.2.7-1", "0.2.7-alpha", Ordering::Less),
            ("0.2.7", "0.2.8", Ordering::Less),
        ] {
            assert_eq!(compare_versions(left, right).unwrap(), wanted);
        }
    }

    #[test]
    fn unrecognized_versions_fail_closed() {
        for invalid in [
            "unknown",
            "0.2",
            "0.02.7",
            "0.2.7-01",
            "0.2.7+",
            "0.2.7+bad!",
            "0.2.7-alpha..1",
        ] {
            assert!(background_compatible(invalid, "0.2.7").is_err());
            assert!(compare_versions("0.2.7", invalid).is_err());
        }
    }
}
