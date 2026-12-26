//! Language-server manager.
//!
//! Owns language server processes: one shared server per (language, project root), lazy start, readiness, idle
//! stop, memory and count limits, crash restart with growing waits, file watching and document sync, and a polite
//! shutdown of every process group when Core shuts down. It is off unless the user's own `[lsp] enabled` is true;
//! when off it starts no watcher or process.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::client::{Callbacks, ClientOptions, LspClient, default_client_capabilities, file_uri, resolve};
use crate::servers::{
    LanguageTable, LspConfig, ServerSpec, find_root, language_for_path, load_table, main_checkout_venv,
    resolve_executable, suffix,
};

const FAILURE_WINDOW: f64 = 60.0;
const LEASE_RENEW_SECONDS: f64 = 15.0;
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(20);
/// Time a lookup may spend comparing the project with the disk.
const SYNC_BUDGET: Duration = Duration::from_millis(300);
const FIRST_SCAN_BUDGET: Duration = Duration::from_secs(5);
/// More changed files than this are only announced, not opened.
const MAX_OPENED_CHANGES: usize = 50;
/// rust-analyzer loads announced files on another thread.
const SETTLE: Duration = Duration::from_millis(150);
const UNSCANNED_DIRS: [&str; 5] = ["node_modules", "target", "venv", "__pycache__", "site-packages"];
const CREATED: u8 = 1;
const CHANGED: u8 = 2;
const DELETED: u8 = 3;

/// File-watch leases (`FileWatches`). Events come back through [`LspManager::watch_published`].
pub trait Watches: Send + Sync {
    fn renew(&self, project: &str, root: &Path, client: &str, release: bool) -> Result<(), String>;
    /// Stop every watcher; only called for watches the manager owns.
    fn close(&self) {}
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

type Stamp = (i128, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let info = std::fs::metadata(path).ok()?;
    Some((i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec()), info.size()))
}

/// The server's files under `root` with their mtime and size, and whether all were seen. Blocking.
fn scan(root: &Path, relevant: impl Fn(&Path) -> bool, budget: Duration) -> (Vec<(PathBuf, Stamp)>, bool) {
    let deadline = std::time::Instant::now() + budget;
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        if std::time::Instant::now() > deadline {
            return (found, false);
        }
        let Ok(entries) = std::fs::read_dir(directory) else { continue };
        for item in entries.flatten() {
            let path = item.path();
            if item.file_type().is_ok_and(|kind| kind.is_dir()) {
                let name = item.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.') && !UNSCANNED_DIRS.contains(&name.as_ref()) {
                    pending.push(path);
                }
            } else if relevant(&path)
                && let Some(stamp) = stamp(&path)
            {
                found.push((path, stamp));
            }
        }
    }
    (found, true)
}

/// Seconds before the next start after `failures` consecutive failures.
pub fn retry_delay(failures: u32) -> f64 {
    if failures <= 1 { 0.0 } else { 2f64.powi((failures - 1).min(30) as i32).min(60.0) }
}

/// Sum RSS of every process in process group `pgid`; blocking.
fn group_rss_bytes(pgid: i32) -> u64 {
    let Ok(output) = Command::new("ps").args(["-eo", "pgid=,rss="]).output() else { return 0 };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let group: i32 = parts.next()?.parse().ok()?;
            let rss: u64 = parts.next()?.parse().ok()?;
            (group == pgid).then_some(rss * 1024)
        })
        .sum()
}

#[derive(Clone)]
struct StartOutcome {
    status: &'static str,
    reason: Option<String>,
}

impl StartOutcome {
    fn new(status: &'static str, reason: Option<String>) -> Self {
        Self { status, reason }
    }
}

struct Failure {
    language: String,
    root: String,
    reason: String,
    failures: u32,
    last_failure: f64,
    retry_after: f64,
}

struct EntryState {
    starting: bool,
    ready: bool,
    indexing: bool,
    reason: Option<String>,
    client: Option<Arc<LspClient>>,
    active: usize,
    last_used: f64,
    stopping: bool,
    failed_recorded: bool,
    watch_leased: bool,
    lock_failure: Option<String>,
    progress_seen: bool,
    progress_ended: bool,
    progress_active: HashSet<String>,
    /// A server_status server has been ready once.
    loaded: bool,
    /// `(uri, change type)`, until loaded.
    held_changes: Vec<(String, u8)>,
    /// What the server was last told of.
    files: HashMap<PathBuf, Stamp>,
    stale: bool,
    stale_reason: Option<String>,
}

struct Entry {
    key: (String, String),
    language: String,
    root: PathBuf,
    spec: ServerSpec,
    server_path: PathBuf,
    state: Mutex<EntryState>,
    status_event: Notify,
    active_zero: watch::Sender<bool>,
    sync_lock: tokio::sync::Mutex<()>,
    /// The outcome of the start task, once it has one.
    started: watch::Sender<Option<StartOutcome>>,
    cancel: CancellationToken,
}

impl Entry {
    fn state(&self) -> MutexGuard<'_, EntryState> {
        lock(&self.state)
    }

    fn client(&self) -> Option<Arc<LspClient>> {
        self.state().client.clone()
    }

    fn watched_relevant(spec: &ServerSpec, path: &Path) -> bool {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        spec.extensions.contains(&suffix(path))
            || spec.root_markers.contains(&name)
            || (spec.language == "rust" && name == "Cargo.lock")
    }

    fn server(&self) -> String {
        self.server_path.to_string_lossy().into_owned()
    }

    fn root_text(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }
}

/// The answer of [`LspManager::acquire`]. Dropping it releases the server.
pub struct AcquireResult {
    /// "ok" (ready client), "indexing" (client alive, not ready), "unavailable".
    pub status: &'static str,
    pub client: Option<Arc<LspClient>>,
    pub language: Option<String>,
    pub root: Option<String>,
    pub server: Option<String>,
    pub reason: Option<String>,
    /// False when the project could not be compared with the disk in time.
    pub fresh: bool,
    lease: Option<(Weak<Inner>, Arc<Entry>)>,
}

