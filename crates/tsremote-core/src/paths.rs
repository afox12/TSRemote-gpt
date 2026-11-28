//! Locations of data, configuration and log files, and names of local pipes.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::version::APP_DIR_NAME;

/// Environment variable overriding the data directory.
pub const ENV_DATA_DIR: &str = "TSREMOTE_DATA_DIR";

/// Environment variable selecting a named instance.
///
/// Instances allow several independent copies of the service to run on one
/// machine (each with its own data directory and pipe names). They exist for
/// development and automated tests.
pub const ENV_INSTANCE: &str = "TSREMOTE_INSTANCE";

/// Where the data of a process lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataScope {
    /// `%ProgramData%\TSRemote` - used by the Windows service.
    Machine,
    /// `%LOCALAPPDATA%\TSRemote` - used by per-user processes and by the
    /// service when it runs in console mode.
    User,
}

/// Resolved file system layout of one TS Remote instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub scope: DataScope,
    pub instance: Option<String>,
    pub data_dir: PathBuf,
}

fn env_dir(name: &'static str) -> Result<PathBuf> {
    match std::env::var_os(name) {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Err(Error::MissingEnv(name)),
    }
}

fn absolute_data_dir(dir: PathBuf) -> Result<PathBuf> {
    if !dir.is_absolute() {
        return Err(Error::InvalidValue(format!(
            "data directory {} must be an absolute path; relative data paths change when a new package is opened",
            dir.display()
        )));
    }
    Ok(dir)
}

/// Checks an instance name: 1..=32 characters of `[A-Za-z0-9_-]`.
pub fn validate_instance_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidValue(format!(
            "instance name {name:?} must be 1-32 characters of [A-Za-z0-9_-]"
        )))
    }
}

/// Instance selected through the environment, if any.
pub fn instance_from_env() -> Result<Option<String>> {
    match std::env::var(ENV_INSTANCE) {
        Ok(name) if !name.trim().is_empty() => {
            let name = name.trim().to_owned();
            validate_instance_name(&name)?;
            Ok(Some(name))
        }
        _ => Ok(None),
    }
}

fn pipe_name(kind: &str, instance: Option<&str>) -> String {
    match instance {
        Some(i) => format!(r"\\.\pipe\tsremote-{kind}-{i}"),
        None => format!(r"\\.\pipe\tsremote-{kind}"),
    }
}

/// Name of the pipe on which the service accepts GUI and CLI clients.
pub fn control_pipe_name(instance: Option<&str>) -> String {
    pipe_name("control", instance)
}

/// Name of the pipe on which the service accepts the desktop agent.
pub fn agent_pipe_name(instance: Option<&str>) -> String {
    pipe_name("agent", instance)
}

impl AppPaths {
    /// Resolves the layout for `scope` and an optional instance.
    ///
    /// `TSREMOTE_DATA_DIR`, when set, replaces the scope's base directory.
    pub fn resolve(scope: DataScope, instance: Option<&str>) -> Result<Self> {
        if let Some(name) = instance {
            validate_instance_name(name)?;
        }
        let base = match std::env::var_os(ENV_DATA_DIR) {
            Some(dir) if !dir.is_empty() => absolute_data_dir(PathBuf::from(dir))?,
            _ => return Self::resolve_default(scope, instance),
        };
        Ok(Self::from_base(scope, base, instance))
    }

    /// Stable installation-independent location, ignoring development overrides.
    pub fn resolve_default(scope: DataScope, instance: Option<&str>) -> Result<Self> {
        if let Some(name) = instance {
            validate_instance_name(name)?;
        }
        let base = match scope {
            DataScope::Machine => env_dir("ProgramData")?.join(APP_DIR_NAME),
            DataScope::User => env_dir("LOCALAPPDATA")?.join(APP_DIR_NAME),
        };
        Ok(Self::from_base(scope, absolute_data_dir(base)?, instance))
    }

    /// Uses an explicit data directory (tests, `--data-dir`).
    pub fn with_data_dir(
        scope: DataScope,
        data_dir: impl Into<PathBuf>,
        instance: Option<&str>,
    ) -> Result<Self> {
        if let Some(name) = instance {
            validate_instance_name(name)?;
        }
        Ok(Self {
            scope,
            instance: instance.map(str::to_owned),
            data_dir: absolute_data_dir(data_dir.into())?,
        })
    }

