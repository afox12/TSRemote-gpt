//! Application configuration (TOML).
//!
//! Every field has a default, so an empty or missing file yields a fully
//! usable configuration. Unknown keys are rejected to catch typos early.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Default QUIC UDP port of TS Remote.
pub const DEFAULT_PORT: u16 = 49321;

/// Root of the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: GeneralConfig,
    pub network: NetworkConfig,
    pub session: SessionConfig,
    pub security: SecurityConfig,
    pub tailscale: TailscaleConfig,
    pub logging: LoggingConfig,
    pub agent: AgentConfig,
}

/// `[general]`
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    /// Name announced to peers. Empty means "use the computer name".
    pub device_name: String,
}

/// Which local address the QUIC listener binds to.
///
/// There is intentionally no wildcard option: TS Remote never listens on
/// every interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BindMode {
    /// Bind to this machine's Tailscale address only (production default).
    #[default]
    Tailscale,
    /// Bind to `127.0.0.1` only. For development and automated tests.
    Loopback,
}

/// `[network]`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// UDP port of the QUIC listener.
    pub port: u16,
    /// Listener bind policy.
    pub bind: BindMode,
    /// Maximum time to establish an outgoing QUIC connection.
    pub connect_timeout_ms: u64,
    /// QUIC idle timeout; the connection is dropped after this much silence.
    pub idle_timeout_ms: u64,
    /// Interval of QUIC keep-alive packets.
    pub keep_alive_interval_ms: u64,
    /// Maximum number of simultaneously accepted connections.
    pub max_connections: u32,
    /// Maximum number of connections that have not authenticated yet.
    pub max_unauthenticated: u32,
    /// Time an incoming connection may stay unauthenticated before it is closed.
    pub auth_timeout_ms: u64,
    /// How often the listener re-checks the Tailscale address while it cannot
    /// bind (Tailscale stopped, address changed, ...).
    pub bind_retry_interval_ms: u64,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            bind: BindMode::Tailscale,
            connect_timeout_ms: 10_000,
            idle_timeout_ms: 20_000,
            keep_alive_interval_ms: 5_000,
            max_connections: 16,
            max_unauthenticated: 8,
            auth_timeout_ms: 30_000,
            bind_retry_interval_ms: 5_000,
        }
    }
}

impl NetworkConfig {
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_millis(self.connect_timeout_ms)
    }
    pub fn idle_timeout(&self) -> Duration {
        Duration::from_millis(self.idle_timeout_ms)
    }
    pub fn keep_alive_interval(&self) -> Duration {
        Duration::from_millis(self.keep_alive_interval_ms)
    }
    pub fn auth_timeout(&self) -> Duration {
        Duration::from_millis(self.auth_timeout_ms)
    }
    pub fn bind_retry_interval(&self) -> Duration {
        Duration::from_millis(self.bind_retry_interval_ms)
    }
}

/// `[session]`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionConfig {
    /// Interval between application-level heartbeats.
    pub heartbeat_interval_ms: u64,
    /// A session is considered lost when no heartbeat answer arrives for this long.
    pub heartbeat_timeout_ms: u64,
    /// How long the accepting side keeps a disconnected session resumable.
    pub resume_ttl_ms: u64,
    /// First delay of the reconnect back-off.
    pub reconnect_initial_delay_ms: u64,
    /// Upper bound of the reconnect back-off.
    pub reconnect_max_delay_ms: u64,
    /// Maximum number of consecutive reconnect attempts; `0` means unlimited.
    pub reconnect_max_attempts: u32,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval_ms: 2_000,
            heartbeat_timeout_ms: 10_000,
            resume_ttl_ms: 60_000,
            reconnect_initial_delay_ms: 500,
            reconnect_max_delay_ms: 30_000,
            reconnect_max_attempts: 0,
        }
    }
}

impl SessionConfig {
    pub fn heartbeat_interval(&self) -> Duration {
        Duration::from_millis(self.heartbeat_interval_ms)
    }
    pub fn heartbeat_timeout(&self) -> Duration {
        Duration::from_millis(self.heartbeat_timeout_ms)
    }
    pub fn resume_ttl(&self) -> Duration {
        Duration::from_millis(self.resume_ttl_ms)
    }
    pub fn reconnect_initial_delay(&self) -> Duration {
        Duration::from_millis(self.reconnect_initial_delay_ms)
    }
    pub fn reconnect_max_delay(&self) -> Duration {
        Duration::from_millis(self.reconnect_max_delay_ms)
    }
}

