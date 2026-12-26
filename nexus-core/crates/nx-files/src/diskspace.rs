//! Free space for Core's home and temporary volumes, with warnings and disk-full errors (`diskspace.py`).
//!
//! A monitor checks both volumes about once a minute and publishes one global `disk.space` event when the state
//! crosses a threshold (warning below 10 GB, critical below 2 GB) and one when it recovers. Recovery needs a
//! little headroom above the warning threshold so free space hovering near the line does not repeat the event.
//! `NEXUS_DISK_WARNING_GB` and `NEXUS_DISK_CRITICAL_GB` (GiB, floats) override the thresholds.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};

use crate::cargo_env;

pub const WARNING_BYTES: u64 = 10 * 1024 * 1024 * 1024;
pub const CRITICAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const CHECK_SECONDS: f64 = 60.0;
pub const RECOVER_MARGIN: f64 = 1.05;
pub const BUILD_SCAN_LIMIT: usize = 5;
pub const TURN_DISK_FULL_MESSAGE: &str = "The disk is full, so Nexus could not save this turn's progress. Free some space, then press Continue: the conversation up to the last saved message is kept and will be sent again.";

fn env_bytes(name: &str, default: u64) -> u64 {
    let value = std::env::var(name).ok().and_then(|raw| raw.trim().parse::<f64>().ok());
    match value {
        Some(value) if value > 0.0 => (value * 1_073_741_824.0) as u64,
        _ => default,
    }
}

pub fn warning_bytes() -> u64 {
    if dev_low_file().is_some_and(|file| file.exists()) {
        return 1 << 62;
    }
    env_bytes("NEXUS_DISK_WARNING_GB", WARNING_BYTES)
}

/// In development only: while this file exists the disk reads as low, so a check can start and end the warning.
pub fn dev_low_file() -> Option<PathBuf> {
    let dev =
        std::env::var("NEXUS10_DEV").is_ok_and(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"));
    std::env::var_os("NEXUS_DEV_DISK_LOW").filter(|_| dev).map(PathBuf::from)
}

pub fn critical_bytes() -> u64 {
    env_bytes("NEXUS_DISK_CRITICAL_GB", CRITICAL_BYTES)
}

pub fn format_bytes(value: Option<u64>) -> String {
    let Some(value) = value else { return "unknown".into() };
    let v = value as f64;
    match value {
        _ if value >= 1 << 40 => format!("{:.1} TB", v / (1u64 << 40) as f64),
        _ if value >= 1 << 30 => format!("{:.1} GB", v / (1u64 << 30) as f64),
        _ if value >= 1 << 20 => format!("{:.0} MB", v / (1u64 << 20) as f64),
        _ if value >= 1 << 10 => format!("{:.0} KB", v / 1024.0),
        _ => format!("{value} B"),
    }
}

/// `(free, total)` of the volume holding `path`.
fn disk_usage(path: &Path) -> Option<(u64, u64)> {
    let path = crate::sys::cstr(path).ok()?;
    // SAFETY: `statvfs` is plain data the call fills; the path is NUL-terminated.
    let mut out: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut out) } != 0 {
        return None;
    }
    let unit = out.f_frsize as u64;
    Some((out.f_bavail as u64 * unit, out.f_blocks as u64 * unit))
}

fn volume(name: &str, path: &Path) -> Value {
    let checked = path.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/"));
    let usage = disk_usage(checked);
    json!({"name": name, "path": path.to_string_lossy(), "free_bytes": usage.map(|u| u.0),
           "total_bytes": usage.map(|u| u.1)})
}

pub fn volume_paths() -> Vec<(String, PathBuf)> {
    let home = nx_base::paths::home().unwrap_or_else(|_| nx_base::paths::default_home());
    let temp = std::env::temp_dir();
    let mut paths = vec![("home".to_string(), home)];
    if crate::sys::realpath(&temp) != crate::sys::realpath(&paths[0].1) {
        paths.push(("temp".into(), temp));
    }
    paths
}

/// Current free space of home's and the temporary folder's volumes (blocking).
pub fn measure(paths: Option<&[(String, PathBuf)]>) -> Value {
    let defaults;
    let paths = match paths {
        Some(paths) if !paths.is_empty() => paths,
        _ => {
            defaults = volume_paths();
            &defaults
        }
    };
    let volumes: Vec<Value> = paths.iter().map(|(name, path)| volume(name, path)).collect();
    let smallest = volumes.iter().filter(|v| v["free_bytes"].is_u64()).min_by_key(|v| v["free_bytes"].as_u64());
    let (free, path) = smallest.map_or((Value::Null, Value::Null), |v| (v["free_bytes"].clone(), v["path"].clone()));
    json!({"volumes": volumes, "free_bytes": free, "path": path, "warning_bytes": warning_bytes(),
           "critical_bytes": critical_bytes(), "checked_at": nx_base::time::now()})
}

