//! Git worktrees through subprocesses, with argument arrays (never a shell).
//!
//! The daemon calls these while holding one worktree lock, so a create and a delete cannot interleave. Every
//! path is resolved and checked against Git's own `worktree list --porcelain` metadata: a requested path is
//! never trusted to be a worktree, and removal never deletes anything Git does not list.
//!
//! `git worktree remove` is called without `--force`, so Git itself also refuses a dirty or locked worktree. The
//! exception is a worktree with submodules, which Git only removes forced, after `worktree_submodules` has checked
//! it. Branches are never deleted.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use crate::error::GitError;
use crate::proc::{self, Limits, ProcError};
use crate::sys;
use crate::worktree_submodules;

pub const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// `git.changed` published when a background refresh found a new value.
pub const STATUS_SOURCE: &str = "worktree_status";
const STDOUT_LIMIT: usize = 16 * 1024 * 1024;
const STDERR_LIMIT: usize = 64 * 1024;

type Result<T> = std::result::Result<T, GitError>;

fn spawn_error(error: ProcError, name: &str, timeout: Duration) -> GitError {
    match error {
        ProcError::Spawn(e) => GitError::new(format!("git is not available: {e}")),
        ProcError::Timeout => GitError::new(format!("git {name} timed out after {} s", timeout.as_secs())),
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub clipped_out: bool,
    pub clipped_err: bool,
}

/// Run git with bounded streams without failing on a nonzero exit.
pub(crate) async fn run_git(args: &[OsString], cwd: &Path, timeout: Duration, input: Option<&[u8]>) -> Result<Output> {
    let limits = Limits { timeout, stderr: STDERR_LIMIT, kill_on_stderr: true, new_session: true };
    let mut out = Vec::new();
    let mut clipped = false;
    let done = proc::run(proc::git_command(args, cwd), input, limits, |chunk| {
        let room = STDOUT_LIMIT - out.len();
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
        clipped = chunk.len() > room;
        !clipped
    })
    .await
    .map_err(|e| spawn_error(e, &args[0].to_string_lossy(), timeout))?;
    Ok(Output {
        code: done.code,
        stdout: lossy(&out),
        stderr: lossy(&done.stderr),
        clipped_out: clipped,
        clipped_err: done.stderr_over,
    })
}

pub(crate) async fn git_timeout(args: &[&str], cwd: &Path, timeout: Duration) -> Result<String> {
    let args = proc::os_args(args);
    let name = args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
    let out = run_git(&args, cwd, timeout, None).await?;
    for (over, label, limit) in [(out.clipped_out, "stdout", STDOUT_LIMIT), (out.clipped_err, "stderr", STDERR_LIMIT)] {
        if over {
            return Err(GitError::new(format!("git {name} {label} exceeded {limit} bytes")));
        }
    }
    if out.code != 0 {
        let strip = |text: &str| nx_base::compat::py_strip(text).to_string();
        let message = Some(strip(&out.stderr))
            .filter(|m| !m.is_empty())
            .or_else(|| Some(strip(&out.stdout)).filter(|m| !m.is_empty()))
            .unwrap_or_else(|| "no output".into());
        return Err(GitError::new(format!("git {name} failed: {message}")));
    }
    Ok(out.stdout)
}

pub async fn git(args: &[&str], cwd: &Path) -> Result<String> {
    git_timeout(args, cwd, GIT_TIMEOUT).await
}

/// `(succeeded, stripped stdout)`.
pub async fn git_ok(args: &[&str], cwd: &Path) -> Result<(bool, String)> {
    let args = proc::os_args(args);
    let mut out = Vec::new();
    let limits = Limits::default();
    let done = proc::run(proc::git_command(&args, cwd), None, limits, |chunk| {
        out.extend_from_slice(chunk);
        true
    })
    .await
    .map_err(|e| spawn_error(e, &args.first().map(|a| a.to_string_lossy()).unwrap_or_default(), GIT_TIMEOUT))?;
    Ok((done.code == 0, nx_base::compat::py_strip(&lossy(&out)).to_string()))
}

/// One record of `worktree list --porcelain`.
pub type Entry = HashMap<String, String>;

fn parse_porcelain(text: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut current = Entry::new();
    for line in text.split('\0').chain([""]) {
        if line.is_empty() {
            if !current.is_empty() {
                entries.push(std::mem::take(&mut current));
            }
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        current.insert(key.into(), value.into());
    }
    entries
}

pub(crate) fn entry_path(entry: &Entry) -> PathBuf {
    PathBuf::from(entry.get("worktree").map_or("", String::as_str))
}

pub async fn raw_entries(directory: &Path) -> Result<Vec<Entry>> {
    let shown = directory.display();
    let out = git(&["worktree", "list", "--porcelain", "-z"], directory)
        .await
        .map_err(|e| GitError::new(format!("{shown} is not inside a Git repository ({e})")))?;
    let entries = parse_porcelain(&out);
    if entries.is_empty() || entries.iter().any(|e| !e.contains_key("worktree")) {
        return Err(GitError::new(format!("{shown} is not inside a Git repository")));
    }
    Ok(entries)
}

/// The main checkout: Git lists it first, whatever worktree the query ran in.
pub fn main_root(entries: &[Entry]) -> Result<PathBuf> {
    entries
        .first()
        .and_then(|e| e.get("worktree"))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| GitError::new("Git did not report a main worktree"))
}

/// Absolute target path; relative paths resolve against the main checkout.
pub fn resolve_target(repo_main: &Path, path: &str) -> Result<PathBuf> {
    if nx_base::compat::py_strip(path).is_empty() {
        return Err(GitError::new("path must be a non-empty string"));
    }
    let candidate = nx_base::paths::expand_user(path);
    Ok(sys::realpath(repo_main.join(candidate)))
}

/// `(dirty, number of changes)`; `dirty` is `None` when unknown.
pub type Status = (Option<bool>, u64);

/// Read now, without the cache.
pub async fn status(path: &Path) -> Status {
    if !path.is_dir() {
        return (None, 0);
    }
    let folder = path.to_string_lossy();
    // `--ignore-submodules=none`: no `ignore` setting may hide changes inside a submodule.
    let args = ["-C", &folder, "status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=none"];
    let Ok(out) = git(&args, path).await else {
        return (None, 0);
    };
    let changes = out.lines().filter(|line| !nx_base::compat::py_strip(line).is_empty()).count() as u64;
    (Some(changes > 0), changes)
}

#[derive(Clone, Debug, Default)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub main: bool,
    pub dirty: Option<bool>,
    pub changes: u64,
}

