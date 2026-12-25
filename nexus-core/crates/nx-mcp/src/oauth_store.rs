//! Where a remote MCP server's OAuth tokens and registered client live: `<home>/auth.json`.
//!
//! The same owner-only file the providers use (same lock and atomic rename), one entry per server under
//! the key `mcp-oauth:<scope>:<name>:<url hash>`. The URL hash binds an entry to the address it signed
//! in to: editing a server's URL never sends the old tokens to the new address. `scope` is `global` or
//! the project's log folder (`projects/<hash>`), so the same server name in two projects keeps separate
//! sign-ins.
//!
//! These functions block on a file lock: call them from a blocking thread.

use std::fs;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::config::ServerConfig;

pub const PREFIX: &str = "mcp-oauth:";
const MAX_BYTES: u64 = 1024 * 1024;

fn part(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        let keep = c.is_ascii_alphanumeric() || "_.-".contains(c);
        if keep {
            out.push(c);
        } else if !gap {
            out.push('-');
        }
        gap = !keep;
    }
    out
}

pub fn prefix(scope: &str, name: &str) -> String {
    format!("{PREFIX}{}:{name}:", part(scope))
}

pub fn key(scope: &str, config: &ServerConfig) -> String {
    let digest = format!("{:x}", Sha256::digest(config.url.as_bytes()));
    prefix(scope, &config.name) + &digest.chars().take(12).collect::<String>()
}

fn error(message: String) -> io::Error {
    io::Error::other(message)
}

fn path() -> io::Result<PathBuf> {
    let home = nx_base::paths::home().map_err(|e| error(e.to_string()))?;
    let parent = fs::symlink_metadata(&home).or_else(|_| {
        nx_base::files::private_dir(&home)?;
        fs::symlink_metadata(&home)
    })?;
    // SAFETY: getuid has no preconditions.
    if !parent.is_dir() || parent.uid() != unsafe { libc::getuid() } || parent.mode() & 0o077 != 0 {
        return Err(error(format!("{} must be a private directory (chmod 700)", home.display())));
    }
    Ok(home.join("auth.json"))
}

fn read_all() -> io::Result<Map<String, Value>> {
    let path = path()?;
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path);
    let file = match file {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e),
    };
    let info = file.metadata()?;
    // SAFETY: getuid has no preconditions.
    if info.uid() != unsafe { libc::getuid() } || info.mode() & 0o077 != 0 {
        return Err(error(format!("{} must be private (chmod 600)", path.display())));
    }
    let mut raw = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_BYTES {
        return Err(error(format!("{} is too large", path.display())));
    }
    let data: Value = serde_json::from_slice(&raw)
        .map_err(|_| error(format!("{} is not valid JSON; log in again", path.display())))?;
    Ok(match data {
        Value::Object(map) => map,
        _ => Map::new(),
    })
}

/// Read, change and write the file under `auth.lock`.
fn locked(change: impl FnOnce(&mut Map<String, Value>)) -> io::Result<()> {
    let path = path()?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path.with_file_name("auth.lock"))?;
    // SAFETY: the descriptor is open for the whole call; closing it releases the lock.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut data = read_all()?;
    change(&mut data);
    let text = py_dumps(&Value::Object(data), &PyOptions::default().indented(2));
    nx_base::files::write_private(&path, text.as_bytes())
}

pub fn read(entry_key: &str) -> io::Result<Map<String, Value>> {
    Ok(read_all()?.get(entry_key).and_then(Value::as_object).cloned().unwrap_or_default())
}

pub fn update(entry_key: &str, fields: Map<String, Value>) -> io::Result<()> {
    locked(|data| {
        let mut entry = data.get(entry_key).and_then(Value::as_object).cloned().unwrap_or_default();
        entry.extend(fields);
        data.insert(entry_key.to_string(), entry.into());
    })
}

pub fn clear(entry_key: &str) -> io::Result<()> {
    locked(|data| {
        data.shift_remove(entry_key);
    })
}

/// Drop every stored sign-in for one server name (it was removed, or its address changed).
pub fn forget_server(scope: &str, name: &str) -> io::Result<()> {
    let prefix = prefix(scope, name);
    locked(|data| data.retain(|key, _| !key.starts_with(&prefix)))
}

/// An unreadable credential file is "not signed in", never a failed status call.
pub fn signed_in(scope: &str, config: &ServerConfig) -> bool {
    read(&key(scope, config)).is_ok_and(|entry| entry.get("tokens").and_then(Value::as_object).is_some_and(|t| !t.is_empty()))
}
