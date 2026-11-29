//! Console mode: the daemon as an ordinary process of the current user.

use std::path::PathBuf;

use anyhow::Context;
use anyhow::ensure;
use tsremote_core::config::BindMode;
use tsremote_core::logging::{self, LogOptions};
use tsremote_core::{AppPaths, Config, DataScope};

use crate::daemon::{Daemon, DaemonOptions, RunMode};

mod restart;

/// Options of `tsremote service console`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ConsoleArgs {
    /// Use this data directory instead of %LOCALAPPDATA%\TSRemote.
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Override the QUIC port of the configuration.
    #[arg(long)]
    pub port: Option<u16>,
    /// Development mode: listen on 127.0.0.1 only and connect to loopback
    /// addresses only. Tailscale is not used for connections in this mode.
    #[arg(long)]
    pub loopback: bool,
    /// Do not start the desktop agent.
    #[arg(long)]
    pub no_agent: bool,
    /// Internal handoff after the local user has approved a UAC prompt.
    #[arg(long, hide = true)]
    pub restart_elevated: bool,
    /// Binds an administrator handoff to the original account's DPAPI store.
    #[arg(long, hide = true)]
    pub expected_user: Option<String>,
}

fn validate_restart(args: &ConsoleArgs, elevated: bool) -> anyhow::Result<()> {
    if args.restart_elevated {
        ensure!(
            elevated,
            "administrator restart requires local UAC approval"
        );
        ensure!(
            args.data_dir.is_none() && args.port.is_none() && !args.loopback && !args.no_agent,
            "administrator restart preserves the running instance; overrides are not allowed"
        );
    }
    Ok(())
}

fn validate_account(args: &ConsoleArgs, actual_sid: &str) -> anyhow::Result<()> {
    if let Some(expected) = &args.expected_user {
        ensure!(
            args.restart_elevated,
            "expected user is only valid for an administrator handoff"
        );
        ensure!(
            expected == actual_sid,
            "administrator restart must use the same Windows account; selecting a different administrator would switch the DPAPI identity and pairing store, so no data was changed"
        );
    }
    Ok(())
}

/// Runs the daemon until Ctrl+C or until a client asks it to stop.
///
/// Needs no installation and no administrator rights; data lives in the
/// per-user directory. `instance` selects a separate data directory and
/// separate pipe names.
pub fn run(args: ConsoleArgs, instance: Option<String>) -> anyhow::Result<()> {
    // This check is before any pipe request, file write or shutdown.
    let token = tsremote_platform::security::current_token_info()?;
    validate_restart(&args, token.elevated)?;
    validate_account(&args, &token.user_sid)?;
    let restart_guard = if args.restart_elevated {
        let name = format!(
            r"Global\tsremote-restart-{}",
            instance.as_deref().unwrap_or("").to_ascii_lowercase()
        );
        let descriptor = format!("D:P(A;;GA;;;SY)(A;;0x00100001;;;{})", token.user_sid);
        Some(tsremote_platform::instance::OperationGuard::acquire(
            &name,
            &descriptor,
            std::time::Duration::from_secs(45),
        )?)
    } else {
        None
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("tsremote-service")
        .build()
        .context("cannot start the async runtime")?;
    let preserved = if args.restart_elevated {
        match runtime.block_on(restart::request(instance.as_deref()))? {
            restart::Prepared::Reuse => return Ok(()),
            restart::Prepared::Absent => None,
            restart::Prepared::Restart(preserved) => Some(*preserved),
        }
    } else {
        None
    };
    let (paths, mut config) = if let Some(preserved) = preserved {
        preserved
    } else {
        let paths = match args.data_dir {
            Some(dir) => AppPaths::with_data_dir(DataScope::User, dir, instance.as_deref())?,
            None => AppPaths::resolve(DataScope::User, instance.as_deref())?,
        };
        let config = Config::load(&paths.config_file())?;
        (paths, config)
    };
    if let Some(port) = args.port {
        config.network.port = port;
    }
    if args.loopback {
        config.network.bind = BindMode::Loopback;
    }
    if args.no_agent {
        config.agent.auto_start = false;
    }
    config.validate()?;

    let log_dir = paths.log_dir();
    let _log_guard = logging::init(&LogOptions {
        level: &config.logging.level,
        directory: Some(&log_dir),
        file_prefix: "service",
        max_files: config.logging.max_files as usize,
        console: true,
    })?;

    runtime.block_on(async {
        let daemon = Daemon::start(DaemonOptions::new(RunMode::Console, paths, config)).await?;
        // The handoff is complete. Later callers can now observe and reuse
        // this daemon while it continues serving its existing GUI windows.
        drop(restart_guard);
        eprintln!(
            "TS Remote service running in console mode (device {}). Press Ctrl+C to stop.",
            daemon.device_id().short()
        );
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.context("cannot wait for Ctrl+C")?,
            () = daemon.stop_requested() => {}
        }
        daemon.shutdown().await;
        anyhow::Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct CommandLine {
        #[command(flatten)]
        console: ConsoleArgs,
    }

    #[test]
    fn administrator_restart_is_an_explicit_hidden_option() {
        let args = CommandLine::try_parse_from(["test", "--restart-elevated"])
            .unwrap()
            .console;
        assert!(args.restart_elevated);
        assert!(!ConsoleArgs::default().restart_elevated);
        assert!(validate_restart(&args, false).is_err());
        assert!(validate_restart(&args, true).is_ok());
    }

    #[test]
    fn administrator_restart_cannot_change_the_instance_settings() {
        let args = ConsoleArgs {
            restart_elevated: true,
            port: Some(55000),
            ..Default::default()
        };
        assert!(validate_restart(&args, true).is_err());
        assert!(validate_restart(&ConsoleArgs::default(), false).is_ok());
    }

    #[test]
    fn administrator_restart_cannot_select_another_dpapi_account() {
        let mut args = ConsoleArgs {
            restart_elevated: true,
            expected_user: Some("S-1-5-21-1".to_owned()),
            ..Default::default()
        };
        assert!(validate_account(&args, "S-1-5-21-1").is_ok());
        assert!(validate_account(&args, "S-1-5-21-2").is_err());
        args.restart_elevated = false;
        assert!(validate_account(&args, "S-1-5-21-1").is_err());
    }
}
