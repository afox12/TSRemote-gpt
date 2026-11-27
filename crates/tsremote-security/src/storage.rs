//! Files encrypted with the Windows Data Protection API.
//!
//! ```text
//! file = "TSRS" | format version (1) | DPAPI blob
//! ```
//!
//! The DPAPI entropy contains the purpose of the file, so a protected trust
//! store cannot be passed off as a protected identity and vice versa.

use std::path::Path;

use tsremote_core::paths::write_atomic;
use tsremote_platform::dpapi;
use zeroize::Zeroizing;

use crate::error::{Result, SecurityError};

const MAGIC: &[u8; 4] = b"TSRS";
const FORMAT_VERSION: u8 = 1;

/// Largest protected file this build will read.
const MAX_FILE_LEN: u64 = 4 * 1024 * 1024;

fn entropy(purpose: &str) -> Vec<u8> {
    format!("tsremote/sealed/v1/{purpose}").into_bytes()
}

/// Encrypts `plaintext` for the current account and writes it atomically.
pub fn seal_to_file(path: &Path, purpose: &str, plaintext: &[u8]) -> Result<()> {
    let blob = dpapi::protect(plaintext, &entropy(purpose))?;
    let mut data = Vec::with_capacity(5 + blob.len());
    data.extend_from_slice(MAGIC);
    data.push(FORMAT_VERSION);
    data.extend_from_slice(&blob);
    write_atomic(path, &data)?;
    Ok(())
}

/// Reads and decrypts a file written by [`seal_to_file`].
///
/// Returns `Ok(None)` when the file does not exist. A file that exists but
/// cannot be decrypted is an error; it is never treated as absent.
pub fn open_from_file(path: &Path, purpose: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let corrupt = |reason: &str| SecurityError::Corrupt {
        path: path.display().to_string(),
        reason: reason.to_owned(),
    };
    let metadata = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SecurityError::Storage(format!("{}: {e}", path.display()))),
    };
    if metadata.len() > MAX_FILE_LEN {
        return Err(corrupt("the file is larger than any valid protected file"));
    }
    let data = std::fs::read(path)
        .map_err(|e| SecurityError::Storage(format!("{}: {e}", path.display())))?;
    if data.len() < 5 || &data[..4] != MAGIC {
        return Err(corrupt("not a TS Remote protected file"));
    }
    if data[4] != FORMAT_VERSION {
        return Err(corrupt("unsupported format version"));
    }
    let plaintext = dpapi::unprotect(&data[5..], &entropy(purpose))
        .map_err(|_| corrupt("decryption failed"))?;
    Ok(Some(Zeroizing::new(plaintext)))
}

#[cfg(test)]
pub(crate) fn test_dir(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "tsremote-security-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_no_plaintext_on_disk() {
        let dir = test_dir("seal");
        let path = dir.join("value.dpapi");
        let secret = b"very secret device key 0123456789";
        seal_to_file(&path, "identity", secret).unwrap();
        let on_disk = std::fs::read(&path).unwrap();
        assert!(on_disk.starts_with(b"TSRS\x01"));
        assert!(!on_disk.windows(secret.len()).any(|w| w == secret));
        assert_eq!(
            open_from_file(&path, "identity")
                .unwrap()
                .unwrap()
                .as_slice(),
            secret
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_file_is_none() {
        let dir = test_dir("missing");
        assert!(
            open_from_file(&dir.join("nope"), "identity")
                .unwrap()
                .is_none()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn purpose_mismatch_and_damage_are_errors() {
        let dir = test_dir("damage");
        let path = dir.join("value.dpapi");
        seal_to_file(&path, "trust", b"data").unwrap();
        assert!(matches!(
            open_from_file(&path, "identity"),
            Err(SecurityError::Corrupt { .. })
        ));

        let mut data = std::fs::read(&path).unwrap();
        let last = data.len() - 1;
        data[last] ^= 0xFF;
        std::fs::write(&path, &data).unwrap();
        assert!(matches!(
            open_from_file(&path, "trust"),
            Err(SecurityError::Corrupt { .. })
        ));

        std::fs::write(&path, b"plain text").unwrap();
        assert!(matches!(
            open_from_file(&path, "trust"),
            Err(SecurityError::Corrupt { .. })
        ));
        std::fs::write(&path, b"TSRS\x09abc").unwrap();
        assert!(matches!(
            open_from_file(&path, "trust"),
            Err(SecurityError::Corrupt { .. })
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