impl Worktree {
    pub fn json(&self) -> Value {
        json!({
            "path": self.path.to_string_lossy(),
            "head": self.head,
            "branch": self.branch,
            "bare": self.bare,
            "detached": self.detached,
            "locked": self.locked,
            "prunable": self.prunable,
            "main": self.main,
            "exists": self.path.exists(),
            "dirty": self.dirty,
            "changes": self.changes,
        })
    }
}

pub(crate) fn branch_of(entry: &Entry) -> Option<String> {
    let branch = entry.get("branch")?;
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    (!branch.is_empty()).then(|| branch.to_string())
}

/// Git's worktree list without status: paths, branches, heads and main.
async fn entries(directory: &Path) -> Result<(PathBuf, Vec<Worktree>)> {
    let raw = raw_entries(directory).await?;
    let main = main_root(&raw)?;
    let flag =
        |entry: &Entry, key: &str| entry.get(key).map(|v| if v.is_empty() { key.to_string() } else { v.clone() });
    let worktrees = raw
        .iter()
        .enumerate()
        .map(|(index, item)| Worktree {
            path: entry_path(item),
            head: item.get("HEAD").cloned(),
            branch: branch_of(item),
            bare: item.contains_key("bare"),
            detached: item.contains_key("detached"),
            locked: flag(item, "locked"),
            prunable: flag(item, "prunable"),
            main: index == 0,
            ..Worktree::default()
        })
        .collect();
    Ok((main, worktrees))
}

