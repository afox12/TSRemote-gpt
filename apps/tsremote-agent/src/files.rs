//! Saving files that another device sends to this desktop.
//!
//! Files go to `Downloads\TS Remote` of the logged-on user. A file is
//! written under a temporary name and renamed when it is complete, so a
//! transfer that is cut short never leaves something that looks finished.
//! Existing files are never overwritten.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use tsremote_platform::session::SessionUserToken;
use tsremote_protocol::message::is_safe_file_name;

/// Sub-directory of the user's download folder that receives files.
const FOLDER: &str = "TS Remote";
/// Suffix of a file that is still being received.
const PART_SUFFIX: &str = ".tsremote-part";
/// Environment variable that replaces the directory (development, tests).
pub(crate) const DIR_OVERRIDE: &str = "TSREMOTE_RECEIVE_DIR";

/// Where received files are saved.
pub(crate) fn receive_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os(DIR_OVERRIDE).filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    tsremote_platform::shell::downloads_dir()
        .map(|downloads| downloads.join(FOLDER))
        .ok_or_else(|| "the download folder of this user cannot be determined".to_owned())
}

/// `name`, or `name (2)`, `name (3)` ... - the first that exists neither as
/// a finished file nor as one that is being received.
fn free_name(dir: &Path, name: &str) -> Option<PathBuf> {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    (1..1000)
        .map(|n| match n {
            1 => dir.join(name),
            n => dir.join(format!("{stem} ({n}){extension}")),
        })
        .find(|path| !path.exists() && !part_of(path).exists())
}

fn part_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(PART_SUFFIX);
    PathBuf::from(name)
}

struct Receiving {
    file: File,
    part: PathBuf,
    target: PathBuf,
    size: u64,
    written: u64,
}

impl Receiving {
    fn discard(self) {
        drop(self.file);
        let _ = std::fs::remove_file(&self.part);
    }
}

/// The files being received at the moment.
#[derive(Default)]
struct RawReceiver {
    /// Replaces [`receive_dir`] (tests).
    dir: Option<PathBuf>,
    active: HashMap<u64, Receiving>,
}

impl RawReceiver {
    /// A receiver that saves into `dir`.
    /// Prepares to receive a file. An error is the answer for the sender.
    pub(crate) fn begin(&mut self, id: u64, name: &str, size: u64) -> Result<(), String> {
        // Checked by the sender and by the service already; this process is
        // the one that touches the disk, so it checks again.
        if !is_safe_file_name(name) {
            return Err("the file name cannot be used on this device".to_owned());
        }
        let dir = match &self.dir {
            Some(dir) => dir.clone(),
            None => receive_dir()?,
        };
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let target = free_name(&dir, name)
            .ok_or_else(|| format!("too many files named {name} in {}", dir.display()))?;
        let part = part_of(&target);
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&part)
            .map_err(|e| format!("cannot create the file in {}: {e}", dir.display()))?;
        if let Some(previous) = self.active.insert(
            id,
            Receiving {
                file,
                part,
                target,
                size,
                written: 0,
            },
        ) {
            previous.discard();
        }
        Ok(())
    }

    /// Appends the next bytes. An error ends the transfer.
    pub(crate) fn data(&mut self, id: u64, data: &[u8]) -> Result<(), String> {
        let Some(receiving) = self.active.get_mut(&id) else {
            // Already given up; the service was told.
            return Ok(());
        };
        let result = if receiving.written + data.len() as u64 > receiving.size {
            Err("more data than announced".to_owned())
        } else {
            receiving
                .file
                .write_all(data)
                .map_err(|e| format!("cannot write the file: {e}"))
        };
        match result {
            Ok(()) => {
                receiving.written += data.len() as u64;
                Ok(())
            }
            Err(reason) => {
                self.abort(id);
                Err(reason)
            }
        }
    }

    /// Completes the file and returns where it was saved.
    pub(crate) fn end(&mut self, id: u64) -> Result<String, String> {
        let Some(mut receiving) = self.active.remove(&id) else {
            return Err("the file was not being received".to_owned());
        };
        if receiving.written != receiving.size {
            receiving.discard();
            return Err("the file is incomplete".to_owned());
        }
        let finished = receiving
            .file
            .flush()
            .and_then(|()| receiving.file.sync_all())
            .map_err(|e| format!("cannot write the file: {e}"));
        if let Err(reason) = finished {
            receiving.discard();
            return Err(reason);
        }
        let Receiving {
            file, part, target, ..
        } = receiving;
        drop(file);
        // `free_name` chose a name that was free. Should a file of that name
        // have appeared since, `rename` replaces it; that needs someone to
        // create exactly that name in this folder during the transfer.
        match std::fs::rename(&part, &target) {
            Ok(()) => Ok(format!("saved as {}", target.display())),
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                Err(format!("cannot save the file: {e}"))
            }
        }
    }

    /// Gives a transfer up and removes what was written.
    pub(crate) fn abort(&mut self, id: u64) {
        if let Some(receiving) = self.active.remove(&id) {
            receiving.discard();
        }
    }
}

impl RawReceiver {
    fn discard_all(&mut self) {
        for (_, receiving) in self.active.drain() {
            receiving.discard();
        }
    }
}

/// Desktop capture may run as SYSTEM; file writes always use the signed-in
/// user's restricted token and Downloads folder, including cleanup.
pub(crate) struct FileReceiver {
    inner: RawReceiver,
    user: Result<Option<SessionUserToken>, String>,
}

