//! Leased, bounded workspace watching for the desktop Files/Git surfaces (`file_watch.py`).
//!
//! No file contents or session ids enter these global invalidation events. A failed native watcher falls back to
//! a visible three-second invalidation poll. Changes are grouped as `watchfiles` groups them: a batch ends after
//! a quiet 50 ms step or 250 ms after its first change.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::error::FileError;
use crate::proc::{self, Limits};
use crate::{files, search, sys};

pub const LEASE_SECONDS: f64 = 60.0;
pub const MAX_ROOTS: usize = 32;
pub const MAX_CLIENTS: usize = 256;
pub const MAX_PATHS: usize = 256;
pub const POLL_SECONDS: f64 = 3.0;

pub type Publish = Arc<dyn Fn(&str, Value) + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// NUL-safe ignore classification, with output bounded by the offered path list.
pub async fn ignored_paths(root: &Path, names: &[OsString]) -> HashSet<OsString> {
    let mut payload = Vec::new();
    for name in names {
        payload.extend_from_slice(name.as_bytes());
        payload.push(0);
    }
    let command = proc::git_command(&proc::os_args(&["check-ignore", "--stdin", "-z"]), root);
    let limits = Limits { timeout: Duration::from_secs(5), new_session: false, ..Limits::default() };
    let mut out = Vec::new();
    let done = proc::run(command, Some(&payload), limits, |chunk| {
        out.extend_from_slice(chunk);
        true
    })
    .await;
    match done {
        Ok(done) if done.code == 0 => out.split(|b| *b == 0).map(|n| OsString::from_vec(n.to_vec())).collect(),
        _ => HashSet::new(),
    }
}

type Key = (String, PathBuf);

#[derive(Default)]
struct State {
    leases: HashMap<(Key, String), Instant>,
    tasks: HashMap<Key, (u64, JoinHandle<()>)>,
    modes: HashMap<Key, &'static str>,
    next: u64,
}

impl State {
    fn expire(&mut self, now: Instant) {
        self.leases.retain(|_, until| *until > now);
    }
}

struct Inner {
    publish: Publish,
    clock: Clock,
    state: Mutex<State>,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn alive(&self, key: &Key) -> bool {
        let now = (self.clock)();
        let mut state = self.state();
        state.expire(now);
        state.leases.keys().any(|(k, _)| k == key)
    }

    fn event(&self, key: &Key, kind: &str, data: Value) {
        let mut body = json!({"project_id": key.0, "workspace": key.1.to_string_lossy(), "source": "disk"});
        if let (Some(body), Value::Object(data)) = (body.as_object_mut(), data) {
            body.extend(data);
        }
        (self.publish)(kind, body);
    }

    async fn changes(&self, key: &Key, changed: HashSet<PathBuf>) {
        let root = &key.1;
        let mut names = BTreeSet::new();
        let mut git_changed = false;
        for path in changed {
            match path.strip_prefix(root) {
                Ok(relative) if !relative.components().any(|c| c.as_os_str() == ".git") => {
                    let relative = relative.as_os_str();
                    names.insert(if relative.is_empty() { OsString::from(".") } else { relative.to_os_string() });
                }
                _ => git_changed = true,
            }
        }
        let selected: Vec<OsString> = names.iter().take(MAX_PATHS).cloned().collect();
        if !selected.is_empty() {
            // check-ignore leaves tracked files visible even when a later ignore rule matches.
            let excluded = ignored_paths(root, &selected).await;
            let visible: Vec<String> = selected
                .iter()
                .filter(|n| !excluded.contains(*n))
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            if !visible.is_empty() || names.len() > MAX_PATHS {
                search::invalidate_index(Some(root));
                let omitted = names.len().saturating_sub(MAX_PATHS);
                self.event(key, "files.changed", json!({"paths": visible, "omitted": omitted}));
                git_changed = true;
            }
        }
        if git_changed {
            // An ignore rule, the index or a checkout can change what is visible.
            search::invalidate_index(Some(root));
            self.event(key, "git.changed", json!({}));
        }
    }