impl AcquireResult {
    fn unavailable(language: Option<&str>, root: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            status: "unavailable",
            client: None,
            language: language.map(str::to_owned),
            root,
            server: None,
            reason: Some(reason.into()),
            fresh: true,
            lease: None,
        }
    }

    fn of(entry: &Entry, status: &'static str, reason: Option<String>) -> Self {
        Self {
            status,
            client: None,
            language: Some(entry.language.clone()),
            root: Some(entry.root_text()),
            server: Some(entry.server()),
            reason,
            fresh: true,
            lease: None,
        }
    }

    /// Tell the server what changed on disk since it was acquired.
    pub async fn refresh(&self) {
        if let Some((manager, entry)) = &self.lease
            && let Some(manager) = manager.upgrade()
        {
            manager.refresh(entry).await;
        }
    }

    pub fn release(&mut self) {
        if let Some((manager, entry)) = self.lease.take() {
            let zero = {
                let mut state = entry.state();
                state.active = state.active.saturating_sub(1);
                if let Some(manager) = manager.upgrade() {
                    state.last_used = (manager.clock)();
                }
                state.active == 0
            };
            if zero {
                entry.active_zero.send_replace(true);
            }
        }
    }
}

impl Drop for AcquireResult {
    fn drop(&mut self) {
        self.release();
    }
}

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type MemoryProbe = Arc<dyn Fn(i32) -> u64 + Send + Sync>;

pub struct ManagerOptions {
    pub config: Arc<dyn LspConfig>,
    /// Monotonic seconds.
    pub clock: Clock,
    /// The servers' environment; the process environment when `None`.
    pub env: Option<Vec<(String, String)>>,
    pub watches: Option<Arc<dyn Watches>>,
    /// Whether `close` also closes `watches`.
    pub owns_watches: bool,
    pub memory_probe: MemoryProbe,
    pub tick: Duration,
    pub shutdown_timeout: Duration,
}

impl ManagerOptions {
    pub fn new(config: Arc<dyn LspConfig>) -> Self {
        let origin = std::time::Instant::now();
        Self {
            config,
            clock: Arc::new(move || origin.elapsed().as_secs_f64()),
            env: None,
            watches: None,
            owns_watches: false,
            memory_probe: Arc::new(group_rss_bytes),
            tick: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(5),
        }
    }
}

#[derive(Default)]
struct State {
    /// In start order, as status rows list them.
    entries: Vec<Arc<Entry>>,
    failures: HashMap<(String, String), Failure>,
    /// Popped from `entries` but the process may still be alive.
    stopping: Vec<Arc<Entry>>,
}

impl State {
    fn get(&self, key: &(String, String)) -> Option<Arc<Entry>> {
        self.entries.iter().find(|e| &e.key == key).cloned()
    }

    /// Remove exactly this entry; false when another one (or none) holds its key.
    fn pop(&mut self, entry: &Arc<Entry>) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| !Arc::ptr_eq(e, entry));
        before != self.entries.len()
    }
}

struct Inner {
    config: Arc<dyn LspConfig>,
    clock: Clock,
    env: Option<Vec<(String, String)>>,
    watches: Option<Arc<dyn Watches>>,
    owns_watches: bool,
    memory_probe: MemoryProbe,
    tick: Duration,
    shutdown_timeout: Duration,
    state: Mutex<State>,
    start_lock: tokio::sync::Mutex<()>,
    tasks: Mutex<JoinSet<()>>,
    maintenance: OnceLock<()>,
    closed: AtomicBool,
    closing: CancellationToken,
    this: Weak<Inner>,
}

/// Shared language servers by (language, root); see the module docstring.
#[derive(Clone)]
pub struct LspManager {
    inner: Arc<Inner>,
}

impl LspManager {
    pub fn new(options: ManagerOptions) -> Self {
        let inner = Arc::new_cyclic(|this| Inner {
            config: options.config,
            clock: options.clock,
            env: options.env,
            watches: options.watches,
            owns_watches: options.owns_watches,
            memory_probe: options.memory_probe,
            tick: options.tick,
            shutdown_timeout: options.shutdown_timeout,
            state: Mutex::default(),
            start_lock: tokio::sync::Mutex::new(()),
            tasks: Mutex::default(),
            maintenance: OnceLock::new(),
            closed: AtomicBool::new(false),
            closing: CancellationToken::new(),
            this: this.clone(),
        });
        Self { inner }
    }

    pub async fn table(&self) -> Result<LanguageTable, String> {
        self.inner.table().await
    }

    /// `(language, root)` of every running server that is not being stopped.
    pub fn running(&self) -> Vec<(String, PathBuf)> {
        let state = lock(&self.inner.state);
        state.entries.iter().filter(|e| !e.state().stopping).map(|e| (e.language.clone(), e.root.clone())).collect()
    }

    /// Return a ready (or indexing) shared client for `path`, or a typed refusal.
    pub async fn acquire(&self, path: &Path, language: Option<&str>, wait: Option<Duration>) -> AcquireResult {
        self.inner.acquire(path, language, wait.unwrap_or(Duration::from_secs(20))).await
    }

    /// Make the server's copy of `path` match disk (open it or send a ranged change).
    pub async fn sync_file(&self, path: &Path) -> bool {
        if !self.inner.table().await.is_ok_and(|t| t.enabled) {
            return false;
        }
        let resolved = resolve(path);
        let mut synced = false;
        for entry in self.inner.live_entries() {
            if entry.spec.extensions.contains(&suffix(&resolved))
                && resolved.starts_with(resolve(&entry.root))
                && self.inner.sync_path_entry(&entry, &resolved).await
            {
                synced = true;
            }
        }
        synced
    }

    /// Forward direct edits (or a file-watch batch) to the matching running servers.
    pub async fn note_changed(&self, paths: &[PathBuf]) {
        self.inner.note_changed(paths).await;
    }

    /// A `FileWatches` publication (`files.changed` / `git.changed`).
    pub fn watch_published(&self, kind: &str, data: &Value) {
        if !matches!(kind, "files.changed" | "git.changed") || self.inner.closed.load(Ordering::SeqCst) {
            return;
        }
        let Some(root) = ["workspace", "project_id"].iter().find_map(|k| data[*k].as_str().filter(|s| !s.is_empty()))
        else {
            return;
        };
        let root = resolve(Path::new(root));
        if data["all"].as_bool().unwrap_or(false) {
            for entry in &lock(&self.inner.state).entries {
                let mut state = entry.state();
                if !state.stopping && resolve(&entry.root).starts_with(&root) {
                    state.stale = true;
                    state.stale_reason = Some("files changed in bulk (git checkout or worktree update)".into());
                }
            }
            return;
        }
        let paths: Vec<PathBuf> =
            data["paths"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|p| root.join(p)).collect();
        if !paths.is_empty() {
            let inner = self.inner.clone();
            self.inner.track(async move { inner.note_changed(&paths).await });
        }
    }