impl Default for FileReceiver {
    fn default() -> Self {
        let mut inner = RawReceiver::default();
        let user = (|| {
            let info =
                tsremote_platform::security::current_token_info().map_err(|e| e.to_string())?;
            if !info.is_system() {
                return Ok(None);
            }
            let token = SessionUserToken::query(info.session_id).map_err(|e| e.to_string())?;
            inner.dir = Some(
                token
                    .downloads_dir()
                    .ok_or_else(|| {
                        "cannot resolve the signed-in user's Downloads folder".to_owned()
                    })?
                    .join(FOLDER),
            );
            Ok(Some(token))
        })();
        Self { inner, user }
    }
}

impl FileReceiver {
    #[cfg(test)]
    fn in_dir(dir: PathBuf) -> Self {
        Self {
            inner: RawReceiver {
                dir: Some(dir),
                active: HashMap::new(),
            },
            user: Ok(None),
        }
    }

    fn scoped<T>(&mut self, operation: impl FnOnce(&mut RawReceiver) -> T) -> Result<T, String> {
        match &self.user {
            Ok(Some(user)) => user
                .with_impersonation(|| operation(&mut self.inner))
                .map_err(|e| e.to_string()),
            Ok(None) => Ok(operation(&mut self.inner)),
            Err(error) => Err(error.clone()),
        }
    }

    pub(crate) fn begin(&mut self, id: u64, name: &str, size: u64) -> Result<(), String> {
        self.scoped(|inner| inner.begin(id, name, size))?
    }
    pub(crate) fn data(&mut self, id: u64, data: &[u8]) -> Result<(), String> {
        self.scoped(|inner| inner.data(id, data))?
    }
    pub(crate) fn end(&mut self, id: u64) -> Result<String, String> {
        self.scoped(|inner| inner.end(id))?
    }
    pub(crate) fn abort(&mut self, id: u64) {
        let _ = self.scoped(|inner| inner.abort(id));
    }
}

impl Drop for FileReceiver {
    fn drop(&mut self) {
        let _ = self.scoped(RawReceiver::discard_all);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_user_context_never_falls_back_to_system_file_writes() {
        let mut receiver = FileReceiver {
            inner: RawReceiver::default(),
            user: Err("session user unavailable".into()),
        };
        assert!(receiver.begin(1, "must-not-exist.txt", 1).is_err());
        assert!(receiver.data(1, b"x").is_err());
        assert!(receiver.end(1).is_err());
        assert!(receiver.inner.active.is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tsremote-agent-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_that_are_taken_get_a_number() {
        let dir = temp_dir("names");
        assert_eq!(free_name(&dir, "a.txt").unwrap(), dir.join("a.txt"));
        std::fs::write(dir.join("a.txt"), b"1").unwrap();
        assert_eq!(free_name(&dir, "a.txt").unwrap(), dir.join("a (2).txt"));
        // A file that is still being received keeps its name reserved.
        std::fs::write(part_of(&dir.join("a (2).txt")), b"").unwrap();
        assert_eq!(free_name(&dir, "a.txt").unwrap(), dir.join("a (3).txt"));
        // No extension, several dots, a leading dot.
        std::fs::write(dir.join("README"), b"").unwrap();
        assert_eq!(free_name(&dir, "README").unwrap(), dir.join("README (2)"));
        std::fs::write(dir.join("x.tar.gz"), b"").unwrap();
        assert_eq!(
            free_name(&dir, "x.tar.gz").unwrap(),
            dir.join("x.tar (2).gz")
        );
        std::fs::write(dir.join(".profile"), b"").unwrap();
        assert_eq!(
            free_name(&dir, ".profile").unwrap(),
            dir.join(".profile (2)")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_are_saved_complete_or_not_at_all() {
        let dir = temp_dir("receive");
        let listing = || {
            let mut names: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let mut receiver = FileReceiver::in_dir(dir.clone());

        // A complete file appears under its own name.
        receiver.begin(1, "报告.txt", 11).unwrap();
        receiver.data(1, b"hello ").unwrap();
        assert_eq!(listing(), ["报告.txt.tsremote-part"]);
        receiver.data(1, b"world").unwrap();
        let answer = receiver.end(1).unwrap();
        assert!(answer.ends_with("报告.txt"), "{answer}");
        assert_eq!(std::fs::read(dir.join("报告.txt")).unwrap(), b"hello world");
        assert_eq!(listing(), ["报告.txt"]);

        // The same name again does not overwrite it.
        receiver.begin(2, "报告.txt", 3).unwrap();
        receiver.data(2, b"new").unwrap();
        assert!(receiver.end(2).unwrap().ends_with("报告 (2).txt"));
        assert_eq!(std::fs::read(dir.join("报告.txt")).unwrap(), b"hello world");

        // Too short, too long, aborted: nothing stays behind.
        receiver.begin(3, "short.bin", 10).unwrap();
        receiver.data(3, b"1234").unwrap();
        assert!(receiver.end(3).is_err());
        receiver.begin(4, "long.bin", 2).unwrap();
        assert!(receiver.data(4, b"123").is_err());
        assert!(receiver.end(4).is_err());
        receiver.begin(5, "aborted.bin", 100).unwrap();
        receiver.data(5, b"1234").unwrap();
        receiver.abort(5);
        receiver.data(5, b"ignored after the abort").unwrap();
        assert_eq!(listing(), ["报告 (2).txt", "报告.txt"]);

        // Names that would leave the directory are refused.
        for name in [r"..\x.txt", "a/b.txt", "NUL", r"C:\x.txt", ""] {
            assert!(receiver.begin(6, name, 1).is_err(), "{name:?}");
        }
        // A receiver that goes away removes its unfinished files.
        receiver.begin(7, "unfinished.bin", 100).unwrap();
        receiver.data(7, b"12").unwrap();
        drop(receiver);
        assert_eq!(listing(), ["报告 (2).txt", "报告.txt"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
