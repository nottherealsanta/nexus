//! What the host-scoped file and recent-files routes do besides HTTP (`fs_api.py`).
//!
//! `nx-server` keeps the routes and the trusted-local check; the functions here block.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::error::FileError;
use crate::{files, search, sys};

pub const LOCAL_ONLY: &str = "local_only";
pub const LOCAL_ERROR: &str = "this file route only works from the machine Core runs on";

/// The 403 body for a caller that is not the trusted local client.
pub fn forbidden_body() -> Value {
    json!({"error": LOCAL_ERROR, "code": LOCAL_ONLY})
}

/// The main working tree of the repository a checkout belongs to, reading `.git` without Git.
pub fn main_checkout(checkout: &Path) -> PathBuf {
    let read = || -> Option<PathBuf> {
        let dotgit = checkout.join(".git");
        if !dotgit.is_file() {
            return None;
        }
        let text = String::from_utf8_lossy(&std::fs::read(dotgit).ok()?).into_owned();
        let line = nx_base::compat::py_strip(text.lines().next()?);
        let gitdir = checkout.join(nx_base::compat::py_strip(line.strip_prefix("gitdir:")?));
        let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
        let common = sys::realpath(gitdir.join(nx_base::compat::py_strip(&common)));
        if common.file_name().is_some_and(|n| n == ".git") {
            common.parent().map(Path::to_path_buf)
        } else {
            Some(common)
        }
    };
    read().unwrap_or_else(|| checkout.to_path_buf())
}

/// Every Git checkout ancestor of `path`, nearest first, as `(checkout root, main checkout)`.
pub fn checkouts_above(path: &Path) -> Vec<(PathBuf, PathBuf)> {
    let start = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    start.ancestors().filter(|p| p.join(".git").exists()).map(|p| (p.to_path_buf(), main_checkout(p))).collect()
}

/// The deepest registered project root or checkout worktree containing `resolved`, without subprocesses.
/// `projects` are `(id, path)` as stored.
pub fn project_for(projects: &[(String, PathBuf)], resolved: &str) -> Option<Value> {
    let target = Path::new(resolved);
    let chains = checkouts_above(target);
    let mut best: Option<(usize, PathBuf, &str)> = None;
    let mut offer = |root: &Path, id| {
        let depth = root.components().count();
        if best.as_ref().is_none_or(|(d, _, _)| depth > *d) {
            best = Some((depth, root.to_path_buf(), id));
        }
    };
    for (id, path) in projects {
        let root = sys::realpath(path);
        if target.starts_with(&root) {
            offer(&root, id.as_str());
        }
        let Some((_, project_main)) = checkouts_above(&root).into_iter().next() else { continue };
        for (checkout, main) in &chains {
            if *main == project_main {
                offer(checkout, id.as_str());
            }
        }
    }
    let (_, root, id) = best?;
    let relative = target.strip_prefix(&root).ok()?;
    let relative = if relative.as_os_str().is_empty() { ".".into() } else { relative.to_string_lossy() };
    Some(json!({"project_id": id, "directory": root.to_string_lossy(), "path": relative}))
}

/// The `files.changed` events for a finished host mutation; also marks the search indexes stale.
pub fn mutation_events(projects: &[(String, PathBuf)], action: &str, done: &Value) -> Vec<Value> {
    let find = |key: &str| done[key].as_str().filter(|p| !p.is_empty()).and_then(|p| project_for(projects, p));
    let (source, destination) = (find("path"), find("to"));
    let same = |a: &Value, b: &Value| a["project_id"] == b["project_id"] && a["directory"] == b["directory"];
    let invalidate = |place: &Value| search::invalidate_index(place["directory"].as_str().map(Path::new));
    let event = |place: &Value| {
        json!({"project_id": place["project_id"], "workspace": place["directory"], "action": action,
               "path": place["path"], "source": "user"})
    };
    let mut events = Vec::new();
    if let Some(source) = &source {
        invalidate(source);
        let mut first = event(source);
        if let Some(destination) = destination.as_ref().filter(|d| same(d, source))
            && matches!(action, "rename" | "duplicate")
        {
            first["to"] = destination["path"].clone();
        }
        events.push(first);
    }
    if let Some(destination) = destination.as_ref().filter(|d| source.as_ref().is_none_or(|s| !same(s, d))) {
        invalidate(destination);
        events.push(event(destination));
    }
    events
}

/// The `files.changed` event for a save by path, when the file is in a project.
pub fn saved_event(projects: &[(String, PathBuf)], done: &Value) -> Option<Value> {
    let project = project_for(projects, done["path"].as_str()?)?;
    search::invalidate_index(project["directory"].as_str().map(Path::new));
    Some(json!({"project_id": project["project_id"], "path": project["path"], "revision": done["revision"],
                "source": "editor", "workspace": project["directory"]}))
}

/// The paths a host mutation must never remove or replace: every project root and Core's home.
pub fn protected_roots(projects: &[(String, PathBuf)]) -> Vec<PathBuf> {
    let home = nx_base::paths::home().unwrap_or_else(|_| nx_base::paths::default_home());
    projects.iter().map(|(_, path)| sys::realpath(path)).chain([home]).collect()
}

