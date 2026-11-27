//! Logging setup shared by all executables.
//!
//! Log lines go to a daily rolling file and, optionally, to stderr. Secrets
//! (private keys, pairing codes) must never be passed to the logging macros.

use std::io::IsTerminal;
use std::path::Path;

use time::format_description::BorrowedFormatItem;
use time::macros::format_description;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::time::OffsetTime;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::error::{Error, Result};
use crate::timeutil::local_offset;

/// Environment variable overriding the log filter (tracing `EnvFilter` syntax).
pub const ENV_LOG: &str = "TSREMOTE_LOG";

const TIME_FORMAT: &[BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day] [hour]:[minute]:[second].[subsecond digits:3]");

/// Parameters of [`init`].
#[derive(Debug, Clone)]
pub struct LogOptions<'a> {
    /// Default level (`info`, `debug`, ...), overridden by `TSREMOTE_LOG`.
    pub level: &'a str,
    /// Directory of the rolling log file; `None` disables file logging.
    pub directory: Option<&'a Path>,
    /// File name prefix, e.g. `service` gives `service.2026-11-27.log`.
    pub file_prefix: &'a str,
    /// Number of daily files to keep.
    pub max_files: usize,
    /// Also write to stderr.
    pub console: bool,
}

/// Keeps the background log writer alive. Dropping it flushes pending lines.
#[must_use = "dropping the guard stops file logging"]
pub struct LogGuard {
    _worker: Option<WorkerGuard>,
}

fn build_filter(level: &str) -> Result<EnvFilter> {
    let directives = match std::env::var(ENV_LOG) {
        Ok(v) if !v.trim().is_empty() => v,
        _ => format!("{level},quinn=warn,quinn_proto=warn,quinn_udp=warn,rustls=warn"),
    };
    EnvFilter::try_new(&directives)
        .map_err(|e| Error::Logging(format!("invalid log filter {directives:?}: {e}")))
}

/// Installs the global tracing subscriber. Call once per process.
pub fn init(options: &LogOptions<'_>) -> Result<LogGuard> {
    let filter = build_filter(options.level)?;
    let timer = OffsetTime::new(local_offset(), TIME_FORMAT);

    let (file_layer, worker) = match options.directory {
        Some(dir) => {
            std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
            let appender = RollingFileAppender::builder()
                .rotation(Rotation::DAILY)
                .filename_prefix(options.file_prefix)
                .filename_suffix("log")
                .max_log_files(options.max_files.max(1))
                .build(dir)
                .map_err(|e| Error::Logging(format!("{}: {e}", dir.display())))?;
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let layer = tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_ansi(false)
                .with_timer(timer.clone());
            (Some(layer), Some(guard))
        }
        None => (None, None),
    };

    let console_layer = options.console.then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_ansi(std::io::stderr().is_terminal())
            .with_timer(timer)
    });

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(console_layer)
        .try_init()
        .map_err(|e| Error::Logging(e.to_string()))?;

    Ok(LogGuard { _worker: worker })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_filter_is_valid() {
        for level in ["trace", "debug", "info", "warn", "error"] {
            build_filter(level).unwrap();
        }
    }
}