    /// Stop servers idle past their configured idle time; returns stopped `language@root` labels.
    pub async fn sweep_idle(&self) -> Vec<String> {
        self.inner.sweep_idle().await
    }

    /// Stop servers the current config no longer allows; returns how many were stopped.
    pub async fn reconcile(&self) -> usize {
        self.inner.reconcile().await
    }

    /// Rows for status UIs: language, state, pid, memory, root, reason, install command.
    pub async fn status(&self) -> Vec<Value> {
        self.inner.status().await
    }

    /// Stop matching running servers (all when neither is given); returns how many were stopped.
    pub async fn stop(&self, language: Option<&str>, root: Option<&Path>) -> usize {
        let root = root.map(|r| resolve(r).to_string_lossy().into_owned());
        let matches =
            |l: &str, r: &str| language.is_none_or(|want| want == l) && root.as_ref().is_none_or(|want| want == r);
        let victims = {
            let mut state = lock(&self.inner.state);
            let victims: Vec<_> =
                state.entries.iter().filter(|e| matches(&e.language, &e.root_text())).cloned().collect();
            for entry in &victims {
                entry.state().stopping = true;
                state.pop(entry);
            }
            state.failures.retain(|_, f| !matches(&f.language, &f.root));
            victims
        };
        self.inner.shutdown_all(&victims).await;
        victims.len()
    }

    /// Stop every server politely, kill any remaining group, and release watchers.
    pub async fn close(&self) {
        let inner = &self.inner;
        if inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        inner.closing.cancel();
        let mut tasks = std::mem::take(&mut *lock(&inner.tasks));
        tasks.shutdown().await;
        let entries = {
            let mut state = lock(&inner.state);
            let mut entries = std::mem::take(&mut state.entries);
            entries.extend(state.stopping.iter().cloned());
            entries
        };
        for entry in &entries {
            entry.state().stopping = true;
        }
        inner.shutdown_all(&entries).await;
        if inner.owns_watches
            && let Some(watches) = &inner.watches
        {
            watches.close();
        }
        for entry in &entries {
            if let Some(client) = entry.client() {
                client.kill_process_group(libc::SIGKILL);
            }
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.closing.cancel();
    }
}

impl Inner {
    fn track(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = lock(&self.tasks);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    async fn table(&self) -> Result<LanguageTable, String> {
        let config = self.config.clone();
        tokio::task::spawn_blocking(move || load_table(config.as_ref())).await.unwrap_or_else(|e| Err(e.to_string()))
    }

    fn live_entries(&self) -> Vec<Arc<Entry>> {
        let state = lock(&self.state);
        state
            .entries
            .iter()
            .filter(|e| {
                let s = e.state();
                !s.stopping && !s.stale && s.client.is_some()
            })
            .cloned()
            .collect()
    }

    fn env_for(&self, entry: &Entry) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = self.env.clone().unwrap_or_else(|| {
            std::env::vars_os()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
                .collect()
        });
        let set = |env: &mut Vec<(String, String)>, key: &str, value: String| {
            env.retain(|(k, _)| k != key);
            env.push((key.to_owned(), value));
        };
        for (key, value) in &entry.spec.env {
            set(&mut env, key, value.clone());
        }
        if entry.spec.language == "python"
            && let Some(venv) = main_checkout_venv(&entry.root)
        {
            let path = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).unwrap_or_default();
            set(&mut env, "VIRTUAL_ENV", venv.to_string_lossy().into_owned());
            set(&mut env, "PATH", format!("{}:{path}", venv.join("bin").display()));
        }
        env
    }

    fn lease(&self, entry: &Entry, release: bool) {
        let mut state = entry.state();
        if state.watch_leased != release {
            return;
        }
        let Some(watches) = &self.watches else { return };
        let client = format!("lsp:{}", entry.language);
        match watches.renew(&entry.root_text(), &entry.root, &client, release) {
            Ok(()) => state.watch_leased = !release,
            Err(error) => {
                state.watch_leased = false;
                tracing::debug!("could not take a file-watch lease for {}: {error}", entry.root.display());
            }
        }
    }

    fn ensure_maintenance(&self) {
        self.maintenance.get_or_init(|| {
            let (this, closing, tick) = (self.this.clone(), self.closing.clone(), self.tick);
            self.track(async move {
                let mut renewed = 0.0;
                loop {
                    tokio::select! {
                        _ = closing.cancelled() => return,
                        _ = tokio::time::sleep(tick) => {}
                    }
                    let Some(inner) = this.upgrade() else { return };
                    inner.sweep_idle().await;
                    inner.reconcile().await; // covers a hand-edited config
                    let now = (inner.clock)();
                    if now - renewed >= LEASE_RENEW_SECONDS {
                        renewed = now;
                        inner.renew_leases();
                    }
                }
            });
        });
    }

    fn renew_leases(&self) {
        let Some(watches) = &self.watches else { return };
        let entries = lock(&self.state).entries.clone();
        for entry in entries {
            let leased = {
                let state = entry.state();
                state.watch_leased && !state.stopping
            };
            if leased {
                let client = format!("lsp:{}", entry.language);
                if let Err(error) = watches.renew(&entry.root_text(), &entry.root, &client, false) {
                    tracing::debug!("could not renew a file-watch lease: {error}");
                }
            }
        }
    }

    // --- server notifications ---------------------------------------------------------------------------------

    fn on_status(&self, entry: &Arc<Entry>, params: &Value) {
        let apply = {
            let mut state = entry.state();
            let message = params["message"].as_str().unwrap_or("");
            if matches!(params["health"].as_str(), Some("warning" | "error")) && is_lock_failure(message) {
                state.lock_failure = Some(message.to_owned());
            }
            !state.starting && state.client.is_some()
        };
        if apply {
            let outcome = self.apply_readiness(entry);
            if entry.spec.ready == "server_status" && outcome.status == "unavailable" {
                let mut state = entry.state();
                state.ready = false;
                state.indexing = true;
                state.reason = outcome.reason;
            }
        }
        entry.status_event.notify_waiters();
    }

    fn on_progress(&self, entry: &Arc<Entry>, token: &Value, value: &Value) {
        let apply = {
            let mut state = entry.state();
            match value["kind"].as_str() {
                Some("begin" | "report") => {
                    state.progress_seen = true;
                    state.progress_active.insert(token.to_string());
                }
                Some("end") => {
                    state.progress_seen = true;
                    state.progress_ended = true;
                    state.progress_active.remove(&token.to_string());
                }
                _ => {}
            }
            !state.starting && entry.spec.ready == "progress" && state.client.is_some()
        };
        if apply {
            self.apply_readiness(entry);
        }
        entry.status_event.notify_waiters();
    }