    /// The workspace and, when they lie outside it, its Git directories.
    async fn roots(root: &Path) -> Vec<PathBuf> {
        let mut roots = vec![root.to_path_buf()];
        let directory = |answer: Result<(bool, String), FileError>| {
            let (ok, text) = answer.ok()?;
            let text = nx_base::compat::py_strip(&text);
            (ok && !text.is_empty() && Path::new(text).is_dir()).then(|| PathBuf::from(text))
        };
        if let Some(git_dir) = directory(files::git(root, &["rev-parse", "--absolute-git-dir"]).await)
            && !git_dir.starts_with(root)
        {
            roots.push(git_dir);
        }
        let common = files::git(root, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).await;
        if let Some(common) = directory(common)
            && !roots.iter().any(|watched| common.starts_with(watched))
        {
            roots.retain(|watched| !watched.starts_with(&common));
            roots.push(common);
        }
        roots
    }

    /// Watch natively until the leases end; `Err` when the native watcher fails.
    async fn watch(&self, key: &Key) -> notify::Result<()> {
        let roots = Self::roots(&key.1).await;
        let (send, mut receive) = mpsc::unbounded_channel();
        let watched = roots.clone();
        let _watcher = tokio::task::spawn_blocking(move || {
            let mut watcher = notify::recommended_watcher(move |event| {
                // The receiver is gone once the task ends.
                let _ = send.send(event);
            })?;
            for root in &watched {
                watcher.watch(root, RecursiveMode::Recursive)?;
            }
            notify::Result::Ok(watcher)
        })
        .await
        .map_err(|e| notify::Error::generic(&e.to_string()))??;
        let collect = |changed: &mut HashSet<PathBuf>, event: notify::Result<notify::Event>| {
            let event = event?;
            if !event.kind.is_access() {
                changed.extend(event.paths);
            }
            notify::Result::Ok(())
        };
        loop {
            let first = tokio::time::timeout(Duration::from_secs(1), receive.recv()).await;
            let mut changed = HashSet::new();
            match first {
                Ok(Some(event)) => {
                    collect(&mut changed, event)?;
                    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
                    while tokio::time::Instant::now() < deadline {
                        match tokio::time::timeout(Duration::from_millis(50), receive.recv()).await {
                            Ok(Some(event)) => collect(&mut changed, event)?,
                            _ => break,
                        }
                    }
                }
                Ok(None) => return Err(notify::Error::generic("watcher stopped")),
                Err(_) => {}
            }
            if !self.alive(key) {
                return Ok(());
            }
            if !changed.is_empty() {
                self.changes(key, changed).await;
            }
        }
    }

    async fn run(self: Arc<Self>, key: Key, id: u64) {
        if self.watch(&key).await.is_err() {
            self.state().modes.insert(key.clone(), "polling");
            self.event(&key, "files.watch", json!({"status": "polling", "poll_seconds": POLL_SECONDS}));
            while self.alive(&key) {
                self.event(&key, "files.changed", json!({"paths": [], "polling": true}));
                self.event(&key, "git.changed", json!({"polling": true}));
                tokio::time::sleep(Duration::from_secs_f64(POLL_SECONDS)).await;
            }
        }
        let mut state = self.state();
        if state.tasks.get(&key).is_some_and(|(current, _)| *current == id) {
            state.tasks.remove(&key);
            state.modes.remove(&key);
            state.leases.retain(|(k, _), _| *k != key);
        }
    }
}

pub struct FileWatches {
    inner: Arc<Inner>,
}

impl FileWatches {
    pub fn new(publish: Publish) -> Self {
        Self::with_clock(publish, Arc::new(Instant::now))
    }

    pub fn with_clock(publish: Publish, clock: Clock) -> Self {
        Self { inner: Arc::new(Inner { publish, clock, state: Mutex::default() }) }
    }

