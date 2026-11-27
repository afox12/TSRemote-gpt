//! Console mode: the daemon as an ordinary process of the current user.

use std::path::PathBuf;

use anyhow::Context;
use tsremote_core::config::BindMode;
use tsremote_core::logging::{self, LogOptions};
use tsremote_core::{AppPaths, Config, DataScope};

use crate::daemon::{Daemon, DaemonOptions, RunMode};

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
}

/// Runs the daemon until Ctrl+C or until a client asks it to stop.
///
/// Needs no installation and no administrator rights; data lives in the
/// per-user directory. `instance` selects a separate data directory and
/// separate pipe names.
pub fn run(args: ConsoleArgs, instance: Option<String>) -> anyhow::Result<()> {
    let paths = match args.data_dir {
        Some(dir) => AppPaths::with_data_dir(DataScope::User, dir, instance.as_deref())?,
        None => AppPaths::resolve(DataScope::User, instance.as_deref())?,
    };
    let mut config = Config::load(&paths.config_file())?;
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

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("tsremote-service")
        .build()
        .context("cannot start the async runtime")?;
    runtime.block_on(async {
        let daemon = Daemon::start(DaemonOptions::new(RunMode::Console, paths, config)).await?;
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