    // --- starting and readiness -------------------------------------------------------------------------------

    /// Read the current server status/progress into ready/indexing/reason without blocking.
    fn apply_readiness(&self, entry: &Arc<Entry>) -> StartOutcome {
        let mut guard = entry.state();
        let state = &mut *guard;
        if state.stopping {
            let reason = format!("{} language server was stopped", entry.language);
            return StartOutcome::new("unavailable", Some(reason));
        }
        let mut settle = |ready: bool, reason: Option<String>| {
            state.ready = ready;
            state.indexing = !ready;
            state.reason = reason.clone();
            reason
        };
        if state.client.as_ref().is_some_and(|c| c.returncode().is_some()) {
            let reason = settle(false, Some(format!("{} language server exited while indexing", entry.language)));
            return StartOutcome::new("unavailable", reason);
        }
        if entry.spec.ready == "immediate" {
            settle(true, None);
            return StartOutcome::new("ok", None);
        }
        if entry.spec.ready == "server_status" {
            let status = state.client.as_ref().map(|c| c.server_status()).unwrap_or_default();
            let health = status.get("health").and_then(Value::as_str);
            let message = status.get("message").and_then(Value::as_str).unwrap_or("").to_owned();
            if state.lock_failure.is_none() && matches!(health, Some("warning" | "error")) && is_lock_failure(&message)
            {
                state.lock_failure = Some(message.clone());
            }
            let quiescent = status.get("quiescent").and_then(Value::as_bool).unwrap_or(false);
            let (outcome, reason) = if let Some(failure) = &state.lock_failure {
                let reason =
                    format!("Rust workspace needs an updated Cargo.lock and --locked prevents writing it: {failure}");
                ("unavailable", Some(reason))
            } else if quiescent && health == Some("ok") {
                ("ok", None)
            } else if status.is_empty() {
                ("indexing", Some("waiting for server status".into()))
            } else {
                let mut detail = format!("server status: {}", health.filter(|h| !h.is_empty()).unwrap_or("unknown"));
                if !quiescent {
                    detail.push_str(", not quiescent");
                }
                if let Some(first) = message.lines().next() {
                    detail.push_str(&format!(" ({})", first.chars().take(200).collect::<String>()));
                }
                ("indexing", Some(detail))
            };
            state.ready = outcome == "ok";
            state.indexing = !state.ready;
            state.reason = reason.clone();
            if outcome == "ok" {
                self.loaded(state);
            }
            return StartOutcome::new(outcome, reason);
        }
        if state.progress_seen && state.progress_ended && state.progress_active.is_empty() {
            settle(true, None);
            return StartOutcome::new("ok", None);
        }
        let reason =
            if state.progress_seen { "waiting for progress completion" } else { "waiting for progress to start" };
        StartOutcome::new("indexing", settle(false, Some(reason.into())))
    }

    /// First readiness: send the watched-file changes held back during the initial load.
    fn loaded(&self, state: &mut EntryState) {
        state.loaded = true;
        if let Some(client) = state.client.clone()
            && !state.held_changes.is_empty()
        {
            let changes = std::mem::take(&mut state.held_changes);
            self.track(async move { notify_watched(&client, &changes).await });
        }
    }

    async fn wait_ready(&self, entry: &Arc<Entry>, deadline: Instant, limit: Duration) -> StartOutcome {
        if entry.spec.ready == "immediate" {
            return self.apply_readiness(entry);
        }
        loop {
            let changed = entry.status_event.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let outcome = self.apply_readiness(entry);
            if outcome.status != "indexing" {
                return outcome;
            }
            if Instant::now() >= deadline {
                let detail = outcome.reason.unwrap_or_else(|| "server is still indexing".into());
                let reason = format!("still indexing after {}s; {detail}", limit.as_secs_f64());
                let mut state = entry.state();
                state.ready = false;
                state.indexing = true;
                state.reason = Some(reason.clone());
                return StartOutcome::new("indexing", Some(reason));
            }
            let _ = tokio::time::timeout_at(deadline, changed).await;
        }
    }

    async fn do_start(&self, entry: &Arc<Entry>) -> Result<(), String> {
        let mut argv = vec![entry.server()];
        argv.extend(entry.spec.command.iter().skip(1).cloned());
        let mut settings = Map::new();
        settings.insert(entry.spec.language.clone(), Value::Object(entry.spec.settings.clone()));
        settings.extend(entry.spec.settings.clone());
        let (this, weak) = (self.this.clone(), Arc::downgrade(entry));
        let (this2, weak2) = (this.clone(), weak.clone());
        let callbacks = Callbacks {
            on_server_status: Some(Box::new(move |params| {
                if let (Some(inner), Some(entry)) = (this.upgrade(), weak.upgrade()) {
                    inner.on_status(&entry, &params);
                }
            })),
            on_progress: Some(Box::new(move |token, value| {
                if let (Some(inner), Some(entry)) = (this2.upgrade(), weak2.upgrade()) {
                    inner.on_progress(&entry, token, value);
                }
            })),
            ..Callbacks::default()
        };
        let client = Arc::new(LspClient::new(
            argv,
            &entry.root,
            Some(self.env_for(entry)),
            ClientOptions {
                name: format!("{} language server", entry.spec.language),
                initialization_options: Value::Object(entry.spec.initialization_options.clone()),
                settings,
                callbacks,
                ..ClientOptions::default()
            },
        ));
        entry.state().client = Some(client.clone());
        let (root, spec) = (resolve(&entry.root), entry.spec.clone());
        let (files, _) = tokio::task::spawn_blocking(move || {
            scan(&root, |path| Entry::watched_relevant(&spec, path), FIRST_SCAN_BUDGET)
        })
        .await
        .map_err(|e| e.to_string())?;
        entry.state().files = files.into_iter().collect();
        let mut capabilities = default_client_capabilities();
        capabilities["experimental"] = json!({"serverStatusNotification": true});
        client.start().await.map_err(|e| e.to_string())?;
        let folders = [entry.root.clone()];
        client
            .initialize_with(Some(file_uri(&entry.root)), None, &folders, Some(capabilities), Some(INITIALIZE_TIMEOUT))
            .await
            .map_err(|e| e.to_string())?;
        self.lease(entry, false);
        let (this, closing, watched) = (self.this.clone(), self.closing.clone(), entry.clone());
        self.track(async move {
            let code = tokio::select! {
                _ = closing.cancelled() => return,
                code = client.wait_exit() => code,
            };
            if let Some(inner) = this.upgrade() {
                inner.exited(&watched, code);
            }
        });
        Ok(())
    }