    fn from_base(scope: DataScope, base: PathBuf, instance: Option<&str>) -> Self {
        let data_dir = match instance {
            Some(name) => base.join("instances").join(name),
            None => base,
        };
        Self {
            scope,
            instance: instance.map(str::to_owned),
            data_dir,
        }
    }

    /// `config.toml` inside the data directory.
    pub fn config_file(&self) -> PathBuf {
        self.data_dir.join("config.toml")
    }

    /// Directory of the rolling log files.
    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// Directory of DPAPI-protected secrets.
    pub fn secure_dir(&self) -> PathBuf {
        self.data_dir.join("secure")
    }

    /// DPAPI-protected device identity (private key).
    pub fn identity_file(&self) -> PathBuf {
        self.secure_dir().join("identity.dpapi")
    }

    /// DPAPI-protected list of trusted (paired) devices.
    pub fn trust_store_file(&self) -> PathBuf {
        self.secure_dir().join("trusted_devices.dpapi")
    }

    /// Creates the data, log and secure directories.
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [self.data_dir.clone(), self.log_dir(), self.secure_dir()] {
            std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        }
        Ok(())
    }

    /// Name of this instance's control pipe.
    pub fn control_pipe_name(&self) -> String {
        control_pipe_name(self.instance.as_deref())
    }

    /// Name of this instance's agent pipe.
    pub fn agent_pipe_name(&self) -> String {
        agent_pipe_name(self.instance.as_deref())
    }
}

/// Writes `data` to `path` atomically (temporary file + rename) so that a
/// crash never leaves a half-written file behind.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        Error::InvalidValue(format!("{} has no parent directory", path.display()))
    })?;
    std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
        file.write_all(data).map_err(|e| Error::io(&tmp, e))?;
        file.sync_all().map_err(|e| Error::io(&tmp, e))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::io(path, e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_are_validated() {
        assert!(validate_instance_name("dev-1_a").is_ok());
        assert!(validate_instance_name("").is_err());
        assert!(validate_instance_name("a b").is_err());
        assert!(validate_instance_name(r"..\evil").is_err());
        assert!(validate_instance_name(&"x".repeat(33)).is_err());
    }

    #[test]
    fn pipe_names_include_instance() {
        assert_eq!(control_pipe_name(None), r"\\.\pipe\tsremote-control");
        assert_eq!(agent_pipe_name(Some("t1")), r"\\.\pipe\tsremote-agent-t1");
    }

    #[test]
    fn layout_is_derived_from_data_dir() {
        let paths = AppPaths::with_data_dir(DataScope::User, r"C:\x\data", Some("a")).unwrap();
        assert_eq!(paths.config_file(), PathBuf::from(r"C:\x\data\config.toml"));
        assert_eq!(
            paths.identity_file(),
            PathBuf::from(r"C:\x\data\secure\identity.dpapi")
        );
        assert_eq!(paths.control_pipe_name(), r"\\.\pipe\tsremote-control-a");
        assert!(AppPaths::with_data_dir(DataScope::User, r"C:\x", Some("bad name")).is_err());
        assert!(AppPaths::with_data_dir(DataScope::User, "relative-data", None).is_err());
        assert!(AppPaths::with_data_dir(DataScope::User, r"C:relative-data", None).is_err());
    }

    #[test]
    fn instance_gets_its_own_sub_directory() {
        let paths = AppPaths::from_base(DataScope::User, PathBuf::from(r"C:\base"), Some("i1"));
        assert_eq!(paths.data_dir, PathBuf::from(r"C:\base\instances\i1"));
        let default = AppPaths::from_base(DataScope::User, PathBuf::from(r"C:\base"), None);
        assert_eq!(default.data_dir, PathBuf::from(r"C:\base"));
    }

    #[test]
    fn atomic_write_replaces_content() {
        let dir = std::env::temp_dir().join(format!("tsremote-core-test-{}", std::process::id()));
        let file = dir.join("nested").join("value.bin");
        write_atomic(&file, b"one").unwrap();
        write_atomic(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        assert!(!file.with_extension("bin.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
