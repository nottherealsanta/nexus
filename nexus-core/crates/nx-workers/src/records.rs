//! Durable worker records and orphan detection (`workers/records.py`, docs/external-workers.md#recovery-and-orphans).
//!
//! One small file per session under `$NEXUS10_HOME/workers/records/` says which CLI process Nexus started for a
//! turn: pid, process start time, CLI session id and transcript path. Recovery reads it to finish a crashed turn
//! from the CLI's own transcript, and to offer (never perform) cleanup of a process that outlived the daemon. A pid
//! is never killed on its own: the recorded start time must still match, and nothing is killed automatically.
//!
//! These functions block (files, `ps`); async callers use `spawn_blocking`.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use nx_base::json::{PyOptions, loads, py_dumps};
use serde_json::{Map, Value};

use crate::base::{WorkerError, failed, resolve};

fn current_uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { libc::getuid() }
}

pub fn private_directory(path: &Path) -> Result<PathBuf, WorkerError> {
    let parent = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(parent)?;
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(error.into()),
        _ => {}
    }
    let info = std::fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != current_uid() || info.permissions().mode() & 0o7777 != 0o700 {
        return Err(failed(format!(
            "External-worker state directory must be owned, non-symlink and mode 0700: {}",
            path.display()
        )));
    }
    let parent = std::fs::metadata(parent)?;
    if parent.uid() != current_uid() || parent.permissions().mode() & 0o022 != 0 {
        return Err(failed("External-worker state parent must be owned and not writable by other users"));
    }
    Ok(path.to_path_buf())
}

pub fn transcript_path(path: &str, config_dir: &Path) -> Result<PathBuf, WorkerError> {
    let candidate = resolve(Path::new(path));
    if !Path::new(path).is_absolute()
        || !candidate.starts_with(resolve(config_dir))
        || candidate.extension().is_none_or(|e| e != "jsonl")
    {
        return Err(failed("Claude hook transcript path is outside the CLI config directory"));
    }
    Ok(candidate)
}

/// `[A-Za-z0-9][A-Za-z0-9._-]{0,127}`.
pub(crate) fn safe_id(text: &str) -> bool {
    text.len() <= 128
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The kernel's start time text for `pid`, or `None` when no such process exists.
pub fn process_start(pid: i64) -> Option<String> {
    if pid <= 1 {
        return None;
    }
    let mut child = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env_clear()
        .envs([("LC_ALL", "C"), ("PATH", "/bin:/usr/bin")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            _ => {
                // A failed kill or wait means the child is already gone.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    Some(out.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The record store under one Nexus home.
#[derive(Clone, Debug)]
pub struct Records {
    home: PathBuf,
}

impl Records {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    fn dir(&self) -> Result<PathBuf, WorkerError> {
        let workers = private_directory(&self.home.join("workers"))?;
        private_directory(&workers.join("records"))
    }

    fn path(&self, session_id: &str) -> Result<PathBuf, WorkerError> {
        if !safe_id(session_id) {
            return Err(failed("invalid session id for a worker record"));
        }
        Ok(self.dir()?.join(format!("{session_id}.json")))
    }

    pub fn write(&self, session_id: &str, data: &Map<String, Value>) -> Result<(), WorkerError> {
        let path = self.path(session_id)?;
        let temporary = path.with_file_name(format!("{session_id}.json.{}.part", std::process::id()));
        let mut record = data.clone();
        record.insert("session_id".into(), session_id.into());
        let mut out =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary)?;
        out.write_all(py_dumps(&Value::Object(record), &PyOptions::default()).as_bytes())?;
        drop(out);
        std::fs::rename(temporary, path)?;
        Ok(())
    }

    pub fn read(&self, session_id: &str) -> Option<Map<String, Value>> {
        let file = std::fs::File::open(self.path(session_id).ok()?).ok()?;
        let mut raw = Vec::new();
        file.take(65536).read_to_end(&mut raw).ok()?;
        match loads(std::str::from_utf8(&raw).ok()?).ok()? {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn clear(&self, session_id: &str) {
        if let Ok(path) = self.path(session_id)
            && let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("worker record could not be removed: {error}");
        }
    }

    pub fn all(&self) -> Vec<Map<String, Value>> {
        let Some(listing) = self.dir().ok().and_then(|dir| std::fs::read_dir(dir).ok()) else { return Vec::new() };
        let mut names: Vec<String> = listing
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
            .collect();
        names.sort();
        names.iter().filter_map(|name| self.read(name)).filter(|record| !record.is_empty()).collect()
    }

    /// Records whose process is still alive with the same start time (pid reuse does not match).
    pub fn orphans(&self) -> Vec<Map<String, Value>> {
        self.all()
            .into_iter()
            .filter(|record| {
                let pid = record.get("pid").and_then(Value::as_i64);
                let started = record.get("started").and_then(Value::as_str).filter(|s| !s.is_empty());
                pid.zip(started).is_some_and(|(pid, started)| process_start(pid).as_deref() == Some(started))
            })
            .collect()
    }
}

/// TERM the recorded process group, only while pid and start time still match. The caller must be a user action.
pub fn terminate(record: &Map<String, Value>) -> bool {
    let Some(pid) = record.get("pid").and_then(Value::as_i64) else { return false };
    let Some(started) = process_start(pid) else { return false };
    if record.get("started").and_then(Value::as_str) != Some(started.as_str()) {
        return false;
    }
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    // SAFETY: plain syscalls on integers. Nexus starts every worker as its own session and group leader.
    unsafe { libc::getpgid(pid) == pid && libc::killpg(pid, libc::SIGTERM) == 0 }
}