// Status cache: a listing serves each worktree's last known status at once (up to STATUS_MAX_AGE old) and
// refreshes it in the background. A worktree never read, invalidated (a watch event or one of Nexus's own Git
// actions) or older than that is waited for at most STATUS_WAIT, then served as last known (or null). When a
// refresh then finds a value a caller was not given, the caller's `notify` runs once. Nothing refreshes without
// a listing. Deletion, integration, worktree offers and listings an agent reads (`fresh`) never read this cache.
const STATUS_MAX_AGE: Duration = Duration::from_secs(60);
const STATUS_REFRESH: Duration = Duration::from_secs(2);
const STATUS_WAIT: Duration = Duration::from_millis(300);
static SEMAPHORE: Semaphore = Semaphore::const_new(4);

/// `(scope, callback)`: one callback per scope and batch of refreshes.
pub type Notify = (String, Arc<dyn Fn() + Send + Sync>);
type Callbacks = HashMap<String, Arc<dyn Fn() + Send + Sync>>;

#[derive(Default)]
struct Cache {
    /// Read time (`None` once invalidated) and status.
    cache: HashMap<PathBuf, (Option<Instant>, Status)>,
    inflight: HashMap<PathBuf, (u64, watch::Receiver<Option<Status>>)>,
    generation: HashMap<PathBuf, u64>,
    /// Given out before a refresh ended.
    served: HashMap<PathBuf, (Status, Callbacks)>,
    changed: Callbacks,
    next: u64,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

fn cache() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

async fn limited_status(path: &Path) -> Status {
    // The semaphore is never closed.
    let _permit = SEMAPHORE.acquire().await.ok();
    status(path).await
}

fn status_task(cache: &mut Cache, path: PathBuf) -> watch::Receiver<Option<Status>> {
    let key = sys::realpath(&path);
    if let Some((_, receive)) = cache.inflight.get(&key)
        && receive.borrow().is_none()
        && receive.has_changed().is_ok()
    {
        return receive.clone();
    }
    let generation = cache.generation.get(&key).copied().unwrap_or(0);
    cache.next += 1;
    let id = cache.next;
    let (send, receive) = watch::channel(None);
    cache.inflight.insert(key.clone(), (id, receive.clone()));
    tokio::spawn(async move {
        let result = limited_status(&path).await;
        let callbacks: Vec<_> = {
            let mut cache = self::cache();
            if cache.generation.get(&key).copied().unwrap_or(0) == generation {
                cache.cache.insert(key.clone(), (Some(Instant::now()), result));
                if let Some((served, callbacks)) = cache.served.remove(&key)
                    && served != result
                {
                    cache.changed.extend(callbacks);
                }
            }
            if cache.inflight.get(&key).is_some_and(|(current, _)| *current == id) {
                cache.inflight.remove(&key);
            }
            // One notification for the whole batch.
            if cache.inflight.is_empty() {
                cache.changed.drain().map(|(_, callback)| callback).collect()
            } else {
                Vec::new()
            }
        };
        let _ = send.send(Some(result));
        for callback in callbacks {
            callback();
        }
    });
    receive
}

/// Drop cached status at or under each root (all worktrees when no root is given).
pub fn invalidate(roots: &[PathBuf]) {
    let prefixes: Vec<PathBuf> = roots.iter().filter(|r| !r.as_os_str().is_empty()).map(sys::realpath).collect();
    let matches = |key: &Path| prefixes.is_empty() || prefixes.iter().any(|p| key.starts_with(p));
    let mut cache = cache();
    let cached: Vec<PathBuf> = cache.cache.keys().filter(|k| matches(k)).cloned().collect();
    for key in cached {
        if let Some(entry) = cache.cache.get_mut(&key) {
            entry.0 = None; // kept: the last known value
        }
        *cache.generation.entry(key).or_default() += 1;
    }
    let running: Vec<PathBuf> = cache.inflight.keys().filter(|k| matches(k)).cloned().collect();
    for key in running {
        cache.inflight.remove(&key);
        *cache.generation.entry(key).or_default() += 1;
    }
}

/// Invalidate from a bus event: file/git watches and Nexus's own worktree changes.
pub fn invalidate_event(kind: &str, data: &Value) {
    if data.get("source").and_then(Value::as_str) == Some(STATUS_SOURCE) {
        return; // our own announcement of a refreshed value; invalidating on it would loop
    }
    match kind {
        "worktree.created" | "worktree.deleted" | "worktree.integrated" => invalidate(&[]),
        "git.changed" | "files.changed" => {
            let roots: Vec<PathBuf> =
                ["workspace", "worktree"].iter().filter_map(|k| data.get(k)?.as_str()).map(PathBuf::from).collect();
            invalidate(&roots);
        }
        _ => {}
    }
}

/// Last known statuses, keyed by resolved path; see the cache above.
pub async fn cached_statuses(paths: &[PathBuf], notify: Option<&Notify>) -> HashMap<PathBuf, Status> {
    let mut out = HashMap::new();
    let mut waiting = Vec::new();
    let serve_last = |cache: &mut Cache, key: &PathBuf, out: &mut HashMap<PathBuf, Status>| {
        let last = cache.cache.get(key).map_or((None, 0), |e| e.1);
        out.insert(key.clone(), last);
        if let Some((scope, callback)) = notify {
            let served = cache.served.entry(key.clone()).or_insert_with(|| (last, Callbacks::new()));
            served.1.insert(scope.clone(), callback.clone());
        }
    };
    {
        let mut cache = cache();
        for path in paths {
            let key = sys::realpath(path);
            if !path.is_dir() {
                out.insert(key, (None, 0));
                continue;
            }
            let entry = cache.cache.get(&key).and_then(|(at, value)| at.map(|at| (at.elapsed(), *value)));
            match entry {
                Some((age, value)) if age < STATUS_MAX_AGE => {
                    if age >= STATUS_REFRESH {
                        status_task(&mut cache, path.clone());
                        serve_last(&mut cache, &key, &mut out);
                    } else {
                        out.insert(key, value);
                    }
                }
                _ => waiting.push((key, status_task(&mut cache, path.clone()))),
            }
        }
    }
    let deadline = tokio::time::Instant::now() + STATUS_WAIT;
    for (key, mut receive) in waiting {
        let done = tokio::time::timeout_at(deadline, receive.wait_for(Option::is_some)).await;
        match done {
            Ok(Ok(value)) => {
                out.insert(key, value.unwrap_or((None, 0)));
            }
            Ok(Err(_)) => {
                out.insert(key, (None, 0));
            }
            Err(_) => serve_last(&mut cache(), &key, &mut out),
        }
    }
    out
}

/// Every status read now, sharing no earlier read; only the concurrency limit is shared.
async fn fresh_statuses(paths: &[PathBuf]) -> HashMap<PathBuf, Status> {
    let mut set = tokio::task::JoinSet::new();
    for path in paths {
        let path = path.clone();
        set.spawn(async move { (sys::realpath(&path), limited_status(&path).await) });
    }
    set.join_all().await.into_iter().collect()
}

async fn with_status(directory: &Path, notify: Option<&Notify>, fresh: bool) -> Result<(PathBuf, Vec<Worktree>)> {
    let (main, mut worktrees) = entries(directory).await?;
    let paths: Vec<PathBuf> = worktrees.iter().filter(|w| !w.bare).map(|w| w.path.clone()).collect();
    let statuses = if fresh { fresh_statuses(&paths).await } else { cached_statuses(&paths, notify).await };
    for item in worktrees.iter_mut().filter(|w| !w.bare) {
        (item.dirty, item.changes) = statuses.get(&sys::realpath(&item.path)).copied().unwrap_or((None, 0));
    }
    Ok((main, worktrees))
}

/// Every registered worktree with branch, head and working-tree state.
pub async fn listing(directory: &Path, notify: Option<&Notify>, fresh: bool) -> Result<Value> {
    let (main, worktrees) = with_status(directory, notify, fresh).await?;
    let main = main.to_string_lossy();
    Ok(json!({"repository": main, "main": main,
              "worktrees": worktrees.iter().map(Worktree::json).collect::<Vec<_>>()}))
}

/// Repository, worktree and branch for an announcement; `None` outside Git.
pub async fn git_state(directory: &Path) -> Option<Value> {
    let entries = raw_entries(directory).await.ok()?;
    let main = main_root(&entries).ok()?;
    let top = git(&["rev-parse", "--show-toplevel"], directory).await.ok()?;
    let top = top.strip_suffix('\n').unwrap_or(&top);
    // A repository with no commit yet still has a path.
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"], directory).await.unwrap_or_default();
    let branch = nx_base::compat::py_strip(&branch);
    let branch = (!matches!(branch, "" | "HEAD")).then_some(branch);
    let main = main.to_string_lossy();
    Some(json!({"repository": main, "main": main, "worktree": top, "branch": branch}))
}

/// What the new-session worktree switch needs: whether it applies, the base commit and uncommitted changes.
pub async fn start_offer(directory: &Path) -> Result<Value> {
    let unavailable = json!({"available": false});
    let Some(state) = git_state(directory).await else { return Ok(unavailable) };
    let Ok(head) = git(&["rev-parse", "--short", "HEAD"], directory).await else { return Ok(unavailable) };
    let (dirty, changes) = status(Path::new(state["worktree"].as_str().unwrap_or(""))).await;
    Ok(json!({"available": true, "repository": state["repository"], "checkout": state["worktree"],
              "branch": state["branch"], "head": nx_base::compat::py_strip(&head),
              "dirty": dirty == Some(true), "changes": changes}))
}

pub(crate) async fn check_branch(repo_main: &Path, branch: &str) -> Result<()> {
    if sys::replaced(branch) || sys::replaced(repo_main) {
        return Err(GitError::new(sys::REPLACED));
    }
    let invalid = || GitError::new(format!("invalid branch name {}", nx_base::compat::py_repr(branch)));
    if branch.starts_with('-') || !git_ok(&["check-ref-format", "--branch", branch], repo_main).await?.0 {
        return Err(invalid());
    }
    Ok(())
}

async fn check_base(repo_main: &Path, base: &str) -> Result<()> {
    let repr = nx_base::compat::py_repr(base);
    if base.starts_with('-') {
        return Err(GitError::new(format!("invalid base {repr}")));
    }
    let commit = format!("{base}^{{commit}}");
    if !git_ok(&["rev-parse", "--verify", "--quiet", &commit], repo_main).await?.0 {
        return Err(GitError::new(format!("base {repr} is not a commit or branch in {}", repo_main.display())));
    }
    Ok(())
}

fn described(item: &Worktree, main: &Path, extra: &[(&str, bool)]) -> Value {
    let main = main.to_string_lossy();
    let mut out = json!({"path": item.path.to_string_lossy(), "branch": item.branch, "head": item.head,
                         "repository": main, "main": main, "session_directory": Value::Null});
    for (key, value) in extra {
        out[*key] = (*value).into();
    }
    out
}

/// Create or reuse a worktree; the session directory is not involved.
pub async fn create(directory: &Path, path: &str, branch: Option<&str>, base: Option<&str>) -> Result<Value> {
    let (main, worktrees) = entries(directory).await?;
    let target = resolve_target(&main, path)?;
    if sys::replaced(&main) || sys::replaced(path) || sys::replaced(&target) {
        return Err(GitError::new(sys::REPLACED));
    }
    let blank = |value: Option<&str>| value.is_some_and(|v| nx_base::compat::py_strip(v).is_empty());
    if blank(branch) {
        return Err(GitError::new("branch must be a non-empty string when given"));
    }
    if blank(base) {
        return Err(GitError::new("base must be a non-empty string when given"));
    }
    if base.is_some() && branch.is_none() {
        return Err(GitError::new("base requires branch: it selects where a new branch starts"));
    }
    let shown = target.display();
    if let Some(existing) = worktrees.iter().find(|w| sys::realpath(&w.path) == target) {
        if let Some(branch) = branch
            && existing.branch.as_deref() != Some(branch)
        {
            return Err(GitError::new(format!(
                "{shown} is already a worktree on branch {}, not {}",
                existing.branch.as_deref().unwrap_or("(detached)"),
                nx_base::compat::py_repr(branch)
            )));
        }
        if existing.prunable.is_some() {
            return Err(GitError::new(format!(
                "{shown} is registered but missing or prunable; repair or prune it first"
            )));
        }
        return Ok(described(existing, &main, &[("created", false), ("reused", true)]));
    }
    if target.exists() || target.is_symlink() {
        return Err(GitError::new(format!(
            "{shown} already exists and is not a registered worktree of {}; refusing to use or replace it",
            main.display()
        )));
    }
    if !target.parent().is_some_and(Path::is_dir) {
        return Err(GitError::new(format!("the parent directory of {shown} does not exist; create it first")));
    }
    let folder = target.to_string_lossy();
    let mut args = vec!["worktree", "add"];
    if let Some(branch) = branch {
        check_branch(&main, branch).await?;
        if let Some(base) = base {
            check_base(&main, base).await?;
        }
        let head = format!("refs/heads/{branch}");
        if git_ok(&["rev-parse", "--verify", "--quiet", &head], &main).await?.0 {
            if base.is_some() {
                return Err(GitError::new(format!(
                    "branch {} already exists; base applies only to a new branch",
                    nx_base::compat::py_repr(branch)
                )));
            }
            args.extend([&*folder, branch]);
        } else {
            args.extend(["-b", branch, &folder]);
            args.extend(base);
        }
    } else {
        args.push(&folder);
    }
    git(&args, &main).await?;
    invalidate(&[]);
    let (_, after) = with_status(&main, None, false).await?;
    let created = after.iter().find(|w| sys::realpath(&w.path) == target).ok_or_else(|| {
        GitError::new(format!("git reported success but {shown} is not a registered worktree of {}", main.display()))
    })?;
    Ok(described(created, &main, &[("created", true), ("reused", false)]))
}

/// Remove a registered, clean, non-main worktree. Never deletes a branch.
pub async fn remove(directory: &Path, path: &str) -> Result<Value> {
    let (main, worktrees) = entries(directory).await?;
    let target = resolve_target(&main, path)?;
    if sys::replaced(&main) || sys::replaced(path) || sys::replaced(&target) {
        return Err(GitError::new(sys::REPLACED));
    }
    let shown = target.display();
    let existing = worktrees
        .iter()
        .find(|w| sys::realpath(&w.path) == target)
        .ok_or_else(|| GitError::new(format!("{shown} is not a registered worktree of {}", main.display())))?;
    let refuse = |message: String| Err(GitError::new(message));
    if existing.main {
        return refuse(format!("refusing to delete the main checkout {shown}"));
    }
    if existing.bare {
        return refuse(format!("refusing to delete bare worktree {shown}"));
    }
    if let Some(locked) = &existing.locked {
        return refuse(format!("refusing to delete locked worktree {shown} ({locked})"));
    }
    if existing.prunable.is_some() {
        return refuse(format!("{shown} is already missing or prunable; run `git worktree prune` instead"));
    }
    match status(&existing.path).await {
        (None, _) => {
            return refuse(format!("refusing to delete worktree {shown}: working-tree status is unavailable"));
        }
        (Some(true), changes) => {
            return refuse(format!(
                "refusing to delete dirty worktree {shown} ({changes} uncommitted change(s)); commit, stash or \
                 remove them first"
            ));
        }
        _ => {}
    }
    let folder = target.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if worktree_submodules::check(&main, &target).await? {
        args.push("--force");
    }
    args.push(&folder);
    git(&args, &main).await?;
    invalidate(std::slice::from_ref(&target));
    Ok(described(existing, &main, &[]))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    async fn repository() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = sys::realpath(temp.path());
        git(&["init", "-q"], &root).await.unwrap();
        (temp, root)
    }

