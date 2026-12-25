//! Per-host recent files: the last 50 opened paths, kept in Core's home (`recent_files.py`). Blocking.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

use crate::error::FileError;

pub const MAX_RECENT_FILES: usize = 50;
pub const FILE_NAME: &str = "recent-files.json";
static LOCK: Mutex<()> = Mutex::new(());

fn file() -> Result<PathBuf, FileError> {
    nx_base::paths::home().map(|home| home.join(FILE_NAME)).map_err(|e| FileError::value(e.to_string()))
}

fn valid(entry: &Value) -> bool {
    let Some(path) = entry.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) else {
        return false;
    };
    if let Some(project) = entry.get("project_id") {
        if project.as_str().is_none_or(str::is_empty) {
            return false;
        }
        if entry.get("directory").is_some_and(|d| !d.is_string()) {
            return false;
        }
        return !path.starts_with('/');
    }
    path.starts_with('/')
}

fn read(path: &Path) -> Vec<Value> {
    let data: Value = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return unreadable(path),
        },
        Err(_) => return unreadable(path),
    };
    match data {
        Value::Array(items) => items.into_iter().filter(valid).take(MAX_RECENT_FILES).collect(),
        _ => Vec::new(),
    }
}

fn unreadable(path: &Path) -> Vec<Value> {
    tracing::warn!("recent-files: ignoring unreadable {}", path.display());
    Vec::new()
}

fn key(entry: &Value) -> (bool, &str, &str, &str) {
    let text = |name| entry.get(name).and_then(Value::as_str).unwrap_or("");
    if entry.get("project_id").is_some() {
        (true, text("project_id"), text("directory"), text("path"))
    } else {
        (false, "", "", text("path"))
    }
}

/// The stored recent files, most recent first; untrusted clients get no absolute entries.
pub fn list_entries(include_absolute: bool) -> Result<Vec<Value>, FileError> {
    list_in(&file()?, include_absolute)
}

pub fn list_in(path: &Path, include_absolute: bool) -> Result<Vec<Value>, FileError> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = read(path);
    if !include_absolute {
        entries.retain(|entry| entry.get("project_id").is_some());
    }
    Ok(entries)
}

/// Move `entry` to the front, deduplicated, capped at 50, and write atomically. Returns the full list.
pub fn add(entry: Value) -> Result<Vec<Value>, FileError> {
    add_in(&file()?, entry)
}

pub fn add_in(path: &Path, entry: Value) -> Result<Vec<Value>, FileError> {
    if !valid(&entry) {
        return Err(FileError::value("invalid recent-file entry"));
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = read(path);
    entries.retain(|existing| key(existing) != key(&entry));
    entries.insert(0, entry);
    entries.truncate(MAX_RECENT_FILES);
    let data = nx_base::json::py_dumps(&Value::Array(entries.clone()), &nx_base::json::PyOptions::compact());
    let io = |e: std::io::Error| FileError::value(e.to_string());
    if let Some(parent) = path.parent().filter(|p| !p.exists()) {
        nx_base::files::private_dir(parent).map_err(io)?;
    }
    nx_base::files::write_atomic(path, data.as_bytes(), 0o600).map_err(io)?;
    Ok(entries)
}
