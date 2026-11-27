//! Ownership checks and access control for files and directories.
//!
//! A service running as LocalSystem must not trust files that an ordinary
//! user could have planted. `%ProgramData%` lets every user create new
//! sub-directories, so before the service uses its data directory it checks
//! who owns it and replaces the inherited access control list.

use std::path::Path;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows::core::PCWSTR;

use crate::error::{PlatformError, Result};
use crate::security::{SecurityDescriptor, sid_to_string, validate_sid_text};
use crate::util::{LocalMem, to_wide};

/// Full control for LocalSystem and Administrators only, inherited by
/// everything below the directory. Nobody else gets any access.
pub const SDDL_ADMIN_ONLY_TREE: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Full control for LocalSystem and one user, inherited by everything below.
pub fn sddl_user_only_tree(user_sid: &str) -> Result<String> {
    validate_sid_text(user_sid)?;
    Ok(format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{user_sid})"))
}

fn win32_result(
    context: &'static str,
    code: windows::Win32::Foundation::WIN32_ERROR,
) -> Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(PlatformError::Win32 {
            context,
            source: windows::core::Error::from_hresult(code.to_hresult()),
        })
    }
}

/// SID of the owner of a file or directory.
pub fn owner_sid(path: &Path) -> Result<String> {
    let wide = to_wide(path)?;
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is NUL-terminated; the out pointers are valid. On
    // success `descriptor` owns the memory `owner` points into.
    let code = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut descriptor,
        )
    };
    win32_result("GetNamedSecurityInfoW", code)?;
    let memory = LocalMem(descriptor.0);
    let sid = sid_to_string(owner);
    drop(memory);
    sid
}

/// Replaces the access control list of `path` with the DACL described by
/// `sddl` and stops inheritance from the parent directory. Inheritable
/// entries are propagated to existing children by Windows.
pub fn apply_protected_dacl(path: &Path, sddl: &str) -> Result<()> {
    let descriptor = SecurityDescriptor::from_sddl(sddl)?;
    let dacl = descriptor.dacl()?;
    let wide = to_wide(path)?;
    // SAFETY: `wide` is NUL-terminated and `dacl` points into `descriptor`,
    // which is alive until the end of this function.
    let code = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl),
            None,
        )
    };
    win32_result("SetNamedSecurityInfoW", code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::current_user_sid;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tsremote-platform-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn owner_of_a_new_directory_is_known() {
        let dir = temp_dir("owner");
        let owner = owner_sid(&dir).unwrap();
        // A normal process owns what it creates; an elevated one creates
        // objects owned by the Administrators group.
        let me = current_user_sid().unwrap();
        assert!(
            owner == me || owner == crate::security::SID_ADMINISTRATORS,
            "{owner}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn owner_of_missing_path_is_an_error() {
        let missing = std::env::temp_dir().join("tsremote-platform-missing-path-xyz");
        assert!(owner_sid(&missing).is_err());
    }

    #[test]
    fn protected_dacl_keeps_owner_access_and_applies_to_children() {
        let dir = temp_dir("dacl");
        let sddl = sddl_user_only_tree(&current_user_sid().unwrap()).unwrap();
        apply_protected_dacl(&dir, &sddl).unwrap();
        // The owner can still create and read files below the directory.
        let file = dir.join("child.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        let dir = temp_dir("bad");
        assert!(apply_protected_dacl(&dir, "not sddl").is_err());
        assert!(
            apply_protected_dacl(&dir, "O:SY").is_err(),
            "a DACL is required"
        );
        assert!(sddl_user_only_tree("S-1-1-0)(A;;FA;;;WD").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
