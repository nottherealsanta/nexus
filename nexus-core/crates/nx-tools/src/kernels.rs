//! Daemon-owned persistent Monty kernels.
//!
//! Monty runs in the Python sidecar with no mounts or OS handler. This module owns everything else: kernel ids
//! and session trees, limits, tool dispatch and approval, events, output retention, timeouts and cancellation.
//! Nested calls run as their own tasks so a timeout or interrupt stops them (and their commands) before the cell
//! is reported and the kernel is discarded; each one publishes exactly one `code.call` event.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use nx_types::{CancellationToken, StoredRef, Tool, ToolCall, ToolContext, ToolError, ToolOutput, clip};
use serde_json::{Map, Value, json};
use tokio::sync::{OwnedMutexGuard, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::{py, sidecar};

pub const MAX_KERNELS: usize = 256; // registered kernels; idle ones are heap snapshots holding no process
pub const MAX_WORKERS: usize = 16; // Monty worker processes held at once; further cells wait for one
pub const MAX_SHARED_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING_COPY_BYTES: usize = 256 * 1024 * 1024;
const MAX_RECLAIMED: usize = 1024; // remembered ids of evicted kernels, for a clear error
pub const MAX_CALLS: usize = 64;
const STORE_WAIT: Duration = Duration::from_secs(2); // how long `store_output` waits for a busy kernel
pub const MAX_STORED_ENTRY: usize = 1_000_000; // one `outputs` entry, as in the bash job store
pub const MAX_STORED_TOTAL: usize = 3_000_000; // all `outputs` entries of one kernel; oldest are evicted first
const STDOUT_CLIP: usize = 10_000; // printed stdout of a cell: 5,000 head + 5,000 tail
const RESULT_CLIP: usize = 12_000;
pub const MAX_CELLS: usize = 100; // retained metadata; cell numbers keep increasing
const MAX_KEPT_CHARS: usize = 300_000; // completed outputs a failed cell keeps in `last_outputs`
const INTERRUPTED: &str = "interrupted or timed out";

fn limits() -> Value {
    json!({"max_feed_duration_secs": 10, "max_memory": 64 * 1024 * 1024,
           "max_recursion_depth": 200, "max_suspensions": 1024})
}

pub type Approve = Arc<dyn Fn(ToolCall, Value) -> BoxFuture<'static, Result<bool, ToolError>> + Send + Sync>;
pub type Publish = Arc<dyn Fn(&str, Value) + Send + Sync>;
/// Is this session running a turn? Its kernels are not evicted.
pub type IsActive = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// What one `code` call runs with.
pub struct Run {
    pub root: String,
    pub caller: String,
    /// The root session of the caller's tree; shared values live per tree.
    pub tree: String,
    pub tree_created: f64,
    pub ctx: ToolContext,
    pub tools: Vec<Arc<dyn Tool>>,
    pub approve: Approve,
    pub publish: Publish,
    pub isolated: bool,
    /// These exist only in cells (never as provider tools); they return JSON, which the cell gets parsed.
    pub kernel_tools: Vec<Arc<dyn Tool>>,
}

#[derive(Default, Clone)]
struct HeapState {
    variables: Value,
    names: Vec<String>,
    kept_outputs_chars: usize,
    kept_stdout_chars: usize,
    stored: Vec<(String, usize)>,
    aliases: Vec<(String, String)>,
    has_outputs: bool,
    version: u64,
}

#[derive(Default)]
struct State {
    counter: u64,
    users: BTreeSet<String>,
    cells: VecDeque<Value>,
    variables: Value,
    names: Vec<String>,
    kept_outputs_chars: usize,
    kept_stdout_chars: usize,
    stored: Vec<(String, usize)>,   // `outputs` keys (oldest first) and chars
    aliases: Vec<(String, String)>, // "bash:last" / "code:last" -> the key it points at
    has_outputs: bool,
    version: u64,
    /// Heap metadata as of the last checkpoint; copied to a child at launch without locking the cell.
    committed: HeapState,
    /// The sidecar pending-copy key a launched child loads on its first cell.
    copy_key: Option<String>,
    last_used: f64,
    last_used_at: f64,
    /// The sidecar process holding this kernel's heap, once it has one.
    generation: Option<u64>,
    /// Held against `MAX_WORKERS` while it has a worker.
    slot: Option<tokio::sync::OwnedSemaphorePermit>,
    cancel: Option<CancellationToken>,
}

impl State {
    fn heap(&self) -> HeapState {
        HeapState {
            variables: self.variables.clone(),
            names: self.names.clone(),
            kept_outputs_chars: self.kept_outputs_chars,
            kept_stdout_chars: self.kept_stdout_chars,
            stored: self.stored.clone(),
            aliases: self.aliases.clone(),
            has_outputs: self.has_outputs,
            version: self.version,
        }
    }

    fn set_heap(&mut self, heap: HeapState) {
        self.variables = heap.variables;
        self.names = heap.names;
        self.kept_outputs_chars = heap.kept_outputs_chars;
        self.kept_stdout_chars = heap.kept_stdout_chars;
        self.stored = heap.stored;
        self.aliases = heap.aliases;
        self.has_outputs = heap.has_outputs;
        self.version = heap.version;
    }
}

struct PendingCopy {
    heap: HeapState,
}

pub struct Kernel {
    pub id: String,
    pub created_by: String,
    pub created: f64,
    lock: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<State>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn monotonic() -> f64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes the timespec it is given.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    now.tv_sec as f64 + now.tv_nsec as f64 / 1e9
}

impl Kernel {
    pub fn busy(&self) -> bool {
        self.lock.try_lock().is_err()
    }

    fn touch(&self) {
        let mut state = locked(&self.state);
        state.last_used = monotonic();
        state.last_used_at = nx_base::time::now();
    }

    /// Kernel metadata; `summary` omits retained cell bodies for compact listings.
    pub fn json(&self, summary: bool) -> Value {
        let busy = self.busy();
        let s = locked(&self.state);
        let variables = if s.variables.is_array() { s.variables.clone() } else { json!([]) };
        let mut data = json!({"id": self.id, "created_by": self.created_by, "created": self.created,
            "cell_count": s.counter, "last_used": s.last_used, "last_used_at": s.last_used_at, "busy": busy,
            "users": s.users, "variables": variables,
            "cells_clipped": s.counter.saturating_sub(s.cells.len() as u64)});
        if !summary {
            data["cells"] = s.cells.iter().cloned().collect();
        }
        data
    }
}

#[derive(Default)]
struct Registry {
    items: Vec<Arc<Kernel>>,
    main: HashMap<String, String>,
    reclaimed: VecDeque<String>,
    /// root -> reclaimed default kernel id, told once.
    notices: HashMap<String, String>,
    /// Child session id -> its launcher's kernel copy, used when its kernel first registers.
    pending: VecDeque<(String, PendingCopy)>,
    /// Latched shared store root -> sidecar generation, to detect a sidecar restart.
    store_gens: HashMap<String, u64>,
    pending_copy_limit: Option<usize>,
}

impl Registry {
    fn find(&self, id: &str) -> Option<Arc<Kernel>> {
        self.items.iter().find(|k| k.id == id).cloned()
    }
    fn forget(&mut self, id: &str) {
        self.items.retain(|k| k.id != id);
        self.main.retain(|_, kid| kid != id);
    }
}

/// Why a sidecar request failed.
struct Failed {
    message: String,
    /// The worker or process is gone; the kernel cannot be kept.
    dead: bool,
}

struct Inner {
    registry: Mutex<Registry>,
    host: sidecar::Host,
    workers: Arc<Semaphore>,
    is_active: Option<IsActive>,
    closing: tokio_util::task::TaskTracker,
    stopped: AtomicBool,
    started: f64,
}

#[derive(Clone)]
pub struct Kernels(Arc<Inner>);

/// Kernel state errors after which Monty cannot go on.
fn fatal(error: &str) -> bool {
    ["MemoryError", "TimeoutError", "RecursionError", "suspension limit"].iter().any(|m| error.contains(m))
}

impl Kernels {
    pub fn new(is_active: Option<IsActive>) -> Self {
        Self::with_python(is_active, None)
    }

    pub fn with_python(is_active: Option<IsActive>, python: Option<PathBuf>) -> Self {
        Self(Arc::new(Inner {
            registry: Mutex::default(),
            host: sidecar::Host::new(python),
            workers: Arc::new(Semaphore::new(MAX_WORKERS)),
            is_active,
            closing: tokio_util::task::TaskTracker::new(),
            stopped: AtomicBool::new(false),
            started: nx_base::time::now(),
        }))
    }

    pub fn started(&self) -> f64 {
        self.0.started
    }

    pub fn get(&self, kernel_id: &str) -> Result<Arc<Kernel>, ToolError> {
        // The guard must be gone before `missing` takes the registry again.
        let found = locked(&self.0.registry).find(kernel_id);
        found.ok_or_else(|| ToolError(self.missing(kernel_id)))
    }

    pub fn list(&self) -> Vec<Arc<Kernel>> {
        locked(&self.0.registry).items.clone()
    }

    /// The default kernel of a session.
    pub fn main(&self, root: &str) -> Option<String> {
        locked(&self.0.registry).main.get(root).cloned()
    }

    /// Point (or with `None`, unpoint) a session's default kernel.
    pub fn set_main(&self, root: &str, kernel_id: Option<String>) {
        let mut registry = locked(&self.0.registry);
        match kernel_id {
            Some(id) => registry.main.insert(root.to_owned(), id),
            None => registry.main.remove(root),
        };
    }

    pub fn missing(&self, kernel_id: &str) -> String {
        if locked(&self.0.registry).reclaimed.iter().any(|k| k == kernel_id) {
            return format!("kernel {kernel_id} was reclaimed (idle, limit reached); its variables are gone");
        }
        format!("no kernel {kernel_id}")
    }

    /// The kernel to use, created when needed; at the cap, the least recently used idle one is reclaimed.
    pub fn select(&self, root: &str, caller: &str, kernel_id: Option<&str>) -> Result<Arc<Kernel>, ToolError> {
        let wanted = kernel_id.map(str::to_owned).or_else(|| self.main(root));
        if let Some(wanted) = wanted {
            let kernel = self.get(&wanted)?;
            kernel.touch();
            return Ok(kernel);
        }
        // Asked without the registry lock: the daemon takes its own lock to answer.
        let mut active = HashSet::new();
        if let Some(is_active) = &self.0.is_active {
            let items = self.list();
            if items.len() >= MAX_KERNELS {
                active.extend(items.iter().filter(|k| is_active(&k.created_by)).map(|k| k.id.clone()));
            }
        }
        let mut registry = locked(&self.0.registry);
        if registry.items.len() >= MAX_KERNELS {
            let victim = registry
                .items
                .iter()
                .filter(|k| !k.busy() && !active.contains(&k.id))
                .min_by(|a, b| locked(&a.state).last_used.total_cmp(&locked(&b.state).last_used))
                .cloned()
                .ok_or_else(|| {
                    ToolError(format!(
                        "live kernel limit ({MAX_KERNELS}) reached and every kernel is busy; try again shortly"
                    ))
                })?;
            let roots: Vec<String> =
                registry.main.iter().filter(|(_, k)| **k == victim.id).map(|(r, _)| r.clone()).collect();
            for owner in roots {
                registry.notices.insert(owner, victim.id.clone());
            }
            registry.reclaimed.push_back(victim.id.clone());
            while registry.reclaimed.len() > MAX_RECLAIMED {
                registry.reclaimed.pop_front();
            }
            registry.forget(&victim.id);
            self.close_later(victim);
        }
        let pending = registry
            .pending
            .iter()
            .position(|(id, _)| id == root)
            .and_then(|index| registry.pending.remove(index))
            .map(|(_, copy)| copy);
        let mut state = State::default();
        if let Some(copy) = pending {
            state.set_heap(copy.heap);
            state.committed = state.heap();
            state.copy_key = Some(root.to_owned());
        }
        let kernel = Arc::new(Kernel {
            id: nx_base::ids::new_id("krn"),
            created_by: caller.to_owned(),
            created: nx_base::time::now(),
            lock: Arc::default(),
            state: Mutex::new(state),
        });
        kernel.touch();
        registry.items.push(kernel.clone());
        registry.main.insert(root.to_owned(), kernel.id.clone());
        Ok(kernel)
    }

    /// Drop the worker and heap. Cleanup: a broken worker must not mask a cell error or fail a delete.
    async fn close(&self, kernel: &Kernel) {
        let (generation, slot) = {
            let mut state = locked(&kernel.state);
            (state.generation.take(), state.slot.take())
        };
        if let Some(generation) = generation
            && let Ok(mut exchange) = self.0.host.send(generation, json!({"op": "close", "kernel": kernel.id}))
        {
            let _ = tokio::time::timeout(Duration::from_secs(5), exchange.messages.recv()).await;
        }
        drop(slot);
    }

    fn close_later(&self, kernel: Arc<Kernel>) {
        let this = self.clone();
        self.0.closing.spawn(async move { this.close(&kernel).await });
    }

    async fn retire(&self, kernel: &Kernel) {
        locked(&self.0.registry).forget(&kernel.id);
        self.close(kernel).await;
    }

    fn registered(&self, kernel: &Kernel) -> bool {
        locked(&self.0.registry).find(&kernel.id).is_some()
    }

    /// One request to the kernel's worker, with no callbacks expected.
    async fn request(&self, kernel: &Kernel, mut message: Value) -> Result<Value, Failed> {
        let gone = |e: ToolError| Failed { message: e.0, dead: true };
        let generation = locked(&kernel.state).generation.ok_or_else(|| gone(ToolError::new(sidecar::STOPPED)))?;
        message["kernel"] = json!(kernel.id);
        let mut exchange = self.0.host.send(generation, message).map_err(gone)?;
        while let Some(reply) = exchange.messages.recv().await {
            if let Some(ok) = reply.get("ok") {
                return Ok(ok.clone());
            }
            if let Some(error) = reply["error"].as_str() {
                return Err(Failed { message: error.to_owned(), dead: reply["crashed"] == true });
            }
        }
        Err(gone(ToolError::new(sidecar::STOPPED)))
    }

    /// Wait for a worker slot and make the kernel's worker ready.
    async fn restore(&self, kernel: &Kernel) -> Result<(), ToolError> {
        let has_slot = locked(&kernel.state).slot.is_some();
        let slot = if has_slot {
            None
        } else {
            // Nested tool calls never need a slot, so a waiting cell only waits on other cells.
            Some(self.0.workers.clone().acquire_owned().await.map_err(|e| ToolError(e.to_string()))?)
        };
        let generation = self.0.host.generation()?;
        let copy_key = {
            let mut state = locked(&kernel.state);
            if state.generation.is_some_and(|g| g != generation) {
                drop(state);
                locked(&self.0.registry).forget(&kernel.id);
                return Err(ToolError(format!(
                    "{}; kernel {} and its variables were lost",
                    sidecar::STOPPED,
                    kernel.id
                )));
            }
            state.generation = Some(generation);
            state.copy_key.take()
        };
        let mut message = json!({"op": "restore", "limits": limits()});
        if let Some(key) = &copy_key {
            message["copy"] = json!(key);
        }
        let reply = self.request(kernel, message).await.map_err(|f| ToolError(f.message))?;
        if let Some(key) = copy_key
            && reply["copy"] != true
        {
            let mut state = locked(&kernel.state);
            state.set_heap(HeapState::default());
            state.committed = state.heap();
            tracing::warn!(
                "launch copy for child {key} was lost or dropped before its first cell; starting with an empty kernel"
            );
        }
        if let Some(slot) = slot {
            locked(&kernel.state).slot = Some(slot);
        }
        Ok(())
    }

    async fn checkpoint(&self, kernel: &Kernel) -> Result<(), ToolError> {
        if !self.registered(kernel) || locked(&kernel.state).slot.is_none() {
            return Ok(());
        }
        let reply = self.request(kernel, json!({"op": "checkpoint"})).await.map_err(|f| ToolError(f.message))?;
        let version = reply["version"].as_u64().unwrap_or(0);
        let mut state = locked(&kernel.state);
        state.slot = None;
        state.version = version;
        state.committed = state.heap();
        Ok(())
    }

    /// One sidecar store operation that needs no kernel.
    async fn shared_request(&self, message: Value) -> Option<Value> {
        let generation = self.0.host.running_generation()?;
        let mut exchange = self.0.host.send(generation, message).ok()?;
        let receive = async {
            while let Some(reply) = exchange.messages.recv().await {
                if let Some(ok) = reply.get("ok") {
                    return Some(ok.clone());
                }
                if let Some(error) = reply["error"].as_str() {
                    tracing::warn!("shared store request failed: {error}");
                    return None;
                }
            }
            None
        };
        tokio::time::timeout(Duration::from_secs(2), receive).await.ok().flatten()
    }

    fn send_shared(&self, message: Value) {
        if let Some(generation) = self.0.host.running_generation() {
            let _ = self.0.host.send(generation, message);
        }
    }

    pub async fn shared_payload(&self, root: &str) -> Value {
        let found = self.shared_request(json!({"op": "shared_list", "root": root})).await;
        found.unwrap_or_else(|| json!({"root": root, "bytes": 0, "max_bytes": MAX_SHARED_BYTES, "entries": []}))
    }

    pub async fn shared_entries(&self, root: &str) -> Option<Vec<Value>> {
        let found = self.shared_request(json!({"op": "shared_list", "root": root})).await?;
        Some(found["entries"].as_array().cloned().unwrap_or_default())
    }

    pub async fn move_shared(&self, from: &str, to: &str) {
        if from == to {
            return;
        }
        {
            let mut registry = locked(&self.0.registry);
            if let Some(generation) = registry.store_gens.remove(from) {
                registry.store_gens.insert(to.to_owned(), generation);
            }
        }
        self.shared_request(json!({"op": "shared_move", "from": from, "to": to})).await;
    }

    fn drop_shared(&self, root: &str, sessions: &HashSet<String>) {
        {
            let mut registry = locked(&self.0.registry);
            registry.pending.retain(|(id, _)| !sessions.contains(id));
            registry.store_gens.remove(root);
        }
        self.send_shared(json!({"op": "shared_drop", "root": root}));
        let children: Vec<&String> = sessions.iter().collect();
        self.send_shared(json!({"op": "copy_drop", "children": children}));
    }

    pub fn drop_tree(&self, root: &str, sessions: &HashSet<String>) {
        self.drop_shared(root, sessions);
    }

    #[cfg(test)]
    pub(crate) fn set_pending_copy_bytes_limit(&self, bytes: usize) {
        locked(&self.0.registry).pending_copy_limit = Some(bytes);
    }

    #[cfg(test)]
    pub(crate) async fn pending_copy_stats(&self) -> Value {
        self.shared_request(json!({"op": "copy_stats"})).await.unwrap_or_else(|| json!({"entries": 0, "bytes": 0}))
    }

    /// Copy `parent_kernel`'s committed heap for `child` to load on its first cell. Never waits for the parent's
    /// cell lock, and only logs failure so a launch never fails because of it.
    pub async fn copy_to_child(&self, parent_kernel: &str, child: &str) {
        if let Err(error) = self.copy_to_child_inner(parent_kernel, child).await {
            tracing::warn!("copying kernel {parent_kernel} for child {child} failed: {error}");
        }
    }

    fn apply_dropped_copies(&self, dropped: &Value) {
        let Some(list) = dropped.as_array() else { return };
        let ids: HashSet<String> = list.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        if ids.is_empty() {
            return;
        }
        let kernels = {
            let mut registry = locked(&self.0.registry);
            registry.pending.retain(|(id, _)| {
                if ids.contains(id) {
                    tracing::warn!(
                        "launch copy for child {id} was dropped by the pending-copy bounds; it will start with an empty kernel"
                    );
                    false
                } else {
                    true
                }
            });
            registry.items.clone()
        };
        for kernel in kernels {
            let mut state = locked(&kernel.state);
            if state.copy_key.as_ref().is_some_and(|key| ids.contains(key)) {
                let key = state.copy_key.take().unwrap_or_default();
                state.set_heap(HeapState::default());
                state.committed = state.heap();
                tracing::warn!(
                    "launch copy for child {key} was dropped by the pending-copy bounds; it will start with an empty kernel"
                );
            }
        }
    }

    async fn copy_to_child_inner(&self, parent_kernel: &str, child: &str) -> Result<(), ToolError> {
        let Some(kernel) = locked(&self.0.registry).find(parent_kernel) else { return Ok(()) };
        if locked(&kernel.state).generation.is_none() {
            return Ok(());
        }
        let max_bytes = locked(&self.0.registry).pending_copy_limit.unwrap_or(MAX_PENDING_COPY_BYTES);
        for attempt in 0..=5 {
            let Ok(reply) = self
                .request(&kernel, json!({"op": "copy", "child": child, "max_bytes": max_bytes}))
                .await
            else {
                return Ok(());
            };
            let Some(version) = reply["version"].as_u64() else {
                self.apply_dropped_copies(&reply["dropped"]);
                return Ok(());
            };
            if reply["dropped"].as_array().is_some_and(|dropped| dropped.iter().any(|id| id.as_str() == Some(child))) {
                self.apply_dropped_copies(&reply["dropped"]);
                tracing::warn!(
                    "launch copy for child {child} was dropped by the pending-copy bounds; it will start with an empty kernel"
                );
                return Ok(());
            }
            self.apply_dropped_copies(&reply["dropped"]);
            let heap = locked(&kernel.state).committed.clone();
            if heap.version != version {
                if attempt < 5 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    continue;
                }
                {
                    let mut registry = locked(&self.0.registry);
                    registry.pending.retain(|(id, _)| id != child);
                }
                self.send_shared(json!({"op": "copy_drop", "children": [child]}));
                tracing::warn!(
                    "copying kernel {parent_kernel} for child {child} failed: checkpoint version stayed mismatched; child will start empty"
                );
                return Ok(());
            }
            let mut registry = locked(&self.0.registry);
            registry.pending.retain(|(id, _)| id != child);
            registry.pending.push_back((child.to_owned(), PendingCopy { heap }));
            return Ok(());
        }
        Ok(())
    }

    pub async fn delete(&self, kernel_id: &str) -> Result<(), ToolError> {
        let kernel = self.get(kernel_id)?;
        let _guard =
            kernel.lock.clone().try_lock_owned().map_err(|_| ToolError(format!("kernel {kernel_id} is busy")))?;
        self.retire(&kernel).await;
        Ok(())
    }

    pub fn owned_by_tree(&self, root: &str, sessions: &HashSet<String>) -> Vec<Arc<Kernel>> {
        let registry = locked(&self.0.registry);
        let main = registry.main.get(root);
        registry.items.iter().filter(|k| sessions.contains(&k.created_by) || main == Some(&k.id)).cloned().collect()
    }

    /// Detach idle owned kernels immediately; their workers are cleaned up in the background.
    pub fn release_tree(&self, root: &str, sessions: &HashSet<String>) -> Result<Vec<String>, ToolError> {
        let owned = self.owned_by_tree(root, sessions);
        if owned.iter().any(|k| k.busy()) {
            return Err(ToolError::new("session tree has a busy kernel"));
        }
        self.drop_shared(root, sessions);
        Ok(owned
            .into_iter()
            .map(|kernel| {
                locked(&self.0.registry).forget(&kernel.id);
                let id = kernel.id.clone();
                self.close_later(kernel);
                id
            })
            .collect())
    }

    /// Stop running cells (their workspace tools included), close every worker and end the sidecar.
    pub async fn shutdown(&self) {
        self.0.stopped.store(true, Ordering::Release);
        for kernel in self.list() {
            if let Some(cancel) = locked(&kernel.state).cancel.clone() {
                cancel.cancel();
            }
            let _guard = kernel.lock.clone().lock_owned().await;
            self.retire(&kernel).await;
        }
        {
            let mut registry = locked(&self.0.registry);
            registry.main.clear();
            registry.pending.clear();
            registry.store_gens.clear();
        }
        self.0.closing.close();
        self.0.closing.wait().await;
        self.0.host.stop();
    }

    /// The `code` tool. Dropping the future interrupts the cell; its cleanup still runs.
    pub async fn run(&self, args: Value, run: Run) -> Result<ToolOutput, ToolError> {
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .filter(|c| !nx_base::compat::py_strip(c).is_empty())
            .ok_or_else(|| ToolError::new("code must be a non-empty string"))?
            .to_owned();
        let kid = match args.get("kernel_id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ToolError::new("kernel_id must be a non-empty string"))?,
            ),
        };
        let timeout = match args.get("timeout_s") {
            None => 300.0,
            Some(v) => v
                .as_f64()
                .filter(|t| *t > 0.0 && *t <= 600.0)
                .ok_or_else(|| ToolError::new("timeout_s must be greater than 0 and at most 600"))?,
        };
        if self.0.stopped.load(Ordering::Acquire) {
            return Err(ToolError::new("the daemon is shutting down"));
        }
        let kernel = self.select(&run.root, &run.caller, kid)?;
        let mut note = String::new();
        if kid.is_none()
            && let Some(gone) = locked(&self.0.registry).notices.remove(&run.root)
        {
            note = format!(
                "note: your previous kernel {gone} was reclaimed (idle, limit reached); its variables are gone. This \
                 is a fresh kernel.\n"
            );
        }
        if run.isolated && kernel.created_by != run.caller {
            return Err(ToolError::new(
                "a fork cannot borrow another session's kernel; omit kernel_id to use its private kernel",
            ));
        }
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let this = self.clone();
        // Its own task, so an abandoned call still stops its nested tools and reports the cell.
        let task = tokio::spawn(async move { this.execute(kernel, code, timeout, run, cancel).await });
        let result = task.await.map_err(|e| ToolError(format!("the code cell failed: {e}")))?;
        guard.disarm();
        match result {
            Ok(text) => Ok((note + &text).into()),
            Err(e) => Err(ToolError(note + &e.0)),
        }
    }

    async fn execute(
        &self,
        kernel: Arc<Kernel>,
        code: String,
        timeout: f64,
        run: Run,
        cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        let mut deadline = Instant::now() + Duration::from_secs_f64(timeout);
        let timed_out = |state: &str| {
            ToolError(format!(
                "kernel {} · cell timed out after {} s (including queue and tool calls); {state}",
                kernel.id,
                py::g(timeout)
            ))
        };
        // Queueing time is bounded too; a cancelled waiter never cancels the active cell.
        let _guard: OwnedMutexGuard<()> = tokio::select! {
            guard = kernel.lock.clone().lock_owned() => guard,
            () = tokio::time::sleep_until(deadline) => return Err(timed_out("queued cell did not run; kernel preserved")),
            () = cancel.cancelled() => return Err(ToolError::new(INTERRUPTED)),
        };
        if !self.registered(&kernel) {
            return Err(ToolError(self.missing(&kernel.id)));
        }
        kernel.touch();
        locked(&kernel.state).cancel = Some(cancel.clone());
        // Waiting for a free worker slot and spawning the worker are not the cell's time.
        let left = deadline.saturating_duration_since(Instant::now());
        let restored = tokio::select! {
            restored = self.restore(&kernel) => Some(restored),
            () = cancel.cancelled() => None,
        };
        deadline = Instant::now() + left;
        let discard = |reason: &str| (run.publish)("kernel.deleted", json!({"id": kernel.id, "reason": reason}));
        let result = match restored {
            None => {
                self.retire(&kernel).await;
                discard("cell cancelled; state discarded");
                Err(ToolError::new(INTERRUPTED))
            }
            Some(Err(e)) => {
                self.retire(&kernel).await;
                discard("kernel checkpoint failed; state discarded");
                Err(ToolError(format!("kernel state transfer failed; kernel discarded; do not replay tool calls: {e}")))
            }
            Some(Ok(())) => {
                let outcome = self.cell(&kernel, &code, &run, deadline, &cancel).await;
                match outcome {
                    Outcome::Stopped { timed } => {
                        self.retire(&kernel).await;
                        discard("cell cancelled; state discarded");
                        Err(if timed { timed_out("kernel discarded") } else { ToolError::new(INTERRUPTED) })
                    }
                    Outcome::Done(result) => match self.checkpoint(&kernel).await {
                        Ok(()) => result,
                        Err(e) => {
                            self.retire(&kernel).await;
                            discard("kernel checkpoint failed; state discarded");
                            Err(ToolError(format!(
                                "kernel state transfer failed; kernel discarded; do not replay tool calls: {e}"
                            )))
                        }
                    },
                }
            }
        };
        locked(&kernel.state).cancel = None;
        kernel.touch();
        result
    }

    /// Put `text` in the kernel's `outputs` dict. The caller holds the kernel lock and a restored worker.
    async fn store(&self, kernel: &Kernel, key: &str, text: &str) -> Result<StoredRef, Failed> {
        let text = py::head(text, MAX_STORED_ENTRY);
        let alias = format!("{}:last", key.split(':').next().unwrap_or(key));
        let (mut stored, mut aliases, init) = {
            let s = locked(&kernel.state);
            (s.stored.clone(), s.aliases.clone(), !s.has_outputs)
        };
        stored.retain(|(name, _)| name != key);
        stored.push((key.to_owned(), py::len(text)));
        let mut removed = Vec::new();
        while stored.iter().map(|s| s.1).sum::<usize>() > MAX_STORED_TOTAL && stored.len() > 1 {
            removed.push(stored.remove(0).0);
        }
        let dead: Vec<String> =
            aliases.iter().filter(|(_, target)| removed.contains(target)).map(|a| a.0.clone()).collect();
        aliases.retain(|(name, target)| !removed.contains(target) && *name != alias);
        removed.extend(dead);
        aliases.push((alias.clone(), key.to_owned()));
        self.request(
            kernel,
            json!({"op": "store", "init": init, "remove": removed, "key": key, "alias": alias, "text": text}),
        )
        .await?;
        let mut s = locked(&kernel.state);
        (s.stored, s.aliases, s.has_outputs) = (stored, aliases, true);
        let expr = format!("outputs[{}]", py::repr_str(key)).replace('\'', "\"");
        Ok(StoredRef { key: key.to_owned(), expr, chars: py::len(text) })
    }

    /// Keep `text` as `outputs[key]` in the session's own kernel (created lazily), or `None` when that is not
    /// possible: the kernel stays busy for more than two seconds, or anything fails.
    pub async fn store_output(&self, root: &str, key: &str, text: &str, caller: Option<&str>) -> Option<StoredRef> {
        let kernel = self.select(root, caller.unwrap_or(root), None).ok()?;
        let _guard = tokio::time::timeout(STORE_WAIT, kernel.lock.clone().lock_owned()).await.ok()?;
        if !self.registered(&kernel) {
            return None;
        }
        if self.restore(&kernel).await.is_err() {
            self.retire(&kernel).await;
            return None;
        }
        match self.store(&kernel, key, text).await {
            Ok(reference) => {
                if self.checkpoint(&kernel).await.is_err() {
                    self.retire(&kernel).await;
                    return None;
                }
                kernel.touch();
                Some(reference)
            }
            Err(failed) => {
                if failed.dead || fatal(&failed.message) || self.checkpoint(&kernel).await.is_err() {
                    self.retire(&kernel).await;
                }
                None
            }
        }
    }

    /// After a failed cell, keep its completed calls' outputs in `last_outputs` instead of losing them.
    async fn keep_outputs(&self, kernel: &Kernel, calls: &[Record], parsed: &HashSet<String>) -> String {
        let mut kept = vec![Value::Null; calls.len() + 1];
        let mut indices: Vec<usize> = Vec::new();
        let mut size = 0;
        let stdout = locked(&kernel.state).kept_stdout_chars;
        for record in calls {
            let output = record.cell_value(parsed);
            let length = output.as_str().map_or_else(|| py::len(&py::repr(&output)), py::len);
            let empty = match &output {
                Value::String(s) => s.is_empty(),
                Value::Object(o) => o.is_empty(),
                Value::Array(a) => a.is_empty(),
                Value::Null => true,
                Value::Bool(b) => !b,
                Value::Number(n) => n.as_f64() == Some(0.0),
            };
            if record.error.is_some() || empty || size + length + stdout > MAX_KEPT_CHARS {
                continue;
            }
            indices.push(record.index);
            kept[record.index] = output;
            size += length;
        }
        let Some(&first) = indices.first() else { return String::new() };
        let field = if kept[first].is_object() { "['output']" } else { "" };
        if self.request(kernel, json!({"op": "set", "name": "last_outputs", "value": kept})).await.is_err() {
            return String::new();
        }
        {
            let mut s = locked(&kernel.state);
            if !s.names.iter().any(|n| n == "last_outputs") {
                s.names.push("last_outputs".into());
            }
            s.kept_outputs_chars = size;
        }
        let list = indices.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        format!(
            "\nOutputs of the calls that completed are kept in last_outputs[N] (N = {list}, numbered below); for \
             example, print(last_outputs[{first}]{field}[:2000]). Print what you need instead of re-running those \
             calls. Wrap a call that may fail in try/except RuntimeError."
        )
    }

    async fn cell(
        &self,
        kernel: &Kernel,
        code: &str,
        run: &Run,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Outcome {
        let number = {
            let mut s = locked(&kernel.state);
            s.counter += 1;
            s.users.insert(run.caller.clone());
            s.counter
        };
        let started = nx_base::time::now();
        let mut available: Vec<(String, Arc<dyn Tool>)> =
            run.tools.iter().filter(|t| t.spec().name != "code").map(|t| (t.spec().name.clone(), t.clone())).collect();
        let mut parsed = HashSet::new();
        for tool in &run.kernel_tools {
            let name = tool.spec().name.clone();
            if !available.iter().any(|a| a.0 == name) {
                parsed.insert(name.clone());
                available.push((name, tool.clone()));
            }
        }
        let names: Vec<&str> = available.iter().map(|a| a.0.as_str()).collect();
        let shared = Arc::new(Calls {
            records: Mutex::default(),
            publish: run.publish.clone(),
            parsed,
            nonce: nx_base::ids::new_id("gather"),
        });
        let mut printed = Printed::default();
        let mut tasks = JoinSet::new();
        let (mut gathered, mut failures) = (0i64, 0i64);
        let mut abort_reason = INTERRUPTED;
        let mut value: Option<String> = None;
        let mut error: Option<String> = None;
        let mut stopped = None;
        let mut dead = false;

        let generation = locked(&kernel.state).generation;
        let lost_possible = run.tree_created < self.0.started
            || generation.is_some_and(|generation| {
                let mut registry = locked(&self.0.registry);
                *registry.store_gens.entry(run.tree.clone()).or_insert(generation) != generation
            });
        let message = json!({"op": "feed", "kernel": kernel.id, "code": code, "names": names,
            "root": run.tree, "caller": run.caller, "lost_possible": lost_possible});
        let exchange =
            generation.ok_or_else(|| ToolError::new(sidecar::STOPPED)).and_then(|g| self.0.host.send(g, message));
        match exchange {
            Err(e) => (error, dead) = (Some(e.0), true),
            Ok(mut exchange) => loop {
                let reply = tokio::select! {
                    reply = exchange.messages.recv() => reply,
                    () = tokio::time::sleep_until(deadline) => { stopped = Some(true); break }
                    () = cancel.cancelled() => { stopped = Some(false); break }
                };
                let Some(reply) = reply else {
                    (error, dead) = (Some(sidecar::STOPPED.to_owned()), true);
                    break;
                };
                if let Some(text) = reply["print"].as_str() {
                    printed.capture(text);
                } else if let Some(call) = reply["call"].as_u64() {
                    let name = reply["name"].as_str().unwrap_or_default().to_owned();
                    let input = exchange.input.clone();
                    let answer = move |result: Result<Value, String>| {
                        let _ = input.send(match result {
                            Ok(value) => json!({"reply": call, "value": value}),
                            Err(text) => json!({"reply": call, "raise": text}),
                        });
                    };
                    match name.as_str() {
                        "_nexus_gather_begin" => {
                            gathered += reply["args"][0].as_i64().unwrap_or(0);
                            answer(Ok(Value::Null));
                        }
                        "_nexus_gather_failure" => {
                            let text = reply["args"][0].as_str().unwrap_or_default();
                            match shared.gather_failure(text) {
                                Some(message) => {
                                    failures += 1;
                                    answer(Ok(json!(format!("[error] {message}"))));
                                }
                                None => answer(Err(text.to_owned())),
                            }
                        }
                        _ => {
                            let mut records = locked(&shared.records);
                            if records.len() >= MAX_CALLS {
                                answer(Err(format!("nested call limit ({MAX_CALLS}) reached")));
                                continue;
                            }
                            let index = records.len() + 1;
                            let arguments = reply["kwargs"].clone();
                            records.push(Record {
                                kernel_id: kernel.id.clone(),
                                cell: number,
                                index,
                                parent: run.ctx.call_id.clone(),
                                tool: name.clone(),
                                arguments: arguments.clone(),
                                output: String::new(),
                                error: None,
                                shell: None,
                                published: false,
                            });
                            drop(records);
                            let tool = available.iter().find(|a| a.0 == name).map(|a| a.1.clone());
                            let id =
                                run.ctx.call_id.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| kernel.id.clone());
                            let call = ToolCall {
                                id: format!("{id}:{number}:{index}"),
                                name: name.clone(),
                                arguments: py_json(&arguments),
                                ..ToolCall::default()
                            };
                            let mut nested = ToolContext::new(run.ctx.workspace.clone());
                            nested.call_id = Some(call.id.clone());
                            nested.file_lock = run.ctx.file_lock.clone();
                            nested.model_visible = false;
                            nested.cwd_changed = run.ctx.cwd_changed;
                            let execute = run.ctx.execute.clone();
                            let approve = run.approve.clone();
                            let shared = shared.clone();
                            tasks.spawn(async move {
                                let result = match (tool, execute) {
                                    (None, _) => Err(ToolError(format!(
                                        "tool {} is unavailable to the calling agent",
                                        py::repr_str(&name)
                                    ))),
                                    (Some(_), Some(execute)) => execute(call, arguments, nested).await,
                                    (Some(tool), None) => match approve(call, arguments.clone()).await {
                                        Ok(true) => tool.run(arguments, nested).await,
                                        Ok(false) => Err(ToolError::new("the user declined this tool call")),
                                        Err(e) => Err(e),
                                    },
                                };
                                answer(shared.finish(index, result));
                            });
                        }
                    }
                } else if let Some(ok) = reply.get("ok") {
                    if let Some(failed) = ok["failed"].as_str() {
                        abort_reason = "cancelled when the cell stopped at an uncaught error";
                        dead = ok["crashed"] == true;
                        error = Some(failed.to_owned());
                    } else {
                        value = ok["value"].as_str().map(str::to_owned);
                    }
                    break;
                } else if let Some(text) = reply["error"].as_str() {
                    abort_reason = "cancelled when the cell stopped at an uncaught error";
                    dead = reply["crashed"] == true;
                    error = Some(text.to_owned());
                    break;
                }
            },
        }
        if stopped.is_some() {
            error = Some(INTERRUPTED.into());
        }
        // Stop nested calls Monty left running. A cancelled cell must not keep changing the workspace.
        tasks.shutdown().await;
        shared.abandon(abort_reason);
        if stopped.is_none()
            && let Some(text) = error.as_mut()
            && (dead || fatal(text))
        {
            self.retire(kernel).await;
            // The calls the cell made have had their effects, as when a state transfer fails.
            let lost = text.contains(crate::sidecar::STOPPED);
            text.push_str(if lost { "; kernel discarded; do not replay tool calls" } else { "; kernel discarded" });
            (run.publish)("kernel.deleted", json!({"id": kernel.id, "reason": text}));
        }
        let mut stdout = printed.clipped();
        let value_text = value.map(|v| clip(&v, nx_types::MAX_OUTPUT_CHARS));
        let duration = nx_base::time::now() - started;
        let calls = locked(&shared.records).clone();
        let cell = |stdout: &str| {
            json!({"number": number, "session_id": run.caller, "call_id": run.ctx.call_id, "code": code,
                "started": started, "calls": calls.iter().map(Record::json).collect::<Vec<_>>(),
                "duration_s": duration, "error": error, "stdout": stdout, "value": value_text})
        };
        let announce = |cell: Value| {
            let mut event = Map::new();
            event.insert("kernel_id".into(), json!(kernel.id));
            if let Value::Object(map) = &cell {
                event.extend(map.clone());
            }
            {
                let mut s = locked(&kernel.state);
                s.cells.push_back(cell);
                while s.cells.len() > MAX_CELLS {
                    s.cells.pop_front();
                }
            }
            (run.publish)("code.cell", Value::Object(event));
        };
        if let Some(timed) = stopped {
            announce(cell(&stdout));
            return Outcome::Stopped { timed };
        }
        let mut note = String::new();
        if error.is_some() && self.registered(kernel) {
            note = self.keep_outputs(kernel, &calls, &shared.parsed).await;
        }
        let large = printed.size > STDOUT_CLIP;
        // One lock at a time: the registry is taken before a kernel's state elsewhere.
        let kept_outputs = locked(&kernel.state).kept_outputs_chars;
        let registered = self.registered(kernel);
        if large && !printed.over_budget() && registered && printed.size + kept_outputs <= MAX_KEPT_CHARS {
            let full = printed.text.clone();
            if self.request(kernel, json!({"op": "set", "name": "last_stdout", "value": full})).await.is_ok() {
                {
                    let mut s = locked(&kernel.state);
                    if !s.names.iter().any(|n| n == "last_stdout") {
                        s.names.push("last_stdout".into());
                    }
                    s.kept_stdout_chars = py::len(&full);
                }
                if let Ok(reference) = self.store(kernel, &format!("code:In[{number}]"), &full).await {
                    stdout.push_str(&format!(
                        "\n[stdout {} → {} chars; full text in {} and last_stdout]",
                        py::commas(printed.size),
                        py::commas(STDOUT_CLIP),
                        reference.expr
                    ));
                }
            }
        } else if large && !printed.over_budget() {
            stdout
                .push_str("\nFull stdout was not kept: the retention budget was exceeded or the kernel was discarded.");
        }
        if printed.large || large {
            stdout.push_str("\nHint: print excerpts or use re or splitlines() to filter large results.");
        }
        announce(cell(&stdout));
        let error = error.clone().map(|e| e + &note);
        if self.registered(kernel) {
            let previous = locked(&kernel.state).names.clone();
            if let Ok(found) = self.request(kernel, json!({"op": "variables", "code": code, "names": previous})).await
                && found["variables"].is_array()
            {
                let mut s = locked(&kernel.state);
                s.names = found["names"]
                    .as_array()
                    .map(|n| n.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                s.variables = found["variables"].clone();
            }
        }
        let mut lines =
            vec![format!("kernel {} · In [{number}] · {duration:.2} s · {} calls", kernel.id, calls.len()), stdout];
        if let Some(value) = &value_text {
            lines.push(format!("Out [{number}]: {value}"));
        }
        if let Some(error) = &error {
            lines.push(error.clone());
        }
        for record in &calls {
            let outcome = record.error.as_ref().map_or_else(|| "ok".into(), |e| format!("error: {e}"));
            lines.push(format!(
                "{}. {} {} · {outcome} · {} chars",
                record.index,
                record.tool,
                clip(&py::repr(&record.arguments), 300),
                py::len(&record.output)
            ));
        }
        if failures > 0 {
            lines.push(format!("{failures} of {gathered} gathered calls failed"));
        }
        lines.retain(|l| !l.is_empty());
        let result = clip(&lines.join("\n"), RESULT_CLIP);
        Outcome::Done(if error.is_some() { Err(ToolError(result)) } else { Ok(result) })
    }
}

