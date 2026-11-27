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

/// File names of the executables that make up the product.
pub mod exe {
    pub const SERVICE: &str = "tsremote-service.exe";
    pub const AGENT: &str = "tsremote-agent.exe";
    pub const GUI: &str = "tsremote-gui.exe";
    pub const CLI: &str = "tsremote.exe";
}

/// `"TS Remote 0.1.0"`.
pub fn banner() -> String {
    format!("{APP_NAME} {VERSION}")
}
