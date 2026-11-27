//! Product name and version constants.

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