fn py_json(value: &Value) -> String {
    nx_base::json::py_dumps(value, &nx_base::json::PyOptions::default())
}

enum Outcome {
    Done(Result<String, ToolError>),
    Stopped { timed: bool },
}

#[derive(Default)]
struct Printed {
    text: String,
    retained: usize,
    size: usize,
    over: bool,
    large: bool,
    tail: String,
}

impl Printed {
    fn capture(&mut self, text: &str) {
        let count = py::len(text);
        self.large |= count > 10_000;
        self.tail.push_str(text);
        self.tail = py::tail(&self.tail, 10_000).to_owned();
        self.size += count;
        let room = MAX_KEPT_CHARS.saturating_sub(self.retained);
        if room > 0 {
            self.text.push_str(py::head(text, room));
            self.retained += room.min(count);
        }
        self.over |= count > room;
    }
    fn over_budget(&self) -> bool {
        self.over
    }
    fn clipped(&self) -> String {
        if !self.over {
            return clip(&self.text, STDOUT_CLIP);
        }
        format!(
            "{}\n[… clipped {} stdout characters; full stdout exceeded the retention budget …]\n{}",
            py::head(&self.text, STDOUT_CLIP / 2),
            self.size - STDOUT_CLIP,
            py::tail(&self.tail, STDOUT_CLIP / 2)
        )
    }
}