    fn exited(&self, entry: &Arc<Entry>, code: Option<i32>) {
        if entry.state().stopping || self.closed.load(Ordering::SeqCst) {
            return;
        }
        {
            let mut state = lock(&self.state);
            if entry.state().failed_recorded || !state.pop(entry) {
                return;
            }
            entry.state().failed_recorded = true;
            let code = code.map_or_else(|| "None".into(), |c| c.to_string());
            let reason = format!("{} language server exited unexpectedly (exit code {code})", entry.language);
            self.mark_failure(&mut state, entry, reason);
        }
        self.lease(entry, true);
    }

    async fn run_start(self: Arc<Self>, entry: Arc<Entry>) {
        let started = tokio::select! {
            result = self.do_start(&entry) => Some(result),
            _ = entry.cancel.cancelled() => None,
        };
        let Some(started) = started else {
            self.cleanup_failed(&entry).await;
            entry.started.send_replace(Some(StartOutcome::new("cancelled", None)));
            return;
        };
        let outcome = match started {
            Ok(()) => {
                entry.state().starting = false;
                self.apply_readiness(&entry)
            }
            Err(error) => StartOutcome::new(
                "unavailable",
                Some(format!("could not start {} language server: {error}", entry.spec.language)),
            ),
        };
        if outcome.status == "unavailable" {
            self.drop_failed(&entry, outcome.reason.as_deref()).await;
        } else {
            let mut state = entry.state();
            state.starting = false;
            state.ready = outcome.status == "ok";
            state.indexing = outcome.status == "indexing";
            state.reason = outcome.reason.clone();
            state.last_used = (self.clock)();
        }
        entry.started.send_replace(Some(outcome));
    }

    fn mark_failure(&self, state: &mut State, entry: &Entry, reason: String) {
        let now = (self.clock)();
        let fresh = || Failure {
            language: entry.language.clone(),
            root: entry.root_text(),
            reason: String::new(),
            failures: 0,
            last_failure: now,
            retry_after: 0.0,
        };
        let failure = state.failures.entry(entry.key.clone()).or_insert_with(fresh);
        if now - failure.last_failure > FAILURE_WINDOW {
            *failure = fresh();
        }
        failure.failures += 1;
        failure.last_failure = now;
        failure.reason = reason;
        failure.retry_after = now + retry_delay(failure.failures);
    }

    async fn drop_failed(&self, entry: &Arc<Entry>, reason: Option<&str>) {
        {
            let mut state = lock(&self.state);
            state.pop(entry);
            let first = !std::mem::replace(&mut entry.state().failed_recorded, true);
            if first {
                let reason = reason.filter(|r| !r.is_empty()).unwrap_or("failed to start");
                self.mark_failure(&mut state, entry, reason.to_owned());
            }
        }
        self.cleanup_failed(entry).await;
    }

    async fn cleanup_failed(&self, entry: &Arc<Entry>) {
        entry.state().stopping = true;
        lock(&self.state).stopping.push(entry.clone());
        if let Some(client) = entry.client() {
            client.shutdown(self.shutdown_timeout).await;
        }
        self.lease(entry, true);
        lock(&self.state).stopping.retain(|e| !Arc::ptr_eq(e, entry));
    }

    // --- documents and watched files ---------------------------------------------------------------------------

    async fn sync_path_entry(&self, entry: &Entry, path: &Path) -> bool {
        let _sync = entry.sync_lock.lock().await;
        let client = {
            let state = entry.state();
            match &state.client {
                Some(client) if !state.stopping && client.returncode().is_none() => client.clone(),
                _ => return false,
            }
        };
        let file_path = resolve(path);
        let uri = file_uri(&file_path);
        let read = file_path.clone();
        let text = tokio::task::spawn_blocking(move || read.is_file().then(|| read_text(&read)).flatten())
            .await
            .ok()
            .flatten();
        let Some(text) = text else {
            if client.has_document(&uri) {
                let _ = client.close_document(&file_path).await;
            }
            return false;
        };
        let Some(open) = client.document(&uri) else {
            return client.open_document(&file_path, &text, &entry.language, 1).await.is_ok();
        };
        if open.text == text {
            return true;
        }
        let old: Vec<char> = open.text.chars().collect();
        let new: Vec<char> = text.chars().collect();
        let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let (mut end_old, mut end_new) = (old.len(), new.len());
        while end_old > start && end_new > start && old[end_old - 1] == new[end_new - 1] {
            end_old -= 1;
            end_new -= 1;
        }
        let edit = (start, end_old, new[start..end_new].iter().collect::<String>());
        client.edit_document(&file_path, &[edit], None).await.is_ok()
    }

    async fn note_changed(&self, paths: &[PathBuf]) {
        if paths.is_empty() || self.closed.load(Ordering::SeqCst) {
            return;
        }
        let resolved: Vec<PathBuf> = paths.iter().map(|p| resolve(p)).collect();
        for entry in self.live_entries() {
            if entry.client().is_none_or(|c| c.returncode().is_some()) {
                continue;
            }
            let client = entry.client();
            let root = resolve(&entry.root);
            let mut changes: Vec<(PathBuf, u8)> = Vec::new();
            for path in &resolved {
                if !Entry::watched_relevant(&entry.spec, path) || !path.starts_with(&root) {
                    continue;
                }
                let found = stamp(path);
                let opened = client.as_ref().is_some_and(|c| c.has_document(&file_uri(path)));
                let mut state = entry.state();
                let kind = match found {
                    None => {
                        state.files.remove(path);
                        DELETED
                    }
                    Some(found) => {
                        if state.files.insert(path.clone(), found).is_some() || opened {
                            CHANGED
                        } else {
                            CREATED
                        }
                    }
                };
                changes.retain(|(known, _)| known != path);
                changes.push((path.clone(), kind));
            }
            self.apply_changes(&entry, &changes).await;
        }
    }