/// `[security]`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityConfig {
    /// Validity of a pairing code.
    pub pairing_code_ttl_secs: u64,
    /// Failed attempts after which a pairing code is invalidated.
    pub pairing_max_attempts: u32,
    /// Number of decimal digits in a pairing code.
    pub pairing_code_digits: u8,
    /// Require that every peer is a known node of the local tailnet and that
    /// a paired device keeps connecting from the Tailscale node it was paired
    /// with.
    pub require_tailscale_identity: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            pairing_code_ttl_secs: 300,
            pairing_max_attempts: 5,
            pairing_code_digits: 8,
            require_tailscale_identity: true,
        }
    }
}

impl SecurityConfig {
    pub fn pairing_code_ttl(&self) -> Duration {
        Duration::from_secs(self.pairing_code_ttl_secs)
    }
}

/// `[tailscale]`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TailscaleConfig {
    /// Path of `tailscale.exe`. Empty means auto-detect.
    pub cli_path: String,
    /// Maximum run time of one Tailscale CLI invocation.
    pub command_timeout_ms: u64,
    /// How long a status snapshot may be reused.
    pub status_cache_ms: u64,
}

impl Default for TailscaleConfig {
    fn default() -> Self {
        Self {
            cli_path: String::new(),
            command_timeout_ms: 8_000,
            status_cache_ms: 2_000,
        }
    }
}

impl TailscaleConfig {
    pub fn command_timeout(&self) -> Duration {
        Duration::from_millis(self.command_timeout_ms)
    }
    pub fn status_cache(&self) -> Duration {
        Duration::from_millis(self.status_cache_ms)
    }
}

/// `[logging]`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    /// `trace`, `debug`, `info`, `warn` or `error`.
    pub level: String,
    /// Number of daily log files kept per component.
    pub max_files: u32,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_owned(),
            max_files: 14,
        }
    }
}

/// `[agent]`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    /// Let the service start the desktop agent in the interactive session.
    pub auto_start: bool,
    /// Delay before a crashed agent is started again.
    pub restart_delay_ms: u64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            auto_start: true,
            restart_delay_ms: 3_000,
        }
    }
}

impl AgentConfig {
    pub fn restart_delay(&self) -> Duration {
        Duration::from_millis(self.restart_delay_ms)
    }
}

const LOG_LEVELS: [&str; 5] = ["trace", "debug", "info", "warn", "error"];

fn check_range(name: &str, value: u64, min: u64, max: u64) -> Result<()> {
    if value < min || value > max {
        return Err(Error::Config(format!(
            "{name} = {value} is outside {min}..={max}"
        )));
    }
    Ok(())
}