/// How to answer a raw file request.
#[derive(Debug, PartialEq)]
pub struct RawPlan {
    pub status: u16,
    /// Lower-case names, in the order Python sets them; the content type is separate.
    pub headers: Vec<(&'static str, String)>,
    pub content_type: String,
    pub start: u64,
    pub length: u64,
}

fn http_date(epoch: f64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let seconds = epoch.floor() as libc::time_t;
    // SAFETY: `tm` is plain data that gmtime_r fills.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&seconds, &mut tm) };
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS.get(tm.tm_wday as usize).unwrap_or(&"Thu"),
        tm.tm_mday,
        MONTHS.get(tm.tm_mon as usize).unwrap_or(&"Jan"),
        tm.tm_year + 1900,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

pub fn raw_plan(resolved: &str, size: u64, mtime: f64, range: &str) -> RawPlan {
    let content_type = crate::mime::guess_type(resolved).unwrap_or_else(|| "application/octet-stream".into());
    let filename = Path::new(resolved).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let disposition = if filename.chars().all(|c| (c as u32) < 256) {
        format!("inline; filename=\"{}\"", filename.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        let quoted: String = filename
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' | b'/' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect();
        format!("inline; filename*=utf-8''{quoted}")
    };
    let mut headers = vec![
        ("content-disposition", disposition),
        ("x-content-type-options", "nosniff".into()),
        ("content-security-policy", "sandbox".into()),
        ("cache-control", "no-cache".into()),
        ("accept-ranges", "bytes".into()),
        ("etag", format!("\"{size:x}-{:x}\"", (mtime * 1_000_000.0) as i64)),
        ("last-modified", http_date(mtime)),
    ];
    let total = i64::try_from(size).unwrap_or(i64::MAX);
    let (mut start, mut end, mut status) = (0i64, total - 1, 200);
    if !range.is_empty() {
        let spec = nx_base::compat::py_strip(range.strip_prefix("bytes=").unwrap_or(range));
        let number = |text: &str| nx_base::compat::py_strip(text).replace('_', "").parse::<i64>().ok();
        let parsed = spec.split_once('-').filter(|_| !spec.contains(',')).and_then(|(from, to)| {
            if from.is_empty() {
                Some(((total - number(to)?).max(0), total - 1))
            } else {
                Some((number(from)?, if to.is_empty() { total - 1 } else { number(to)? }))
            }
        });
        (start, end) = parsed.unwrap_or((-1, -1));
        if start < 0 || end < start || start >= total {
            return RawPlan {
                status: 416,
                headers: vec![("content-range", format!("bytes */{size}")), ("accept-ranges", "bytes".into())],
                content_type: String::new(),
                start: 0,
                length: 0,
            };
        }
        end = end.min(total - 1);
        status = 206;
        headers.push(("content-range", format!("bytes {start}-{end}/{size}")));
    }
    let length = if total > 0 { (end - start + 1).max(0) } else { 0 };
    headers.push(("content-length", length.to_string()));
    RawPlan { status, headers, content_type, start: start as u64, length: length as u64 }
}

/// Why a recent-file post is refused.
#[derive(Debug, PartialEq)]
pub enum RecentError {
    /// 403 with `forbidden_body`.
    Forbidden,
    File(FileError),
}

impl From<FileError> for RecentError {
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

/// The entry to store for `POST /api/recent-files`. `project` returns `(id, path)` of a known project.
pub fn recent_entry(
    data: &Value,
    trusted: bool,
    project: impl FnOnce(&str) -> Result<(String, PathBuf), FileError>,
) -> Result<Value, RecentError> {
    let refuse = |message: &str| Err(RecentError::File(FileError::value(message)));
    let text = |key: &str| data.get(key).and_then(Value::as_str);
    let expand = |value: &str| {
        if value == "~" || value.starts_with("~/") {
            nx_base::paths::expand_user(value)
        } else {
            PathBuf::from(value)
        }
    };
    if data.get("project_id").is_none() {
        let Some(path) = text("path").filter(|p| !p.is_empty()) else {
            return refuse("project_id with path, or an absolute path, is required");
        };
        if !trusted {
            return Err(RecentError::Forbidden);
        }
        let (_, resolved) = files::requested_path(path)?;
        return Ok(json!({"path": resolved.to_string_lossy()}));
    }
    let (Some(id), Some(path)) = (text("project_id"), text("path").filter(|p| !p.is_empty())) else {
        return refuse("project_id and path are required");
    };
    let directory = match data.get("directory") {
        None | Some(Value::Null) => None,
        Some(Value::String(d)) => Some(d.as_str()),
        Some(_) => return refuse("directory must be a string"),
    };
    let (id, project_path) = project(id)?;
    let base = match directory {
        Some(directory) => {
            let expanded = expand(directory);
            if directory.is_empty() || !expanded.is_absolute() {
                return refuse("directory must be absolute");
            }
            sys::realpath(expanded)
        }
        None => sys::realpath(project_path),
    };
    let raw = expand(path);
    let target = if raw.is_absolute() {
        if !trusted {
            return Err(RecentError::Forbidden);
        }
        let target = sys::realpath(raw);
        if !target.starts_with(&base) {
            return refuse("path must be inside the directory");
        }
        target
    } else {
        if Path::new(path).components().any(|c| c == std::path::Component::ParentDir) {
            return refuse("path must stay within the directory");
        }
        let target = sys::realpath(base.join(path));
        if !target.starts_with(&base) {
            return refuse("path must stay within the directory");
        }
        target
    };
    let relative = target.strip_prefix(&base).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
    if relative.is_empty() || relative == "." {
        return refuse("path must name a file");
    }
    let mut entry = json!({"project_id": id, "path": relative});
    if directory.is_some() {
        entry["directory"] = base.to_string_lossy().into();
    }
    Ok(entry)
}