    async fn apply_changes(&self, entry: &Arc<Entry>, changes: &[(PathBuf, u8)]) {
        let Some(client) = entry.client() else { return };
        if changes.is_empty() || client.returncode().is_some() {
            return;
        }
        // rust-analyzer told of a Cargo.lock change during its first load can report quiescent with an
        // empty crate graph for good.
        let holding = entry.spec.ready == "server_status" && !entry.state().loaded;
        for (path, kind) in changes {
            // An opened document takes effect before the next request; an announcement alone may not.
            let opened = client.has_document(&file_uri(path));
            let source = entry.spec.extensions.contains(&suffix(path));
            if opened || (source && *kind != DELETED && !holding && changes.len() <= MAX_OPENED_CHANGES) {
                self.sync_path_entry(entry, path).await;
            }
        }
        let watched: Vec<(String, u8)> = changes.iter().map(|(path, kind)| (file_uri(path), *kind)).collect();
        if holding {
            let mut state = entry.state();
            for (uri, kind) in watched {
                match state.held_changes.iter_mut().find(|(known, _)| *known == uri) {
                    Some(held) => held.1 = kind,
                    None => state.held_changes.push((uri, kind)),
                }
            }
        } else {
            notify_watched(&client, &watched).await;
        }
    }

    /// Tell the server what changed on disk; returns (everything was compared, the file set or a manifest moved).
    async fn refresh(&self, entry: &Arc<Entry>) -> (bool, bool) {
        let root = resolve(&entry.root);
        let spec = entry.spec.clone();
        let work = async {
            let (found, complete) = tokio::task::spawn_blocking(move || {
                scan(&root, |path| Entry::watched_relevant(&spec, path), SYNC_BUDGET)
            })
            .await
            .ok()?;
            let changes = {
                let mut state = entry.state();
                let mut changes = Vec::new();
                for (path, stamp) in &found {
                    let known = state.files.insert(path.clone(), *stamp);
                    if known != Some(*stamp) {
                        changes.push((path.clone(), if known.is_none() { CREATED } else { CHANGED }));
                    }
                }
                if complete {
                    let seen: HashSet<&PathBuf> = found.iter().map(|(path, _)| path).collect();
                    let mut gone: Vec<PathBuf> = state.files.keys().filter(|p| !seen.contains(p)).cloned().collect();
                    gone.sort();
                    for path in gone {
                        state.files.remove(&path);
                        changes.push((path, DELETED));
                    }
                }
                changes
            };
            self.apply_changes(entry, &changes).await;
            let moved =
                changes.iter().any(|(path, kind)| *kind != CHANGED || !entry.spec.extensions.contains(&suffix(path)));
            Some((complete, moved))
        };
        tokio::time::timeout(SYNC_BUDGET * 3, work).await.ok().flatten().unwrap_or((false, true))
    }

    // --- capacity, idle sweep, acquire ------------------------------------------------------------------------

    fn is_idle(entry: &Entry) -> bool {
        let state = entry.state();
        !state.starting && !state.stopping && state.active == 0 && state.client.is_some()
    }

    async fn memory_total(&self, entries: &[Arc<Entry>]) -> u64 {
        let pids: Vec<i32> = entries.iter().filter_map(|e| e.client()?.pid()).collect();
        if pids.is_empty() {
            return 0;
        }
        let probe = self.memory_probe.clone();
        tokio::task::spawn_blocking(move || pids.into_iter().map(|pid| probe(pid)).sum()).await.unwrap_or(0)
    }

    async fn make_room(&self, table: &LanguageTable, key: &(String, String)) -> Option<String> {
        loop {
            let live: Vec<_> =
                lock(&self.state).entries.iter().filter(|e| !e.state().stopping && &e.key != key).cloned().collect();
            if live.is_empty() {
                return None;
            }
            let total = self.memory_total(&live).await;
            let over_count = live.len() as i64 >= table.max_servers;
            let over_memory = i128::from(total) > i128::from(table.max_memory_mb) * 1024 * 1024;
            if !over_count && !over_memory {
                return None;
            }
            let victim = live
                .iter()
                .filter(|e| Self::is_idle(e))
                .min_by(|a, b| a.state().last_used.total_cmp(&b.state().last_used));
            let Some(victim) = victim else {
                return Some(format!(
                    "all running language servers are busy ({} running, {} MB; max_servers {}, max_memory_mb {})",
                    live.len(),
                    total / (1024 * 1024),
                    table.max_servers,
                    table.max_memory_mb
                ));
            };
            {
                let mut state = lock(&self.state);
                if !state.pop(victim) {
                    continue;
                }
                victim.state().stopping = true;
            }
            self.shutdown_entry(victim, self.shutdown_timeout).await;
        }
    }

    async fn shutdown_entry(&self, entry: &Arc<Entry>, timeout: Duration) {
        entry.state().stopping = true;
        lock(&self.state).stopping.push(entry.clone());
        if entry.started.borrow().is_none() {
            entry.cancel.cancel();
            let _ = entry.started.subscribe().wait_for(Option::is_some).await;
        }
        if let Some(client) = entry.client() {
            client.shutdown(timeout).await;
        }
        self.lease(entry, true);
        lock(&self.state).stopping.retain(|e| !Arc::ptr_eq(e, entry));
    }

    async fn shutdown_all(&self, entries: &[Arc<Entry>]) {
        let Some(this) = self.this.upgrade() else { return };
        let mut tasks = JoinSet::new();
        for entry in entries {
            let (inner, entry) = (this.clone(), entry.clone());
            tasks.spawn(async move { inner.shutdown_entry(&entry, inner.shutdown_timeout).await });
        }
        while tasks.join_next().await.is_some() {}
    }

    async fn sweep_idle(&self) -> Vec<String> {
        let Ok(table) = self.table().await else { return Vec::new() };
        let now = (self.clock)();
        let victims: Vec<Arc<Entry>> = {
            let mut state = lock(&self.state);
            let victims: Vec<_> = state
                .entries
                .iter()
                .filter(|e| {
                    let minutes = e.spec.idle_minutes.unwrap_or(table.idle_minutes as f64);
                    Self::is_idle(e) && now - e.state().last_used >= minutes * 60.0
                })
                .cloned()
                .collect();
            for victim in &victims {
                victim.state().stopping = true;
                state.pop(victim);
            }
            victims
        };
        for victim in &victims {
            self.shutdown_entry(victim, self.shutdown_timeout).await;
        }
        victims.iter().map(|e| format!("{}@{}", e.language, e.root.display())).collect()
    }