    async fn until(done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "the status refresh did not finish");
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn a_slow_status_is_waited_for_briefly_shared_and_announced_once() {
        let (_t, root) = repository().await;
        let announced = Arc::new(AtomicUsize::new(0));
        let count = announced.clone();
        let notify: Notify = (
            "s".into(),
            Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let read = async || cached_statuses(std::slice::from_ref(&root), Some(&notify)).await[&root];
        let age = |seconds| {
            cache().cache.get_mut(&root).unwrap().0 = Instant::now().checked_sub(Duration::from_secs(seconds));
        };
        let settled = || cache().inflight.is_empty();

        // Holding every permit stands for four slower reads: nothing else starts.
        let permits = SEMAPHORE.acquire_many(4).await.unwrap();
        assert_eq!(read().await, (None, 0));
        assert_eq!(read().await, (None, 0));
        assert_eq!((cache().inflight.len(), announced.load(Ordering::SeqCst)), (1, 0));
        drop(permits);
        until(|| announced.load(Ordering::SeqCst) == 1).await;
        assert_eq!(read().await, (Some(false), 0));

        std::fs::write(root.join("new"), "x").unwrap();
        invalidate(std::slice::from_ref(&root));
        let permits = SEMAPHORE.acquire_many(4).await.unwrap();
        assert_eq!(read().await, (Some(false), 0), "invalidated: the last known value");
        drop(permits);
        until(|| announced.load(Ordering::SeqCst) == 2).await;
        assert_eq!(read().await, (Some(true), 1));

        std::fs::remove_file(root.join("new")).unwrap();
        age(STATUS_MAX_AGE.as_secs() + 1);
        let permits = SEMAPHORE.acquire_many(4).await.unwrap();
        assert_eq!(read().await, (Some(true), 1), "too old: waited for, then the last known value");
        drop(permits);
        until(|| announced.load(Ordering::SeqCst) == 3).await;

        std::fs::write(root.join("new"), "x").unwrap();
        age(30);
        assert_eq!(read().await, (Some(false), 0), "old: served at once");
        until(|| announced.load(Ordering::SeqCst) == 4).await;

        age(30);
        assert_eq!(read().await, (Some(true), 1));
        until(settled).await;
        assert_eq!(announced.load(Ordering::SeqCst), 4, "an unchanged value announces nothing");
    }

    #[tokio::test]
    async fn git_output_limits_and_timeouts_are_explicit() {
        let (_t, root) = repository().await;
        for (script, timeout, expected) in [
            ("alias.x=!exec yes", GIT_TIMEOUT, "stdout exceeded"),
            ("alias.x=!exec yes 1>&2", GIT_TIMEOUT, "stderr exceeded"),
            ("alias.x=!exec sleep 5", Duration::from_millis(100), "timed out"),
        ] {
            let error = git_timeout(&["-c", script, "x"], &root, timeout).await.unwrap_err();
            assert!(error.message.contains(expected), "{error}");
        }
    }
}
