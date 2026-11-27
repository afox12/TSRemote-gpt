//! Provider backed by the official Tailscale command line client.
//!
//! Only read-only sub-commands are used: `status --json`, `whois --json` and
//! `ping`. Nothing here changes Tailscale's configuration.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::process::Command;
use tsremote_core::config::TailscaleConfig;
use tsremote_core::timeutil::unix_now_millis;

use crate::error::TailscaleError;
use crate::model::{PingOptions, PingReport, TailnetSnapshot, WhoisInfo};
use crate::parse;
use crate::provider::TailscaleProvider;

/// File name of the Tailscale CLI.
pub const CLI_FILE_NAME: &str = "tailscale.exe";

/// Upper bound of captured output; protects against a misbehaving binary.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// `CREATE_NO_WINDOW`: do not flash a console window when a GUI process
/// starts the CLI.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct CommandOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Locations checked for `tailscale.exe`, in order of preference.
///
/// The official install directory is checked before `PATH` so that the
/// service, which runs with high privileges, prefers the real installation
/// over whatever happens to be on the search path.
pub fn candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            out.push(PathBuf::from(dir).join("Tailscale").join(CLI_FILE_NAME));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        out.extend(
            std::env::split_paths(&path)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(CLI_FILE_NAME)),
        );
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for path in out {
        if !unique
            .iter()
            .any(|p| p.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
        {
            unique.push(path);
        }
    }
    unique
}

/// Finds `tailscale.exe`.
///
/// A non-empty `configured` path is used exclusively: when the user points
/// TS Remote at a specific binary, a silent fallback would be surprising.
pub fn locate_cli(configured: &str) -> Result<PathBuf, TailscaleError> {
    let configured = configured.trim();
    if !configured.is_empty() {
        let path = PathBuf::from(configured);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(TailscaleError::NotInstalled {
                searched: vec![path],
            })
        };
    }
    let candidates = candidate_paths();
    match candidates.iter().find(|p| p.is_file()) {
        Some(found) => Ok(found.clone()),
        None => Err(TailscaleError::NotInstalled {
            searched: candidates,
        }),
    }
}

/// Tailscale provider using `tailscale.exe`.
#[derive(Debug, Clone)]
pub struct CliProvider {
    configured_path: String,
    command_timeout: Duration,
}

impl CliProvider {
    pub fn new(config: &TailscaleConfig) -> Self {
        Self {
            configured_path: config.cli_path.clone(),
            command_timeout: config.command_timeout(),
        }
    }

    /// Uses an explicit executable and timeout.
    pub fn with_path(path: impl AsRef<Path>, command_timeout: Duration) -> Self {
        Self {
            configured_path: path.as_ref().display().to_string(),
            command_timeout,
        }
    }

    /// Location of the CLI. Resolved on every call so that installing or
    /// removing Tailscale while TS Remote runs is noticed.
    pub fn cli_path(&self) -> Result<PathBuf, TailscaleError> {
        locate_cli(&self.configured_path)
    }

    async fn run(
        &self,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, TailscaleError> {
        let exe = self.cli_path()?;
        let label = args.first().cloned().unwrap_or_default();

        let mut command = Command::new(&exe);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);

        let child = command
            .spawn()
            .map_err(|e| TailscaleError::Io(format!("{}: {e}", exe.display())))?;

        // Dropping the future on timeout kills the process (`kill_on_drop`).
        let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(TailscaleError::Io(format!("{}: {e}", exe.display()))),
            Err(_) => {
                return Err(TailscaleError::Timeout {
                    command: label,
                    after: timeout,
                });
            }
        };
        if output.stdout.len() > MAX_OUTPUT_BYTES {
            return Err(TailscaleError::Parse(format!(
                "`tailscale {label}` produced {} bytes of output",
                output.stdout.len()
            )));
        }
        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn failure(command: &str, output: &CommandOutput) -> TailscaleError {
        let text = if output.stderr.trim().is_empty() {
            &output.stdout
        } else {
            &output.stderr
        };
        let text: String = text
            .trim()
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(600)
            .collect();
        if parse::is_service_unreachable(&text) {
            TailscaleError::ServiceNotRunning(text)
        } else {
            TailscaleError::CommandFailed {
                command: command.to_owned(),
                code: output.code,
                stderr: text,
            }
        }
    }
}

#[async_trait]
impl TailscaleProvider for CliProvider {
    async fn status(&self) -> Result<TailnetSnapshot, TailscaleError> {
        let args = ["status".to_owned(), "--json".to_owned()];
        let output = self.run(&args, self.command_timeout).await?;
        // `status --json` prints the document even while Tailscale is stopped
        // or logged out, so the document is preferred over the exit code.
        match parse::parse_status(&output.stdout, unix_now_millis()) {
            Ok(snapshot) => Ok(snapshot),
            Err(_) if output.code != Some(0) => Err(Self::failure("status", &output)),
            Err(e) => Err(e),
        }
    }

