//! Owner-only credential file at `<home>/auth.json`, one entry per provider (`auth/store.py`).
//!
//! The file and its directory must be private (0600/0700) and owned by the user. Writes are atomic (temp
//! file + rename). `locked()` is a cross-process lock so two processes (Python or Rust) never rotate the
//! same refresh token at once. Every method here blocks except `alocked`.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value};

use super::AuthError;

const MAX_BYTES: u64 = 256 * 1024;

type Locks = HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>;
static ASYNC_LOCKS: LazyLock<Mutex<Locks>> = LazyLock::new(Mutex::default);

fn uid() -> u32 {
    // SAFETY: `getuid` has no preconditions.
    unsafe { libc::getuid() }
}

pub(crate) fn home() -> Result<PathBuf, AuthError> {
    nx_base::paths::home().map_err(|e| AuthError::credential(e.to_string()))
}

/// An exclusive `flock` held until dropped.
pub struct FileLock {
    _file: File,
}

pub(crate) fn flock(path: &Path) -> Result<FileLock, AuthError> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path)?;
    loop {
        // SAFETY: the descriptor stays open for the whole call; closing it releases the lock.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(FileLock { _file: file });
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
}

/// The lock held across an await (a token refresh).
pub struct AsyncLock {
    _file: FileLock,
    _queue: tokio::sync::OwnedMutexGuard<()>,
}

#[derive(Clone, Debug)]
pub struct CredentialStore {
    /// `None` when the Nexus home is unusable; every access then says why.
    path: Result<PathBuf, AuthError>,
    lock_name: &'static str,
}

impl CredentialStore {
    pub fn new() -> Self {
        Self { path: home().map(|h| h.join("auth.json")), lock_name: "auth.lock" }
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: Ok(path.into()), lock_name: "auth.lock" }
    }

    /// Claude's own credentials and lock, independent of other provider refreshes.
    pub fn direct() -> Self {
        Self { path: home().map(|h| h.join("claude-direct").join("auth.json")), lock_name: "claude-direct.lock" }
    }

    pub fn direct_at(path: impl Into<PathBuf>) -> Self {
        Self { path: Ok(path.into()), lock_name: "claude-direct.lock" }
    }

    pub fn path(&self) -> Result<&Path, AuthError> {
        self.path.as_deref().map_err(Clone::clone)
    }

    fn parent(&self) -> Result<&Path, AuthError> {
        Ok(self.path()?.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))
    }

    fn ensure_dir(&self) -> Result<(), AuthError> {
        let parent = self.parent()?;
        nx_base::files::private_dir(parent)?;
        let info = std::fs::symlink_metadata(parent)?;
        if !info.is_dir() || info.uid() != uid() || info.mode() & 0o077 != 0 {
            return Err(AuthError::credential(format!(
                "{} must be a private directory (chmod 700)",
                parent.display()
            )));
        }
        Ok(())
    }

    /// The whole file, without any shape check.
    pub(crate) fn read_value(&self) -> Result<Value, AuthError> {
        self.ensure_dir()?;
        let path = self.path()?;
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Object(Map::new())),
            Err(e) => return Err(e.into()),
        };
        let fail = |what: &str| AuthError::credential(format!("{} {what}", path.display()));
        let info = file.metadata()?;
        if info.uid() != uid() || info.mode() & 0o077 != 0 {
            return Err(fail("must be private (chmod 600)"));
        }
        let mut raw = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > MAX_BYTES {
            return Err(fail("is too large"));
        }
        serde_json::from_slice(&raw).map_err(|_| fail("is not valid JSON; log in again"))
    }

    pub(crate) fn read_all(&self) -> Result<Map<String, Value>, AuthError> {
        Ok(match self.read_value()? {
            Value::Object(map) => map,
            _ => Map::new(),
        })
    }

    pub fn read(&self, provider: &str) -> Result<Option<Value>, AuthError> {
        Ok(self.read_all()?.shift_remove(provider).filter(Value::is_object))
    }

    pub fn names(&self) -> Result<Vec<String>, AuthError> {
        Ok(self.read_all()?.keys().cloned().collect())
    }

    pub fn write(&self, provider: &str, entry: Option<Value>) -> Result<(), AuthError> {
        let mut data = self.read_all()?;
        match entry {
            Some(entry) => {
                data.insert(provider.into(), entry);
            }
            None => {
                data.shift_remove(provider);
            }
        }
        let temp = self.parent()?.join(format!(".auth-{}.tmp", nx_base::ids::token_hex(6)));
        let text = py_dumps(&data.into(), &PyOptions::default().indented(2));
        let written = nx_base::files::create_new(&temp, 0o600)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .and_then(|()| std::fs::rename(&temp, self.path.as_deref().unwrap_or(Path::new(""))));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        Ok(written?)
    }

    fn lock_path(&self) -> Result<PathBuf, AuthError> {
        self.ensure_dir()?;
        Ok(self.parent()?.join(self.lock_name))
    }

    pub fn locked(&self) -> Result<FileLock, AuthError> {
        flock(&self.lock_path()?)
    }

    /// `locked()` for code that awaits while holding it. Tasks in one process queue on an async lock, and
    /// the file lock is waited for on a blocking thread, so a refresh in flight never blocks the runtime
    /// that would finish it.
    pub async fn alocked(&self) -> Result<AsyncLock, AuthError> {
        let path = self.path()?.to_path_buf();
        // The map guard is dropped before the await.
        let slot = ASYNC_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(path)
            .or_default()
            .clone();
        let queue = slot.lock_owned().await;
        let store = self.clone();
        // A cancelled wait still finishes on its thread and releases the lock when its result is dropped.
        let file = crate::util::blocking(move || store.locked()).await?;
        Ok(AsyncLock { _file: file, _queue: queue })
    }

    /// `read` off the runtime.
    pub async fn aread(&self, provider: &str) -> Result<Option<Value>, AuthError> {
        let (store, provider) = (self.clone(), provider.to_string());
        crate::util::blocking(move || store.read(&provider)).await
    }

    pub async fn awrite(&self, provider: &str, entry: Option<Value>) -> Result<(), AuthError> {
        let (store, provider) = (self.clone(), provider.to_string());
        crate::util::blocking(move || store.write(&provider, entry)).await
    }
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new()
    }
}