impl Config {
    /// Parses a configuration from TOML text and validates it.
    pub fn from_toml_str(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text).map_err(|e| Error::Config(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    /// Loads the configuration from `path`. A missing file yields the defaults.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_toml_str(&text)
                .map_err(|e| Error::Config(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    /// Serialises the configuration as TOML.
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| Error::Config(e.to_string()))
    }

    /// Checks that all values are inside their supported ranges.
    pub fn validate(&self) -> Result<()> {
        if self.general.device_name.chars().count() > 64 {
            return Err(Error::Config(
                "general.device_name is longer than 64 characters".into(),
            ));
        }
        if self.network.port == 0 {
            return Err(Error::Config("network.port must not be 0".into()));
        }
        let n = &self.network;
        check_range(
            "network.connect_timeout_ms",
            n.connect_timeout_ms,
            500,
            120_000,
        )?;
        check_range("network.idle_timeout_ms", n.idle_timeout_ms, 2_000, 600_000)?;
        check_range(
            "network.keep_alive_interval_ms",
            n.keep_alive_interval_ms,
            250,
            120_000,
        )?;
        check_range("network.max_connections", n.max_connections.into(), 1, 1024)?;
        check_range(
            "network.max_unauthenticated",
            n.max_unauthenticated.into(),
            1,
            1024,
        )?;
        check_range("network.auth_timeout_ms", n.auth_timeout_ms, 1_000, 600_000)?;
        check_range(
            "network.bind_retry_interval_ms",
            n.bind_retry_interval_ms,
            500,
            600_000,
        )?;
        if n.keep_alive_interval_ms >= n.idle_timeout_ms {
            return Err(Error::Config(
                "network.keep_alive_interval_ms must be smaller than network.idle_timeout_ms"
                    .into(),
            ));
        }

        let s = &self.session;
        check_range(
            "session.heartbeat_interval_ms",
            s.heartbeat_interval_ms,
            100,
            60_000,
        )?;
        check_range(
            "session.heartbeat_timeout_ms",
            s.heartbeat_timeout_ms,
            500,
            600_000,
        )?;
        check_range("session.resume_ttl_ms", s.resume_ttl_ms, 0, 3_600_000)?;
        check_range(
            "session.reconnect_initial_delay_ms",
            s.reconnect_initial_delay_ms,
            50,
            60_000,
        )?;
        check_range(
            "session.reconnect_max_delay_ms",
            s.reconnect_max_delay_ms,
            100,
            600_000,
        )?;
        if s.heartbeat_timeout_ms <= s.heartbeat_interval_ms {
            return Err(Error::Config(
                "session.heartbeat_timeout_ms must be larger than session.heartbeat_interval_ms"
                    .into(),
            ));
        }
        if s.reconnect_max_delay_ms < s.reconnect_initial_delay_ms {
            return Err(Error::Config(
                "session.reconnect_max_delay_ms must not be smaller than \
                 session.reconnect_initial_delay_ms"
                    .into(),
            ));
        }

        let sec = &self.security;
        check_range(
            "security.pairing_code_ttl_secs",
            sec.pairing_code_ttl_secs,
            30,
            3_600,
        )?;
        check_range(
            "security.pairing_max_attempts",
            sec.pairing_max_attempts.into(),
            1,
            20,
        )?;
        check_range(
            "security.pairing_code_digits",
            sec.pairing_code_digits.into(),
            6,
            12,
        )?;

        let t = &self.tailscale;
        check_range(
            "tailscale.command_timeout_ms",
            t.command_timeout_ms,
            500,
            120_000,
        )?;
        check_range("tailscale.status_cache_ms", t.status_cache_ms, 0, 60_000)?;

        if !LOG_LEVELS.contains(&self.logging.level.to_ascii_lowercase().as_str()) {
            return Err(Error::Config(format!(
                "logging.level = {:?} is not one of {LOG_LEVELS:?}",
                self.logging.level
            )));
        }
        check_range("logging.max_files", self.logging.max_files.into(), 1, 365)?;
        check_range(
            "agent.restart_delay_ms",
            self.agent.restart_delay_ms,
            500,
            600_000,
        )?;
        Ok(())
    }

    /// Device name announced to peers: the configured name or the computer name.
    pub fn effective_device_name(&self) -> String {
        let configured = self.general.device_name.trim();
        if !configured.is_empty() {
            return configured.to_owned();
        }
        std::env::var("COMPUTERNAME")
            .ok()
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "unknown-device".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped default file must stay in sync with the built-in defaults.
    const SHIPPED_DEFAULT: &str = include_str!("../../../configs/default.toml");

    #[test]
    fn empty_text_gives_defaults() {
        let config = Config::from_toml_str("").unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.network.port, 49321);
        assert_eq!(config.network.bind, BindMode::Tailscale);
    }

    #[test]
    fn shipped_default_file_matches_builtin_defaults() {
        let config = Config::from_toml_str(SHIPPED_DEFAULT).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn serialisation_round_trips() {
        let mut config = Config::default();
        config.general.device_name = "desk".into();
        config.network.bind = BindMode::Loopback;
        config.network.port = 50000;
        let text = config.to_toml_string().unwrap();
        assert_eq!(Config::from_toml_str(&text).unwrap(), config);
    }

    #[test]
    fn partial_file_overrides_only_given_keys() {
        let config = Config::from_toml_str("[network]\nport = 50001\n").unwrap();
        assert_eq!(config.network.port, 50001);
        assert_eq!(
            config.network.idle_timeout_ms,
            NetworkConfig::default().idle_timeout_ms
        );
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Config::from_toml_str("[network]\nprot = 1\n").is_err());
        assert!(Config::from_toml_str("[nonsense]\n").is_err());
    }

    #[test]
    fn wildcard_bind_is_not_available() {
        assert!(Config::from_toml_str("[network]\nbind = \"any\"\n").is_err());
        assert!(Config::from_toml_str("[network]\nbind = \"0.0.0.0\"\n").is_err());
    }

    #[test]
    fn validation_catches_bad_ranges() {
        assert!(Config::from_toml_str("[network]\nport = 0\n").is_err());
        assert!(Config::from_toml_str("[logging]\nlevel = \"loud\"\n").is_err());
        assert!(Config::from_toml_str("[security]\npairing_code_digits = 2\n").is_err());
        assert!(
            Config::from_toml_str(
                "[session]\nheartbeat_interval_ms = 5000\nheartbeat_timeout_ms = 1000\n"
            )
            .is_err()
        );
        assert!(
            Config::from_toml_str(
                "[network]\nkeep_alive_interval_ms = 30000\nidle_timeout_ms = 20000\n"
            )
            .is_err()
        );
    }

    #[test]
    fn missing_file_gives_defaults() {
        let path = std::env::temp_dir().join("tsremote-core-test-does-not-exist.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }

    #[test]
    fn configured_device_name_wins() {
        let mut config = Config::default();
        config.general.device_name = "  my-pc ".into();
        assert_eq!(config.effective_device_name(), "my-pc");
    }
}