    async fn reconcile(&self) -> usize {
        if lock(&self.state).entries.is_empty() {
            return 0;
        }
        let Ok(table) = self.table().await else { return 0 };
        let victims: Vec<Arc<Entry>> = {
            let mut state = lock(&self.state);
            let victims: Vec<_> = state
                .entries
                .iter()
                .filter(|e| !table.enabled || table.spec(&e.language).is_none_or(|s| !s.enabled))
                .cloned()
                .collect();
            for victim in &victims {
                victim.state().stopping = true;
                state.pop(victim);
            }
            victims
        };
        self.shutdown_all(&victims).await;
        victims.len()
    }

    async fn acquire(&self, path: &Path, language: Option<&str>, limit: Duration) -> AcquireResult {
        if self.closed.load(Ordering::SeqCst) {
            return AcquireResult::unavailable(None, None, "the LSP manager is closed");
        }
        let deadline = Instant::now() + limit;
        let table = match self.table().await {
            Ok(table) => table,
            Err(error) => {
                return AcquireResult::unavailable(None, None, format!("could not read [lsp] config: {error}"));
            }
        };
        if !table.enabled {
            return AcquireResult::unavailable(None, None, "LSP is disabled ([lsp] enabled = false)");
        }
        let Some(spec) = language_for_path(&table, path, language).cloned() else {
            let mut name = suffix(path);
            if name.is_empty() {
                name = path.to_string_lossy().into_owned();
            } else if let Some(original) = path.extension() {
                name = format!(".{}", original.to_string_lossy());
            }
            return AcquireResult::unavailable(None, None, format!("no language server configured for {name}"));
        };
        if !spec.enabled {
            let reason = format!("the {} language server is disabled", spec.language);
            return AcquireResult::unavailable(Some(&spec.language), None, reason);
        }
        let (finding, of) = (spec.clone(), path.to_path_buf());
        let Ok(root) = tokio::task::spawn_blocking(move || find_root(&finding, &of)).await else {
            return AcquireResult::unavailable(Some(&spec.language), None, "could not find the project root");
        };
        let root_text = root.to_string_lossy().into_owned();
        let key = (spec.language.clone(), root_text.clone());
        let refuse = |reason: String| AcquireResult::unavailable(Some(&spec.language), Some(root_text.clone()), reason);
        {
            let now = (self.clock)();
            let mut state = lock(&self.state);
            if state.failures.get(&key).is_some_and(|f| now - f.last_failure > FAILURE_WINDOW) {
                state.failures.remove(&key);
            }
            if let Some(failure) = state.failures.get(&key)
                && now < failure.retry_after
            {
                return refuse(format!(
                    "restart paused for {:.1}s after {} failures: {}",
                    failure.retry_after - now,
                    failure.failures,
                    failure.reason
                ));
            }
        }
        let mut server_path: Option<PathBuf> = None;
        loop {
            let existing = lock(&self.state).get(&key);
            if let Some(existing) = existing {
                let (stale, active, stale_reason) = {
                    let state = existing.state();
                    (state.stale, state.active, state.stale_reason.clone())
                };
                if !stale {
                    return self.join_entry(&existing, path, deadline, limit).await;
                }
                let waiting = || {
                    let reason = stale_reason.clone().unwrap_or_else(|| "server is stale".into());
                    AcquireResult::of(
                        &existing,
                        "indexing",
                        Some(format!("{reason}; waiting for active lookups to finish")),
                    )
                };
                if active > 0 {
                    let mut zero = existing.active_zero.subscribe();
                    let _ = tokio::time::timeout_at(deadline, zero.wait_for(|z| *z)).await;
                    if existing.state().active > 0 {
                        return waiting();
                    }
                }
                let victim = {
                    let mut state = lock(&self.state);
                    let idle = existing.state().active == 0;
                    let popped = idle && state.pop(&existing);
                    if popped {
                        existing.state().stopping = true;
                    }
                    popped
                };
                if victim {
                    let remaining = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100));
                    self.shutdown_entry(&existing, self.shutdown_timeout.min(remaining)).await;
                }
                continue;
            }
            if server_path.is_none() {
                match resolve_executable(&spec, Some(&root)).await {
                    Ok(found) => server_path = Some(found),
                    Err(reason) => return refuse(reason),
                }
            }
            let entry = {
                let _starting = self.start_lock.lock().await;
                let existing = lock(&self.state).get(&key);
                match existing {
                    Some(entry) => entry,
                    None => {
                        if let Some(denied) = self.make_room(&table, &key).await {
                            return refuse(denied);
                        }
                        let Some(this) = self.this.upgrade() else { return refuse("the LSP manager is closed".into()) };
                        let entry = Arc::new(Entry {
                            key: key.clone(),
                            language: spec.language.clone(),
                            root: root.clone(),
                            spec: spec.clone(),
                            server_path: server_path.clone().unwrap_or_default(),
                            state: Mutex::new(EntryState {
                                starting: true,
                                ready: false,
                                indexing: false,
                                reason: None,
                                client: None,
                                active: 0,
                                last_used: (self.clock)(),
                                stopping: false,
                                failed_recorded: false,
                                watch_leased: false,
                                lock_failure: None,
                                progress_seen: false,
                                progress_ended: false,
                                progress_active: HashSet::new(),
                                loaded: false,
                                held_changes: Vec::new(),
                                files: HashMap::new(),
                                stale: false,
                                stale_reason: None,
                            }),
                            status_event: Notify::new(),
                            active_zero: watch::Sender::new(true),
                            sync_lock: tokio::sync::Mutex::new(()),
                            started: watch::Sender::new(None),
                            cancel: CancellationToken::new(),
                        });
                        lock(&self.state).entries.push(entry.clone());
                        tokio::spawn(this.run_start(entry.clone()));
                        self.ensure_maintenance();
                        entry
                    }
                }
            };
            if entry.state().stale {
                continue;
            }
            return self.join_entry(&entry, path, deadline, limit).await;
        }
    }

    async fn join_entry(&self, entry: &Arc<Entry>, path: &Path, deadline: Instant, limit: Duration) -> AcquireResult {
        let unavailable = |reason: Option<String>| AcquireResult::of(entry, "unavailable", reason);
        let stopped = || {
            AcquireResult::unavailable(
                Some(&entry.language),
                Some(entry.root_text()),
                "the language server was stopped",
            )
        };
        let mut started = entry.started.subscribe();
        let outcome = match tokio::time::timeout_at(deadline, started.wait_for(Option::is_some)).await {
            Err(_) => {
                let reason = format!("still starting after {}s", limit.as_secs_f64());
                return AcquireResult::of(entry, "indexing", Some(reason));
            }
            Ok(Err(_)) => return stopped(),
            Ok(Ok(outcome)) => outcome.clone(),
        };
        let Some(outcome) = outcome else { return stopped() };
        match outcome.status {
            "cancelled" => return stopped(),
            "unavailable" => return unavailable(outcome.reason),
            _ => {}
        }
        let mut outcome = self.wait_ready(entry, deadline, limit).await;
        if outcome.status == "unavailable" {
            self.drop_failed(entry, outcome.reason.as_deref()).await;
            return unavailable(outcome.reason);
        }
        if entry.state().stopping {
            return stopped();
        }
        if entry.client().is_some() {
            self.sync_path_entry(entry, path).await;
        }
        let mut fresh = true;
        if outcome.status == "ok" && entry.client().is_some() {
            let (complete, moved) = self.refresh(entry).await;
            fresh = complete;
            if moved && entry.spec.ready == "server_status" {
                tokio::time::sleep(SETTLE).await;
                outcome = self.wait_ready(entry, deadline, limit).await;
                if outcome.status == "unavailable" {
                    return unavailable(outcome.reason);
                }
            }
        }
        let state = lock(&self.state);
        let current = state.get(&entry.key).is_some_and(|e| Arc::ptr_eq(&e, entry));
        let mut entry_state = entry.state();
        if entry_state.stopping || !current {
            drop(entry_state);
            return stopped();
        }
        if entry_state.stale {
            let reason = entry_state
                .stale_reason
                .clone()
                .unwrap_or_else(|| "the language server is stale after a bulk file change".into());
            drop(entry_state);
            return AcquireResult::of(entry, "indexing", Some(reason));
        }
        entry_state.active += 1;
        entry.active_zero.send_replace(false);
        entry_state.last_used = (self.clock)();
        let client = entry_state.client.clone();
        drop(entry_state);
        let mut result = AcquireResult::of(entry, outcome.status, outcome.reason);
        result.client = client;
        result.fresh = fresh;
        result.lease = Some((self.this.clone(), entry.clone()));
        result
    }

    // --- status -----------------------------------------------------------------------------------------------

    async fn status(&self) -> Vec<Value> {
        let table = match self.table().await {
            Ok(table) => table,
            // Status must not take Core down.
            Err(error) => {
                return vec![json!({"language": null, "state": "failed", "pid": null, "memory_mb": null,
                    "root": null, "reason": format!("could not read [lsp] config: {error}"), "install_command": "",
                    "enabled": false, "server": null})];
            }
        };
        let now = (self.clock)();
        let (entries, failures) = {
            let state = lock(&self.state);
            let mut entries = state.entries.clone();
            entries.extend(
                state.stopping.iter().filter(|e| e.client().is_some_and(|c| c.returncode().is_none())).cloned(),
            );
            let failures: Vec<(String, f64, String, String)> = state
                .failures
                .values()
                .map(|f| (f.language.clone(), f.last_failure, f.root.clone(), f.reason.clone()))
                .collect();
            (entries, failures)
        };
        // Table order, so rows do not move as servers start and stop. A language removed from the table
        // keeps its row, last, until its process is gone.
        let mut specs = table.specs.clone();
        for entry in &entries {
            if !specs.iter().any(|s| s.language == entry.language) {
                specs.push(entry.spec.clone());
            }
        }
        let mut rows = Vec::new();
        for spec in specs {
            let language = &spec.language;
            let mine: Vec<Arc<Entry>> = entries.iter().filter(|e| &e.language == language).cloned().collect();
            let mut row = json!({
                "language": language,
                "enabled": table.enabled && table.spec(language).is_some() && spec.enabled,
                "state": "disabled",
                "pid": null,
                "memory_mb": null,
                "root": null,
                "reason": null,
                "install_command": spec.install_command,
                "server": null,
            });
            if let Some(first) = mine.first() {
                let pids: Vec<i32> = mine.iter().filter_map(|e| e.client()?.pid()).collect();
                let memory = self.memory_total(&mine).await;
                let roots: Vec<String> = mine.iter().map(|e| e.root_text()).collect();
                let running = mine.iter().all(|e| {
                    let s = e.state();
                    s.ready && !s.starting && !s.stale
                });
                row["state"] = if running { "running" } else { "indexing" }.into();
                row["pid"] = pids.first().copied().into();
                if !pids.is_empty() {
                    row["memory_mb"] = ((memory as f64 / (1024.0 * 1024.0)).round_ties_even() as u64).into();
                }
                row["root"] = if roots.len() == 1 { roots[0].clone().into() } else { Value::Null };
                row["roots"] = roots.into();
                row["server"] = first.server().into();
                row["reason"] = mine
                    .iter()
                    .find_map(|e| {
                        let s = e.state();
                        let any = s.stale || s.reason.is_some() || s.lock_failure.is_some();
                        any.then(|| {
                            s.stale_reason.clone().or_else(|| s.reason.clone()).or_else(|| s.lock_failure.clone())
                        })
                    })
                    .flatten()
                    .into();
            } else if !table.enabled {
                row["reason"] = "LSP is disabled ([lsp] enabled = false)".into();
            } else if !spec.enabled {
                row["reason"] = "the language server is disabled".into();
            } else if let Some((_, _, root, reason)) = failures
                .iter()
                .filter(|(l, at, ..)| l == language && now - at <= FAILURE_WINDOW)
                .max_by(|a, b| a.1.total_cmp(&b.1))
            {
                row["state"] = "failed".into();
                row["root"] = root.clone().into();
                row["reason"] = reason.clone().into();
            } else {
                match resolve_executable(&spec, None).await {
                    Ok(path) => {
                        row["state"] = "ready".into();
                        row["server"] = path.to_string_lossy().into_owned().into();
                    }
                    Err(reason) => {
                        let failed = reason.contains("did not answer --version");
                        row["state"] = if failed { "failed" } else { "not_installed" }.into();
                        row["reason"] = reason.into();
                    }
                }
            }
            rows.push(row);
        }
        rows
    }
}

fn is_lock_failure(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("--locked") || lower.contains("cannot update the lock file")
}

async fn notify_watched(client: &LspClient, changes: &[(String, u8)]) {
    let changes: Vec<Value> = changes.iter().map(|(uri, kind)| json!({"uri": uri, "type": kind})).collect();
    let _ = client.notify("workspace/didChangeWatchedFiles", json!({"changes": changes}), None).await;
}

/// Python's `read_text`: UTF-8 with universal newlines; `None` when it cannot be read.
pub(crate) fn read_text(path: &Path) -> Option<String> {
    let text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
    Some(if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text })
}