/// State for a free-space reading, keeping a warning until space rises above the hysteresis margin.
pub fn classify(free: Option<u64>, previous: Option<&str>) -> &'static str {
    let Some(free) = free else { return "ok" };
    let warning = warning_bytes();
    if free < critical_bytes() {
        "critical"
    } else if free < warning || (previous == Some("warning") && free < (warning as f64 * RECOVER_MARGIN) as u64) {
        "warning"
    } else {
        "ok"
    }
}

fn message(state: &str, measured: &Value) -> String {
    let free = format_bytes(measured["free_bytes"].as_u64());
    let path = measured["path"].as_str().filter(|p| !p.is_empty()).unwrap_or("the disk");
    let critical = format_bytes(Some(critical_bytes()));
    match state {
        "critical" => format!(
            "The disk is nearly full: {free} free at {path}. Free some space; Nexus cannot start new turns or \
             automations until at least {critical} is free."
        ),
        "warning" => format!(
            "Disk space is low: {free} free at {path}. Nexus stores sessions there; free space before it runs out \
             (Nexus does not start new turns below {critical})."
        ),
        _ => format!("Disk space recovered: {free} free at {path}; Nexus can start turns again."),
    }
}

/// Size of the largest Nexus-made build folders under the Cargo home's `build` (slow: walks every file).
pub fn scan_build_folders(limit: usize) -> Vec<Value> {
    sizes(cargo_env::folders(), limit)
}

fn sizes(folders: Vec<PathBuf>, limit: usize) -> Vec<Value> {
    let mut sized: Vec<(PathBuf, u64)> = folders
        .into_iter()
        .map(|folder| {
            let mut total = 0;
            let mut stack = vec![folder.clone()];
            while let Some(current) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&current) else { continue };
                for entry in entries.flatten() {
                    let Ok(kind) = entry.file_type() else { continue };
                    if kind.is_dir() {
                        stack.push(entry.path());
                    } else if kind.is_file() {
                        total += entry.metadata().map_or(0, |m| m.len());
                    }
                }
            }
            (folder, total)
        })
        .collect();
    sized.sort_by_key(|item| std::cmp::Reverse(item.1));
    sized.into_iter().take(limit).map(|(p, b)| json!({"path": p.to_string_lossy(), "bytes": b})).collect()
}

#[derive(Default)]
pub struct Monitor {
    previous: Option<&'static str>,
    pub latest: Option<Value>,
}

impl Monitor {
    pub fn update(&mut self, measured: Value) -> Value {
        let state = classify(measured["free_bytes"].as_u64(), self.previous);
        let text = message(state, &measured);
        let mut snapshot = measured;
        snapshot["state"] = state.into();
        snapshot["previous_state"] = self.previous.into();
        snapshot["message"] = text.into();
        self.previous = Some(state);
        self.latest = Some(snapshot.clone());
        snapshot
    }
}

static MONITOR: Mutex<Monitor> = Mutex::new(Monitor { previous: None, latest: None });

fn shared() -> MutexGuard<'static, Monitor> {
    MONITOR.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn cached() -> Option<Value> {
    shared().latest.clone()
}

/// Feed an injected reading through the same state machine (tests and simulations).
pub fn set_for_tests(measured: Value) -> Value {
    shared().update(measured)
}

pub fn reset_for_tests() {
    *shared() = Monitor::default();
}

pub fn critical() -> bool {
    shared().latest.as_ref().is_some_and(|s| s["state"] == "critical")
}

pub fn refusal_message() -> String {
    let snapshot = cached().unwrap_or_default();
    let Some(free) = snapshot["free_bytes"].as_u64() else {
        return "Nexus cannot start a new turn or automation: the disk is nearly full. Free some space and try again."
            .into();
    };
    format!(
        "Nexus cannot start a new turn or automation: the disk is nearly full ({} free at {}). Free some space and \
         try again once at least {} is free.",
        format_bytes(Some(free)),
        snapshot["path"].as_str().unwrap_or("None"),
        format_bytes(Some(critical_bytes()))
    )
}

pub fn turn_message() -> &'static str {
    TURN_DISK_FULL_MESSAGE
}

/// Whether an I/O failure means the disk is full.
pub fn is_disk_full_io(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ENOSPC)
}

/// Whether a SQLite failure means the disk (or a temporary file) is full.
pub fn is_disk_full_sqlite(code: Option<i32>, text: &str) -> bool {
    let text = text.to_lowercase();
    code.is_some_and(|c| matches!(c & 0xFF, 13 | 10))
        || ["disk is full", "unable to open database file", "disk i/o error"].iter().any(|m| text.contains(m))
}

