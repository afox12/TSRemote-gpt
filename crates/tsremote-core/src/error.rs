//! Error type for the foundation crate.

use std::path::PathBuf;

/// Errors raised by configuration, path and logging handling.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The configuration file could not be parsed or failed validation.
    #[error("configuration error: {0}")]
    Config(String),

    /// A file system operation failed.
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A value (identifier, instance name, ...) is malformed.
    #[error("invalid value: {0}")]
    InvalidValue(String),

    /// A required environment variable is missing.
    #[error("environment variable {0} is not set")]
    MissingEnv(&'static str),

    /// The logging backend could not be initialised.
    #[error("logging initialisation failed: {0}")]
    Logging(String),
}

impl Error {
    /// Convenience constructor attaching the path to an I/O error.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// Result alias for the foundation crate.
pub type Result<T> = std::result::Result<T, Error>;
