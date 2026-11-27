//! `tsremote-service.exe` - the TS Remote background service.
//!
//! Without arguments the process expects to be started by the Windows
//! service control manager. `tsremote-service console` runs the same daemon
//! as an ordinary process of the current user.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use tsremote_core::config::BindMode;
use tsremote_core::logging::{self, LogOptions};
use tsremote_core::paths::instance_from_env;
use tsremote_core::{AppPaths, Config, DataScope};
use tsremote_service::winservice::{self, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT};
use tsremote_service::{Daemon, DaemonOptions, RunMode};

#[derive(Parser)]
#[command(
    name = "tsremote-service",
    version,
    about = "TS Remote background service"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run as an ordinary process of the current user (no installation and
    /// no administrator rights needed). Data lives under %LOCALAPPDATA%.
    Console(ConsoleArgs),
}

#[derive(clap::Args)]
struct ConsoleArgs {
    /// Run a separate instance with its own data directory and pipes.
    #[arg(long)]
    instance: Option<String>,
    /// Use this data directory instead of %LOCALAPPDATA%\TSRemote.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Override the QUIC port of the configuration.
    #[arg(long)]
    port: Option<u16>,
    /// Development mode: listen on 127.0.0.1 only and connect to loopback
    /// addresses only. Tailscale is not used for connections in this mode.
    #[arg(long)]
    loopback: bool,
    /// Do not start the desktop agent.
    #[arg(long)]
    no_agent: bool,
}

fn run_console(args: ConsoleArgs) -> anyhow::Result<()> {
    let instance = match args.instance {
        Some(instance) => Some(instance),
        None => instance_from_env()?,
    };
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

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Some(Command::Console(args)) => run_console(args),
        None => match winservice::run_dispatcher() {
            Ok(()) => Ok(()),
            Err(windows_service::Error::Winapi(e))
                if e.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) =>
            {
                Err(anyhow::anyhow!(
                    "this program is the TS Remote Windows service and is normally started by \
                     Windows.\n  - install and start it:   tsremote service install   \
                     (elevated prompt)\n  - run it without installing: tsremote-service console"
                ))
            }
            Err(e) => Err(anyhow::anyhow!("the service dispatcher failed: {e:?}")),
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
