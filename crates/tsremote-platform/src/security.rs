//! Security descriptors, access tokens and SIDs.

use std::ffi::c_void;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    ACL, GetSecurityDescriptorDacl, GetTokenInformation, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenIntegrityLevel, TokenSessionId, TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::error::{PlatformError, Result};
use crate::util::{LocalMem, OwnedHandle, to_wide};

/// SID of the LocalSystem account.
pub const SID_LOCAL_SYSTEM: &str = "S-1-5-18";
/// SID of the built-in Administrators group.
pub const SID_ADMINISTRATORS: &str = "S-1-5-32-544";
/// SID of the TrustedInstaller service account.
pub const SID_TRUSTED_INSTALLER: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// A self-relative security descriptor built from an SDDL string.
pub struct SecurityDescriptor {
    raw: PSECURITY_DESCRIPTOR,
}

// SAFETY: the descriptor is immutable after creation and owned by this value.
unsafe impl Send for SecurityDescriptor {}
// SAFETY: see above; shared access only reads the descriptor.
unsafe impl Sync for SecurityDescriptor {}

impl SecurityDescriptor {
    /// Parses a security descriptor in SDDL form, e.g. `D:P(A;;GA;;;SY)`.
    pub fn from_sddl(sddl: &str) -> Result<Self> {
        let wide = to_wide(sddl)?;
        let mut raw = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `wide` is NUL-terminated and outlives the call; `raw`
        // receives a LocalAlloc'ed descriptor released in `Drop`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut raw,
                None,
            )
        }
        .map_err(PlatformError::win32(
            "ConvertStringSecurityDescriptorToSecurityDescriptorW",
        ))?;
        Ok(Self { raw })
    }

    /// Raw pointer to the descriptor, valid while `self` is alive.
    pub fn as_ptr(&self) -> *mut c_void {
        self.raw.0
    }

    /// `SECURITY_ATTRIBUTES` referring to this descriptor (handles are not
    /// inheritable). Valid while `self` is alive.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.raw.0,
            bInheritHandle: BOOL(0),
        }
    }

    /// The discretionary ACL inside the descriptor, valid while `self` is alive.
    pub(crate) fn dacl(&self) -> Result<*mut ACL> {
        let mut present = BOOL(0);
        let mut defaulted = BOOL(0);
        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `raw` is a valid descriptor; the out pointers are valid.
        unsafe { GetSecurityDescriptorDacl(self.raw, &mut present, &mut acl, &mut defaulted) }
            .map_err(PlatformError::win32("GetSecurityDescriptorDacl"))?;
        if !present.as_bool() || acl.is_null() {
            return Err(PlatformError::InvalidArgument(
                "the security descriptor has no DACL".to_owned(),
            ));
        }
        Ok(acl)
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        drop(LocalMem(self.raw.0));
    }
}

/// Converts a SID to its string form (`S-1-5-...`).
pub(crate) fn sid_to_string(sid: PSID) -> Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: `sid` points to a valid SID owned by the caller; `text`
    // receives a LocalAlloc'ed string released below.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }
        .map_err(PlatformError::win32("ConvertSidToStringSidW"))?;
    let memory = LocalMem(text.0.cast());
    // SAFETY: on success `text` is a valid NUL-terminated string.
    let value = unsafe { text.to_string() }
        .map_err(|e| PlatformError::InvalidArgument(format!("SID is not valid UTF-16: {e}")));
    drop(memory);
    value
}

/// Facts about an access token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    /// SID of the account the token belongs to.
    pub user_sid: String,
    /// Terminal Services session the token is associated with.
    pub session_id: u32,
    /// Whether the token is elevated (administrator rights in effect).
    pub elevated: bool,
}

impl TokenInfo {
    pub fn is_system(&self) -> bool {
        self.user_sid == SID_LOCAL_SYSTEM
    }
}