    async fn whois(&self, addr: IpAddr) -> Result<Option<WhoisInfo>, TailscaleError> {
        let args = ["whois".to_owned(), "--json".to_owned(), addr.to_string()];
        let output = self.run(&args, self.command_timeout).await?;
        if output.code == Some(0) {
            return parse::parse_whois(&output.stdout).map(Some);
        }
        let failure = Self::failure("whois", &output);
        match &failure {
            // The CLI answers "peer not found" for an address outside the tailnet.
            TailscaleError::CommandFailed { stderr, .. }
                if stderr.to_ascii_lowercase().contains("peer not found") =>
            {
                Ok(None)
            }
            _ => Err(failure),
        }
    }

    async fn ping(&self, addr: IpAddr, options: PingOptions) -> Result<PingReport, TailscaleError> {
        let count = options.count.clamp(1, 20);
        let per_ping = options
            .timeout
            .clamp(Duration::from_millis(500), Duration::from_secs(30));
        let args = [
            "ping".to_owned(),
            format!("--c={count}"),
            format!("--timeout={}ms", per_ping.as_millis()),
            // Report every answer instead of stopping at the first direct one,
            // so that a DERP-to-direct upgrade is visible.
            "--until-direct=false".to_owned(),
            addr.to_string(),
        ];
        // The CLI waits one second between pings.
        let budget = (per_ping + Duration::from_secs(1)) * count + self.command_timeout;
        let output = self.run(&args, budget).await?;
        let report = parse::parse_ping(&output.stdout, &output.stderr);
        if report.replies.is_empty()
            && report.timeouts == 0
            && !report.is_local
            && parse::is_service_unreachable(&output.stderr)
        {
            return Err(Self::failure("ping", &output));
        }
        Ok(report)
    }

    fn describe(&self) -> String {
        match self.cli_path() {
            Ok(path) => format!("Tailscale CLI at {}", path.display()),
            Err(e) => format!("Tailscale CLI unavailable: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_path_is_exclusive() {
        let missing = std::env::temp_dir().join("tsremote-no-such-tailscale.exe");
        let err = locate_cli(&missing.display().to_string()).unwrap_err();
        assert_eq!(
            err,
            TailscaleError::NotInstalled {
                searched: vec![missing]
            }
        );
    }

    #[test]
    fn configured_path_is_used_when_it_exists() {
        // Any existing file will do for the lookup itself.
        let exe = std::env::current_exe().unwrap();
        assert_eq!(locate_cli(&exe.display().to_string()).unwrap(), exe);
    }

    #[test]
    fn candidates_are_absolute_and_unique() {
        let candidates = candidate_paths();
        for (i, path) in candidates.iter().enumerate() {
            assert!(path.is_absolute(), "{path:?}");
            assert!(path.ends_with(CLI_FILE_NAME));
            assert!(
                !candidates[..i]
                    .iter()
                    .any(|p| p.as_os_str().eq_ignore_ascii_case(path.as_os_str())),
                "duplicate {path:?}"
            );
        }
    }

    #[tokio::test]
    async fn missing_cli_is_reported_as_not_installed() {
        let provider = CliProvider::with_path(
            std::env::temp_dir().join("tsremote-no-such-tailscale.exe"),
            Duration::from_secs(1),
        );
        assert_eq!(provider.status().await.unwrap_err().kind(), "not_installed");
        assert_eq!(
            provider
                .whois("100.64.0.1".parse().unwrap())
                .await
                .unwrap_err()
                .kind(),
            "not_installed"
        );
        assert!(provider.describe().contains("unavailable"));
    }

    #[tokio::test]
    async fn output_that_is_not_a_status_is_an_error() {
        // `cmd.exe status --json` starts an interactive shell that immediately
        // sees end-of-input; it prints a banner instead of JSON and exits 0.
        let Some(system_root) = std::env::var_os("SystemRoot") else {
            return;
        };
        let cmd = PathBuf::from(system_root).join("System32").join("cmd.exe");
        if !cmd.is_file() {
            return;
        }
        let provider = CliProvider::with_path(cmd, Duration::from_secs(10));
        let err = provider.status().await.unwrap_err();
        assert!(
            matches!(err.kind(), "parse_error" | "command_failed"),
            "{err:?}"
        );
    }

    #[test]
    fn failure_classification() {
        let unreachable = CommandOutput {
            code: Some(1),
            stdout: String::new(),
            stderr:
                "failed to connect to local tailscaled process; is the Tailscale service running?\n"
                    .into(),
        };
        assert_eq!(
            CliProvider::failure("status", &unreachable).kind(),
            "service_not_running"
        );

        let other = CommandOutput {
            code: Some(1),
            stdout: "peer not found\n".into(),
            stderr: String::new(),
        };
        match CliProvider::failure("whois", &other) {
            TailscaleError::CommandFailed {
                command,
                code,
                stderr,
            } => {
                assert_eq!(command, "whois");
                assert_eq!(code, Some(1));
                assert_eq!(stderr, "peer not found");
            }
            e => panic!("unexpected {e:?}"),
        }
    }
}
