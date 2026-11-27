//! Errors of the Tailscale integration.

use std::path::PathBuf;
use std::time::Duration;

/// Why Tailscale information could not be obtained.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TailscaleError {
    /// `tailscale.exe` was not found.
    #[error("Tailscale is not installed (looked for tailscale.exe in: {})", display_paths(.searched))]
    NotInstalled { searched: Vec<PathBuf> },

    /// The CLI could not reach the local Tailscale service.
    #[error("the Tailscale service is not running: {0}")]
    ServiceNotRunning(String),

    /// The CLI did not finish in time.
    #[error("`tailscale {command}` did not finish within {} ms", .after.as_millis())]
    Timeout { command: String, after: Duration },

    /// The CLI exited with an error.
    #[error("`tailscale {command}` failed (exit code {code:?}): {stderr}")]
    CommandFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },

    /// The CLI produced output this build cannot interpret.
    #[error("unexpected Tailscale output: {0}")]
    Parse(String),

    /// The CLI could not be started.
    #[error("could not run tailscale.exe: {0}")]
    Io(String),
}

fn display_paths(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "no candidate locations".to_owned();
    }
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

impl TailscaleError {
    /// Short machine readable category, used in diagnostics output.
    pub fn kind(&self) -> &'static str {
        match self {
            TailscaleError::NotInstalled { .. } => "not_installed",
            TailscaleError::ServiceNotRunning(_) => "service_not_running",
            TailscaleError::Timeout { .. } => "timeout",
            TailscaleError::CommandFailed { .. } => "command_failed",
            TailscaleError::Parse(_) => "parse_error",
            TailscaleError::Io(_) => "io_error",
        }
    }
}