/// Reads user, session and elevation from `token` (needs `TOKEN_QUERY`).
pub(crate) fn query_token(token: HANDLE) -> Result<TokenInfo> {
    // --- user SID ---------------------------------------------------------
    let mut needed = 0u32;
    // SAFETY: a size query with no buffer; expected to fail and set `needed`.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return Err(PlatformError::Win32 {
            context: "GetTokenInformation(TokenUser) size query",
            source: windows::core::Error::from_thread(),
        });
    }
    // u64 elements give the alignment TOKEN_USER (which holds a pointer) needs.
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: `buffer` is at least `needed` bytes and suitably aligned.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .map_err(PlatformError::win32("GetTokenInformation(TokenUser)"))?;
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID
    // pointer refers into the same buffer, which is still alive here.
    let user_sid = unsafe {
        let token_user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        sid_to_string(token_user.User.Sid)?
    };

    // --- session id -------------------------------------------------------
    let mut session_id = 0u32;
    let mut returned = 0u32;
    // SAFETY: the buffer is a u32, as required for TokenSessionId.
    unsafe {
        GetTokenInformation(
            token,
            TokenSessionId,
            Some((&raw mut session_id).cast()),
            std::mem::size_of::<u32>() as u32,
            &mut returned,
        )
    }
    .map_err(PlatformError::win32("GetTokenInformation(TokenSessionId)"))?;

    // --- elevation --------------------------------------------------------
    let mut elevation = TOKEN_ELEVATION::default();
    // SAFETY: the buffer is a TOKEN_ELEVATION, as required for TokenElevation.
    unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .map_err(PlatformError::win32("GetTokenInformation(TokenElevation)"))?;

    Ok(TokenInfo {
        user_sid,
        session_id,
        elevated: elevation.TokenIsElevated != 0,
    })
}

/// Token facts of the current process.
pub fn current_token_info() -> Result<TokenInfo> {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo handle of the current process is always valid.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(PlatformError::win32("OpenProcessToken"))?;
    let token = OwnedHandle(token);
    query_token(token.raw())
}

/// SID of the account running the current process.
pub fn current_user_sid() -> Result<String> {
    Ok(current_token_info()?.user_sid)
}

/// Whether the current process runs elevated. Errors count as "not elevated".
pub fn is_elevated() -> bool {
    current_token_info().map(|t| t.elevated).unwrap_or(false)
}

/// Windows mandatory integrity level, used by UIPI to restrict input.
///
/// Elevation alone is not the comparison Windows makes: a process may only
/// inject input into a process at an equal or lower integrity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct IntegrityLevel(pub u32);

impl IntegrityLevel {
    pub const LOW: Self = Self(0x1000);
    pub const MEDIUM: Self = Self(0x2000);
    pub const HIGH: Self = Self(0x3000);
    pub const SYSTEM: Self = Self(0x4000);

    /// Whether UIPI's integrity-level comparison permits this direction.
    /// This does not grant permission or access to another desktop.
    pub fn can_inject_into(self, target: Self) -> bool {
        self >= target
    }
}

