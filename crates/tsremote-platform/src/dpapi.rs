//! Protecting secrets at rest with the Windows Data Protection API.
//!
//! Data is bound to the account that protects it: the service account
//! (LocalSystem) for the installed service, the logged-in user for console
//! mode. The machine-wide scope (`CRYPTPROTECT_LOCAL_MACHINE`) is deliberately
//! not used, because it would let every process on the computer decrypt the
//! device key.

use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;
use zeroize::Zeroize;

use crate::error::{PlatformError, Result};
use crate::util::{LocalMem, to_wide};

/// Upper bound for a protected blob; guards the `u32` length conversion.
const MAX_BLOB_LEN: usize = 16 * 1024 * 1024;

fn blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    if data.len() > MAX_BLOB_LEN {
        return Err(PlatformError::InvalidArgument(format!(
            "{} bytes are too many for DPAPI",
            data.len()
        )));
    }
    Ok(CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        // DPAPI only reads through this pointer.
        pbData: data.as_ptr().cast_mut(),
    })
}

/// Copies a blob returned by DPAPI and releases it. When `wipe` is set the
/// Windows-allocated buffer is zeroed before it is freed.
fn take_output(out: CRYPT_INTEGER_BLOB, wipe: bool) -> Vec<u8> {
    let memory = LocalMem(out.pbData.cast());
    if out.pbData.is_null() || out.cbData == 0 {
        return Vec::new();
    }
    // SAFETY: DPAPI returned a buffer of `cbData` bytes at `pbData`, which
    // stays valid until `memory` is dropped at the end of this function.
    let slice = unsafe { std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize) };
    let copy = slice.to_vec();
    if wipe {
        slice.zeroize();
    }
    drop(memory);
    copy
}

/// Encrypts `plaintext` for the current account.
///
/// `entropy` is an application-specific value mixed into the key derivation;
/// the same value must be passed to [`unprotect`]. It separates TS Remote's
/// data from other applications of the same account and is not a secret.
pub fn protect(plaintext: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    let input = blob(plaintext)?;
    let entropy_blob = blob(entropy)?;
    let description = to_wide("TS Remote")?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: all pointers reference live buffers for the duration of the
    // call; `output` receives a LocalAlloc'ed buffer released by `take_output`.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR(description.as_ptr()),
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(PlatformError::win32("CryptProtectData"))?;
    Ok(take_output(output, false))
}

/// Decrypts data produced by [`protect`] under the same account and entropy.
///
/// The returned buffer holds a secret; callers should wrap it in
/// `zeroize::Zeroizing`.
pub fn unprotect(ciphertext: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    let input = blob(ciphertext)?;
    let entropy_blob = blob(entropy)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `protect`.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(PlatformError::win32("CryptUnprotectData"))?;
    Ok(take_output(output, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let secret = b"device private key material";
        let protected = protect(secret, b"entropy").unwrap();
        assert_ne!(protected.as_slice(), secret.as_slice());
        assert!(protected.len() > secret.len());
        assert!(
            !protected.windows(secret.len()).any(|w| w == secret),
            "plaintext must not appear in the protected blob"
        );
        assert_eq!(unprotect(&protected, b"entropy").unwrap(), secret);
    }

    #[test]
    fn empty_input_round_trips() {
        let protected = protect(b"", b"e").unwrap();
        assert!(unprotect(&protected, b"e").unwrap().is_empty());
    }

    #[test]
    fn wrong_entropy_is_rejected() {
        let protected = protect(b"secret", b"right").unwrap();
        assert!(unprotect(&protected, b"wrong").is_err());
    }

    #[test]
    fn tampered_data_is_rejected() {
        let mut protected = protect(b"secret", b"e").unwrap();
        let last = protected.len() - 1;
        protected[last] ^= 0x01;
        assert!(unprotect(&protected, b"e").is_err());
        assert!(unprotect(b"definitely not a DPAPI blob", b"e").is_err());
        assert!(unprotect(b"", b"e").is_err());
    }

    #[test]
    fn each_protection_is_randomised() {
        let a = protect(b"same input", b"e").unwrap();
        let b = protect(b"same input", b"e").unwrap();
        assert_ne!(a, b);
    }
}