#[derive(Clone)]
struct Record {
    kernel_id: String,
    cell: u64,
    index: usize,
    parent: Option<String>,
    tool: String,
    arguments: Value,
    output: String,
    error: Option<String>,
    shell: Option<Value>,
    published: bool,
}

impl Record {
    fn json(&self) -> Value {
        let mut data = json!({"kernel_id": self.kernel_id, "cell": self.cell, "index": self.index,
            "parent_call_id": self.parent, "tool": self.tool, "arguments": self.arguments,
            "output": self.output, "error": self.error});
        if let Some(shell) = &self.shell {
            data["shell"] = shell.clone();
        }
        data
    }

    /// What the cell receives for this call.
    fn cell_value(&self, parsed: &HashSet<String>) -> Value {
        if let Some(Value::Object(shell)) = &self.shell
            && shell.get("capture") == Some(&Value::Bool(true))
        {
            let mut value = shell.clone();
            value.insert("output".into(), json!(self.output));
            return Value::Object(value);
        }
        if parsed.contains(&self.tool)
            && let Ok(value) = serde_json::from_str(&self.output)
        {
            return value;
        }
        json!(self.output)
    }
}

/// The nested calls of one cell. Each publishes exactly once.
struct Calls {
    records: Mutex<Vec<Record>>,
    publish: Publish,
    parsed: HashSet<String>,
    nonce: String,
}