    /// Take, renew or release a client's lease on a workspace. Must run inside a Tokio runtime.
    pub fn renew(&self, project: &str, root: &Path, client: &str, release: bool) -> Result<Value, FileError> {
        if client.is_empty() || client.chars().count() > 128 {
            return Err(FileError::value("client_id must contain 1 to 128 characters"));
        }
        let root = sys::realpath(root);
        let key: Key = (project.to_string(), root.clone());
        let lease = (key.clone(), client.to_string());
        let now = (self.inner.clock)();
        let mut state = self.inner.state();
        if release {
            state.leases.remove(&lease);
            state.expire(now);
            if !state.leases.keys().any(|(k, _)| *k == key) {
                if let Some((_, task)) = state.tasks.remove(&key) {
                    task.abort();
                }
                state.modes.remove(&key);
            }
            return Ok(json!({"status": "stopped", "lease_seconds": LEASE_SECONDS}));
        }
        if !root.is_dir() {
            return Err(FileError::value("watch root must be a directory"));
        }
        state.expire(now);
        if !state.leases.contains_key(&lease) && state.leases.len() >= MAX_CLIENTS {
            return Err(FileError::value("too many file watcher clients"));
        }
        if !state.tasks.contains_key(&key) && state.tasks.len() >= MAX_ROOTS {
            return Err(FileError::value("too many watched workspaces"));
        }
        state.leases.insert(lease, now + Duration::from_secs_f64(LEASE_SECONDS));
        if !state.tasks.contains_key(&key) {
            state.next += 1;
            let id = state.next;
            state.modes.insert(key.clone(), "watching");
            let task = tokio::spawn(self.inner.clone().run(key.clone(), id));
            state.tasks.insert(key.clone(), (id, task));
        }
        let status = state.modes.get(&key).copied().unwrap_or("watching");
        Ok(json!({"status": status, "lease_seconds": LEASE_SECONDS, "poll_seconds": POLL_SECONDS}))
    }

    pub async fn close(&self) {
        let tasks: Vec<JoinHandle<()>> = {
            let mut state = self.inner.state();
            state.leases.clear();
            state.modes.clear();
            state.tasks.drain().map(|(_, (_, task))| task).collect()
        };
        for task in tasks {
            task.abort();
            // Cancellation is the expected outcome.
            let _ = task.await;
        }
    }
}

impl Drop for FileWatches {
    fn drop(&mut self) {
        for (_, task) in self.inner.state().tasks.values() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ignored_paths_git_metadata_and_large_batches() {
        let temp = tempfile::tempdir().unwrap();
        let root = sys::realpath(temp.path());
        let (ok, _) = files::git(&root, &["init", "-q"]).await.unwrap();
        assert!(ok);
        std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let seen = events.clone();
        let inner = Inner {
            publish: Arc::new(move |kind: &str, data| seen.lock().unwrap().push((kind.into(), data))),
            clock: Arc::new(Instant::now),
            state: Mutex::default(),
        };
        let key: Key = ("p".into(), root.clone());
        let batch = async |paths: Vec<PathBuf>| {
            inner.changes(&key, paths.into_iter().collect()).await;
            std::mem::take(&mut *events.lock().unwrap())
        };
        let kinds = |events: &[(String, Value)]| events.iter().map(|e| e.0.clone()).collect::<Vec<_>>();
        assert!(batch(vec![root.join("a.log")]).await.is_empty());
        assert_eq!(kinds(&batch(vec![root.join(".git/index")]).await), ["git.changed"]);
        assert_eq!(kinds(&batch(vec![root.parent().unwrap().join("common")]).await), ["git.changed"]);
        let many = batch((0..MAX_PATHS + 44).map(|n| root.join(format!("f{n:04}"))).collect()).await;
        assert_eq!(kinds(&many), ["files.changed", "git.changed"]);
        assert_eq!(many[0].1["paths"].as_array().unwrap().len(), MAX_PATHS);
        assert_eq!(many[0].1["omitted"], 44);
    }
}