pub fn event_data(snapshot: &Value, build_folders: Option<Vec<Value>>) -> Value {
    const KEYS: [&str; 9] = [
        "state",
        "previous_state",
        "free_bytes",
        "path",
        "warning_bytes",
        "critical_bytes",
        "volumes",
        "message",
        "checked_at",
    ];
    let mut data = Value::Object(KEYS.iter().map(|k| (k.to_string(), snapshot[*k].clone())).collect());
    if let Some(folders) = build_folders {
        data["build_folders"] = folders.into();
    }
    data
}

async fn measured(paths: Option<Vec<(String, PathBuf)>>) -> Value {
    tokio::task::spawn_blocking(move || measure(paths.as_deref())).await.unwrap_or_default()
}

async fn folders() -> Vec<Value> {
    tokio::task::spawn_blocking(|| scan_build_folders(BUILD_SCAN_LIMIT)).await.unwrap_or_default()
}

/// Sends one event: its kind and data.
pub type Publish = dyn Fn(&str, Value) + Send + Sync;

/// Measure once, update the state, and publish one global event when the state changed.
pub async fn refresh(publish: Option<&Publish>, paths: Option<Vec<(String, PathBuf)>>) -> Value {
    let measured = measured(paths).await;
    let snapshot = shared().update(measured);
    let state = snapshot["state"].as_str().unwrap_or("ok");
    if state != snapshot["previous_state"].as_str().unwrap_or("ok") {
        if let Some(publish) = publish {
            let found = if state == "ok" { None } else { Some(folders().await) };
            publish("disk.space", event_data(&snapshot, found));
        }
        let text = snapshot["message"].as_str().unwrap_or("");
        if state == "critical" {
            tracing::error!("{text}");
        } else {
            tracing::warn!("{text}");
        }
    }
    snapshot
}

/// Check until `token` is cancelled.
pub async fn monitor(
    publish: &Publish,
    interval: Option<f64>,
    paths: Option<Vec<(String, PathBuf)>>,
    token: nx_types::CancellationToken,
) {
    let interval = interval.filter(|s| *s > 0.0 && s.is_finite()).unwrap_or(CHECK_SECONDS);
    loop {
        refresh(Some(publish), paths.clone()).await;
        tokio::select! {
            () = token.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs_f64(interval)) => {}
        }
    }
}

/// The latest snapshot (measured now if the monitor has not run yet), optionally naming build folders.
pub async fn status(include_folders: bool) -> Value {
    let mut snapshot = match cached() {
        Some(snapshot) => snapshot,
        None => {
            let mut snapshot = measured(None).await;
            let state = classify(snapshot["free_bytes"].as_u64(), None);
            let text = message(state, &snapshot);
            snapshot["state"] = state.into();
            snapshot["previous_state"] = Value::Null;
            snapshot["message"] = text.into();
            snapshot
        }
    };
    if include_folders {
        snapshot["build_folders"] = folders().await.into();
    }
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn thresholds_hysteresis_and_messages() {
        let mut monitor = Monitor::default();
        let mut feed = |free: u64| monitor.update(json!({"free_bytes": free, "path": "/x"}));
        assert_eq!(feed(20 * GB)["state"], "ok");
        let warning = feed(5 * GB);
        assert_eq!((warning["state"].as_str(), warning["previous_state"].as_str()), (Some("warning"), Some("ok")));
        assert!(warning["message"].as_str().unwrap().starts_with("Disk space is low: 5.0 GB free at /x."));
        assert_eq!(feed(10 * GB + GB / 4)["state"], "warning");
        assert_eq!(feed(GB)["state"], "critical");
        let back = feed(11 * GB);
        assert_eq!(back["message"], "Disk space recovered: 11.0 GB free at /x; Nexus can start turns again.");
        assert_eq!(classify(None, None), "ok");
        assert_eq!(format_bytes(Some(1536)), "2 KB");
        assert_eq!(format_bytes(None), "unknown");
        assert!(is_disk_full_sqlite(Some(13), "x") && !is_disk_full_sqlite(None, "locked"));
        assert_eq!(event_data(&back, None).as_object().unwrap().len(), 9);
    }

    #[test]
    fn measures_the_smallest_volume_and_sizes_folders() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("a")).unwrap();
        std::fs::write(temp.path().join("a/f"), [0; 7]).unwrap();
        let measured = measure(Some(&[("home".into(), temp.path().join("missing"))]));
        assert!(measured["free_bytes"].as_u64().unwrap() > 0);
        assert_eq!(sizes(vec![temp.path().join("a")], 5)[0]["bytes"], 7);
    }
}