impl Calls {
    fn close(&self, record: &mut Record) {
        if !record.published {
            record.published = true;
            (self.publish)("code.call", record.json());
        }
    }

    fn finish(&self, index: usize, result: Result<ToolOutput, ToolError>) -> Result<Value, String> {
        let mut records = locked(&self.records);
        let Some(record) = records.get_mut(index - 1) else { return Err("no active cell".into()) };
        let answer = match result {
            Ok(output) => {
                record.output = output.text;
                record.shell = output.shell;
                Ok(record.cell_value(&self.parsed))
            }
            Err(e) => {
                let error = format!("ToolError: {e}");
                let text = format!("[nexus-tool-error:{}:{index}] {}: {error}", self.nonce, record.tool);
                record.error = Some(error);
                Err(text)
            }
        };
        self.close(record);
        answer
    }

    fn abandon(&self, reason: &str) {
        for record in locked(&self.records).iter_mut().filter(|r| !r.published) {
            if record.output.is_empty() && record.error.is_none() && record.shell.is_none() {
                record.error = Some(reason.to_owned());
            }
            self.close(record);
        }
    }

    /// The message of a failed gathered call, when `text` really is one of this cell's.
    fn gather_failure(&self, text: &str) -> Option<String> {
        let rest = text.strip_prefix(&format!("[nexus-tool-error:{}:", self.nonce))?;
        let (number, message) = rest.split_once("] ")?;
        let records = locked(&self.records);
        let record = records.get(number.parse::<usize>().ok()?.checked_sub(1)?)?;
        let expected = format!("{}: {}", record.tool, record.error.as_deref()?);
        (number == record.index.to_string() && message == expected).then(|| message.to_owned())
    }
}