/// Reads the mandatory integrity level of a token opened with `TOKEN_QUERY`.
pub(crate) fn query_integrity_level(token: HANDLE) -> Result<IntegrityLevel> {
    let mut needed = 0u32;
    // SAFETY: a size query has no output buffer.
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed < std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 {
        return Err(PlatformError::Win32 {
            context: "GetTokenInformation(TokenIntegrityLevel) size query",
            source: windows::core::Error::from_thread(),
        });
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: the buffer is suitably aligned and has at least `needed` bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .map_err(PlatformError::win32(
        "GetTokenInformation(TokenIntegrityLevel)",
    ))?;
    // SAFETY: Windows returned a TOKEN_MANDATORY_LABEL, whose SID points
    // into `buffer`; the buffer stays alive while the SID is converted.
    let sid = unsafe {
        let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        sid_to_string(label.Label.Sid)?
    };
    // Mandatory-label SIDs use authority 16 and their RID is the level.
    let level = sid
        .strip_prefix("S-1-16-")
        .and_then(|rid| rid.parse::<u32>().ok())
        .ok_or_else(|| PlatformError::InvalidArgument("invalid integrity-level SID".into()))?;
    Ok(IntegrityLevel(level))
}

/// Mandatory integrity level of this process (a read-only query).
pub fn current_integrity_level() -> Result<IntegrityLevel> {
    let mut token = HANDLE::default();
    // SAFETY: the current-process pseudo handle is valid and the out pointer lives.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(PlatformError::win32("OpenProcessToken"))?;
    query_integrity_level(OwnedHandle(token).raw())
}

/// Whether `sid` designates a principal that only administrators control:
/// LocalSystem, the Administrators group or TrustedInstaller.
pub fn is_admin_controlled_sid(sid: &str) -> bool {
    matches!(
        sid,
        SID_LOCAL_SYSTEM | SID_ADMINISTRATORS | SID_TRUSTED_INSTALLER
    )
}

/// Checks that a string looks like a SID before it is embedded in SDDL.
pub(crate) fn validate_sid_text(sid: &str) -> Result<()> {
    let ok = sid.starts_with("S-1-")
        && sid.len() <= 184
        && sid[2..]
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    if ok {
        Ok(())
    } else {
        Err(PlatformError::InvalidArgument(format!(
            "{sid:?} is not a SID"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sddl_parsing() {
        let sd = SecurityDescriptor::from_sddl("D:P(A;;GA;;;SY)(A;;GA;;;BA)").unwrap();
        assert!(!sd.as_ptr().is_null());
        assert!(!sd.dacl().unwrap().is_null());
        assert_eq!(sd.attributes().lpSecurityDescriptor, sd.as_ptr());

        assert!(SecurityDescriptor::from_sddl("this is not sddl").is_err());
        assert!(SecurityDescriptor::from_sddl("D:P(A;;GA;;;NOPE)").is_err());
    }

    #[test]
    fn descriptor_without_dacl_is_rejected_for_dacl_use() {
        let owner_only = SecurityDescriptor::from_sddl("O:SY").unwrap();
        assert!(owner_only.dacl().is_err());
    }

    #[test]
    fn current_token_is_readable() {
        let info = current_token_info().unwrap();
        assert!(info.user_sid.starts_with("S-1-5-"), "{}", info.user_sid);
        validate_sid_text(&info.user_sid).unwrap();
        assert_eq!(current_user_sid().unwrap(), info.user_sid);
        assert_eq!(is_elevated(), info.elevated);
        // The SID can be used inside SDDL.
        SecurityDescriptor::from_sddl(&format!("D:P(A;;GA;;;{})", info.user_sid)).unwrap();
    }

    #[test]
    fn integrity_level_comparison_matches_uipi_direction() {
        assert!(IntegrityLevel::HIGH.can_inject_into(IntegrityLevel::MEDIUM));
        assert!(IntegrityLevel::MEDIUM.can_inject_into(IntegrityLevel::MEDIUM));
        assert!(!IntegrityLevel::MEDIUM.can_inject_into(IntegrityLevel::HIGH));
        assert!(!IntegrityLevel::HIGH.can_inject_into(IntegrityLevel::SYSTEM));
        assert!(current_integrity_level().unwrap().0 > 0);
    }

    #[test]
    fn admin_controlled_sids() {
        assert!(is_admin_controlled_sid(SID_LOCAL_SYSTEM));
        assert!(is_admin_controlled_sid(SID_ADMINISTRATORS));
        assert!(is_admin_controlled_sid(SID_TRUSTED_INSTALLER));
        assert!(!is_admin_controlled_sid("S-1-5-21-1-2-3-1001"));
        assert!(!is_admin_controlled_sid("S-1-1-0"));
    }

    #[test]
    fn sid_text_validation() {
        validate_sid_text("S-1-5-18").unwrap();
        validate_sid_text("S-1-5-21-1004336348-1177238915-682003330-1001").unwrap();
        for bad in [
            "",
            "S-1-",
            "S-1-5-18)(A;;GA;;;WD",
            "X-1-5-18",
            "S-1-5--18",
            "S-1-5-1a",
        ] {
            assert!(validate_sid_text(bad).is_err(), "{bad:?}");
        }
    }
}
