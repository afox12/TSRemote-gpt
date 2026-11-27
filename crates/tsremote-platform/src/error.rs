//! Platform errors.

/// Win32 error code `ERROR_ACCESS_DENIED`.
const ERROR_ACCESS_DENIED: i32 = 5;
/// Win32 error code `ERROR_PRIVILEGE_NOT_HELD`.
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// Failure of a platform operation.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// A Win32 call failed.
    #[error("{context}: {source}")]
    Win32 {
        context: &'static str,
        #[source]
        source: windows::core::Error,
    },

    /// An I/O operation failed.
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    /// The operation needs rights the current process does not have.
    #[error("access denied: {0}")]
    AccessDenied(String),

    /// The Windows service is not installed.
    #[error("the service {0} is not installed")]
    ServiceNotInstalled(String),

    /// A service control operation failed.
    #[error("service control failed: {0}")]
    Service(String),

    /// An argument cannot be passed to Windows (for example: embedded NUL).
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// The operation did not finish in time.
    #[error("timed out: {0}")]
    Timeout(String),
}

/// Result alias of the platform layer.
pub type Result<T> = std::result::Result<T, PlatformError>;

impl PlatformError {
    /// Wraps a Win32 error with a description of the failed step.
    pub(crate) fn win32(context: &'static str) -> impl FnOnce(windows::core::Error) -> Self {
        move |source| PlatformError::Win32 { context, source }
    }

    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Self {
        let context = context.into();
        move |source| PlatformError::Io { context, source }
    }

    /// Whether the failure was caused by missing privileges.
    pub fn is_access_denied(&self) -> bool {
        match self {
            PlatformError::AccessDenied(_) => true,
            PlatformError::Win32 { source, .. } => {
                let code = source.code().0 as u32;
                // HRESULT_FROM_WIN32(code) = 0x8007xxxx
                code == 0x8007_0000 | ERROR_ACCESS_DENIED as u32
                    || code == 0x8007_0000 | ERROR_PRIVILEGE_NOT_HELD as u32
            }
            PlatformError::Io { source, .. } => matches!(
                source.raw_os_error(),
                Some(ERROR_ACCESS_DENIED) | Some(ERROR_PRIVILEGE_NOT_HELD)
            ),
            _ => false,
        }
    }
}
