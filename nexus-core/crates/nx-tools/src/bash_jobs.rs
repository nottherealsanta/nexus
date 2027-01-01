//! Background bash jobs owned by the daemon.
//!
//! A background command runs in the session's directory, in its own process group. Its combined stdout/stderr is
//! kept in memory (bounded, with dropped characters counted) so `bash_output` can read it after the launch
//! returns. A job belongs to the session tree that started it; the tools can only see their own tree, while the
//! daemon API can see every job.
//!
//! Jobs are not tied to a turn: interrupting the turn or finishing a code cell does not stop them. Deleting their
//! session (or the daemon shutting down) does. A finished job calls `on_finish` once, which the runtime turns
//! into a `bash.finished` event and a notice in the starting session's context.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use nx_types::{CancellationToken, ToolError};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::task::JoinHandle;

use crate::bash::{Group, StatusFile, hidden_failures, return_code, spawn_shell};
use crate::py;

pub const MAX_LIVE: usize = 16; // running at once
pub const MAX_JOBS: usize = 64; // running + retained for output
pub const MAX_OUTPUT: usize = 1_000_000; // characters kept per job
pub const NOTICE_CHARS: usize = 4_000; // output tail in the finish notice

pub type OnFinish = Arc<dyn Fn(Arc<Job>) -> BoxFuture<'static, ()> + Send + Sync>;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `ps` says about a pid now: `(epoch start, pgid)`; `Ok(None)` when no such process.
fn process_identity(pid: i64) -> Result<Option<(f64, i64)>, ()> {
    let out = std::process::Command::new("ps")
        .args(["-o", "pgid=,lstart=", "-p", &pid.to_string()])
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()))
        .output()
        .map_err(drop)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Ok(None);
    }
    // pgid, weekday, month, day, time, year
    let [pgid, _, month, day, time, year] = words[..] else { return Err(()) };
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = months.iter().position(|m| *m == month).ok_or(())? + 1;
    let number = |s: &str| s.parse::<i32>().map_err(drop);
    let mut clock = time.split(':');
    let mut part = || number(clock.next().ok_or(())?);
    // SAFETY: an all-zero tm is valid; mktime only reads and normalizes it.
    let start = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = number(year)? - 1900;
        tm.tm_mon = month as i32 - 1;
        tm.tm_mday = number(day)?;
        tm.tm_hour = part()?;
        tm.tm_min = part()?;
        tm.tm_sec = part()?;
        tm.tm_isdst = -1;
        libc::mktime(&mut tm)
    };
    Ok(Some((start as f64, i64::from(number(pgid)?))))
}

/// `running` (verified to be this job's process group), `gone`, or `unknown`. Reads only; never signals.
/// A stored pid alone proves nothing (pids are reused). Blocks on `ps`.
pub fn probe(pid: &Value, started: &Value) -> &'static str {
    let (Some(pid), Some(started)) = (pid.as_i64().filter(|p| *p > 1), started.as_f64()) else { return "unknown" };
    match process_identity(pid) {
        Ok(None) => "gone",
        Ok(Some((start, pgid))) if pgid == pid && (start - started).abs() <= 10.0 => "running",
        Ok(Some(_)) => "gone", // the pid now belongs to something else
        Err(()) => "unknown",
    }
}

#[derive(Default)]
struct State {
    output: String,
    size: usize,
    dropped: usize,
    finished: Option<f64>,
    exit_code: Option<i32>,
    timed_out: bool,
    killed: bool,
    user_stopped: bool,
    error: Option<String>,
    hidden: String,
    pipestatus: String,
    silent: bool,
}

impl State {
    fn status(&self) -> &'static str {
        match self.finished {
            None => "running",
            Some(_) if self.timed_out => "timeout",
            Some(_) if self.killed => "killed",
            Some(_) if self.error.is_some() => "error",
            Some(_) => "done",
        }
    }
}

pub struct Job {
    pub id: String,
    pub session_id: String,
    pub root: String,
    pub command: String,
    pub directory: String,
    pub started: f64,
    pub timeout: Option<f64>,
    /// The turn and tool call that started the job (inspector `job` lane).
    pub turn_id: Option<String>,
    pub tool_call_id: Option<String>,
    pid: Option<u32>,
    state: Mutex<State>,
    changed: tokio::sync::Notify,
    woken: AtomicU64,
    done: CancellationToken,
    cursors: Mutex<HashMap<String, usize>>,
    /// Per reader session, the merged character ranges `bash_output` has put in its model context.
    shown: Mutex<HashMap<String, Vec<(usize, usize)>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

/// A consistent view of a job.
pub struct Snapshot {
    pub output: String,
    pub size: usize,
    pub dropped: usize,
    pub exit_code: Option<i32>,
    pub status: &'static str,
    pub hidden: String,
    pub error: Option<String>,
    pub duration_s: f64,
}

impl Snapshot {
    pub(crate) fn byte_offset(&self, chars: usize) -> usize {
        py::head(&self.output, chars).len()
    }
}

/// What a `bash_output` wait is waiting for.
#[derive(Clone, Copy)]
pub enum Until<'a> {
    /// The next output, as before.
    Output,
    /// The job ending.
    Exit,
    /// This literal text appearing (or the job ending).
    Text(&'a str),
}

impl<'a> Until<'a> {
    fn text(self) -> Option<&'a str> {
        match self {
            Until::Text(text) => Some(text),
            _ => None,
        }
    }
}

/// Why a wait returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    /// Default wait: new output or the job ended.
    Ready,
    Found(usize),
    Finished,
    Timeout,
    Message,
    Full,
}

/// Incremental literal search over retained output, in character offsets.
struct Needle<'a> {
    text: &'a str,
    chars: usize,
    start: usize,
    started: bool,
    scan_char: usize,
    scan_byte: usize,
    last_size: Option<usize>,
}

impl<'a> Needle<'a> {
    fn new(text: &'a str, offset: usize) -> Self {
        Self { text, chars: py::len(text), start: offset, started: false, scan_char: 0, scan_byte: 0, last_size: None }
    }

    /// The character offset of the first match, scanning only what is new since the last call.
    fn search(&mut self, output: &str, size: usize) -> Option<usize> {
        if !self.started {
            let start = self.start.min(size);
            self.scan_char = start;
            self.scan_byte = py::head(output, start).len();
            self.started = true;
        } else if self.last_size == Some(size) {
            return None;
        }
        let slice = &output[self.scan_byte..];
        if let Some(rel) = slice.find(self.text) {
            return Some(self.scan_char + py::len(&slice[..rel]));
        }
        let next = size.saturating_sub(self.chars);
        if next > self.scan_char {
            let drop_chars = next - self.scan_char;
            self.scan_byte += py::head(slice, drop_chars).len();
            self.scan_char = next;
        }
        self.last_size = Some(size);
        None
    }
}

impl Job {
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }
    pub fn size(&self) -> usize {
        locked(&self.state).size
    }
    pub fn dropped(&self) -> usize {
        locked(&self.state).dropped
    }
    pub fn status(&self) -> &'static str {
        locked(&self.state).status()
    }
    pub fn finished(&self) -> Option<f64> {
        locked(&self.state).finished
    }
    pub fn output(&self) -> String {
        locked(&self.state).output.clone()
    }
    pub fn pipestatus(&self) -> String {
        locked(&self.state).pipestatus.clone()
    }
    /// Stopped from a client: the notice must not wake the model.
    pub fn user_stopped(&self) -> bool {
        locked(&self.state).user_stopped
    }
    pub(crate) fn cursor(&self, reader: Option<&str>) -> usize {
        reader.and_then(|r| locked(&self.cursors).get(r).copied()).unwrap_or(0)
    }
    pub(crate) fn cursors(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        locked(&self.cursors)
    }
    pub(crate) fn note_shown(&self, reader: &str, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let mut shown = locked(&self.shown);
        let ranges = shown.entry(reader.to_owned()).or_default();
        ranges.push((start, end));
        ranges.sort_unstable();
        ranges.dedup_by(|next, last| {
            let joins = next.0 <= last.1;
            if joins {
                last.1 = last.1.max(next.1);
            }
            joins
        });
    }
    /// The first character at or after `start` that `reader` has not been shown.
    pub fn shown_until(&self, reader: &str, start: usize) -> usize {
        let shown = locked(&self.shown);
        let mut ranges = shown.get(reader).into_iter().flatten();
        ranges.find(|(low, high)| (*low..*high).contains(&start)).map_or(start, |range| range.1)
    }

    pub fn snapshot(&self) -> Snapshot {
        let s = locked(&self.state);
        Snapshot {
            output: s.output.clone(),
            size: s.size,
            dropped: s.dropped,
            exit_code: s.exit_code,
            status: s.status(),
            hidden: s.hidden.clone(),
            error: s.error.clone(),
            duration_s: s.finished.unwrap_or_else(nx_base::time::now) - self.started,
        }
    }

    /// Release every waiting `bash_output` call now (a steering message arrived).
    pub fn wake(&self) {
        self.woken.fetch_add(1, Ordering::SeqCst);
        self.changed.notify_waiters();
    }

    /// Wait until there is output past `offset`, the job ends, or `seconds` pass.
    pub async fn wait(&self, offset: usize, seconds: f64) {
        let _ = self.wait_until(offset, seconds, Until::Output).await;
    }

    /// Wait for `until`, the job end, steering or `seconds` passing.
    pub async fn wait_until(&self, offset: usize, seconds: f64, until: Until<'_>) -> WaitResult {
        if matches!(until, Until::Output) {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable(); // subscribe before checking the state
            {
                let s = locked(&self.state);
                if seconds <= 0.0 || s.finished.is_some() || s.size > offset {
                    return WaitResult::Ready;
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs_f64(seconds), notified).await;
            return WaitResult::Ready;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
        let baseline = self.woken.load(Ordering::SeqCst);
        let mut needle = until.text().map(|text| Needle::new(text, offset));
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let s = locked(&self.state);
                if let Some(scanner) = needle.as_mut()
                    && let Some(found) = scanner.search(&s.output, s.size)
                {
                    return WaitResult::Found(found);
                }
                if s.finished.is_some() {
                    return WaitResult::Finished;
                }
                if self.woken.load(Ordering::SeqCst) != baseline {
                    return WaitResult::Message;
                }
                if needle.is_some() && s.size >= MAX_OUTPUT {
                    return WaitResult::Full;
                }
                if seconds <= 0.0 || tokio::time::Instant::now() >= deadline {
                    return WaitResult::Timeout;
                }
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => return WaitResult::Timeout,
            }
        }
    }

    fn retain(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        {
            let mut s = locked(&self.state);
            let room = MAX_OUTPUT.saturating_sub(s.size);
            let count = py::len(text);
            if room > 0 {
                s.output.push_str(py::head(text, room));
                s.size += count.min(room);
            }
            s.dropped += count.saturating_sub(room);
        }
        self.changed.notify_waiters();
    }

    pub fn json(&self, output: bool) -> Value {
        let s = locked(&self.state);
        let mut data = Map::new();
        let mut put = |key: &str, value: Value| data.insert(key.into(), value);
        put("pid", json!(self.pid));
        put("id", json!(self.id));
        put("session_id", json!(self.session_id));
        put("root", json!(self.root));
        put("command", json!(self.command));
        put("directory", json!(self.directory));
        put("started", json!(self.started));
        put("finished", json!(s.finished));
        put("duration_s", json!(s.finished.unwrap_or_else(nx_base::time::now) - self.started));
        put("status", json!(s.status()));
        put("exit_code", json!(s.exit_code));
        put("timeout", json!(self.timeout));
        put("output_chars", json!(s.size));
        put("dropped_chars", json!(s.dropped));
        if let Some(error) = s.error.as_ref().filter(|e| !e.is_empty()) {
            put("error", json!(error));
        }
        if !s.hidden.is_empty() {
            put("hidden_failures", json!(s.hidden.strip_prefix(" · ").unwrap_or(&s.hidden)));
        }
        if let Some(turn) = self.turn_id.as_ref().filter(|t| !t.is_empty()) {
            put("turn_id", json!(turn));
        }
        if let Some(call) = self.tool_call_id.as_ref().filter(|t| !t.is_empty()) {
            put("tool_call_id", json!(call));
        }
        if output {
            put("output", json!(s.output));
        }
        Value::Object(data)
    }

    fn signal(&self, mark: impl FnOnce(&mut State)) {
        let mut s = locked(&self.state);
        if s.finished.is_none() {
            mark(&mut s);
            Group(self.pid).kill();
        }
    }
}

/// What a new background job needs.
#[derive(Default)]
pub struct Start {
    pub session_id: String,
    pub root: String,
    pub command: String,
    pub directory: std::path::PathBuf,
    pub env: Vec<(String, String)>,
    pub timeout: Option<f64>,
    pub turn_id: Option<String>,
    pub tool_call_id: Option<String>,
}

#[derive(Default)]
struct Registry {
    items: Vec<Arc<Job>>,
    closing: bool,
}

impl Registry {
    fn trim(&mut self) -> Result<(), ToolError> {
        while self.items.len() >= MAX_JOBS {
            let oldest = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, j)| j.finished().map(|f| (i, f)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((index, _)) = oldest else {
                return Err(ToolError(format!(
                    "background bash job limit ({MAX_JOBS}) reached; kill one or wait for output to be reaped"
                )));
            };
            self.items.remove(index);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Jobs {
    registry: Arc<Mutex<Registry>>,
    /// Cancels `on_finish` calls still running at shutdown.
    closing: CancellationToken,
    finishing: tokio_util::task::TaskTracker,
}

impl Jobs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, job_id: &str, root: Option<&str>) -> Result<Arc<Job>, ToolError> {
        locked(&self.registry)
            .items
            .iter()
            .find(|j| j.id == job_id && root.is_none_or(|r| j.root == r))
            .cloned()
            .ok_or_else(|| ToolError(format!("no bash job {job_id}")))
    }

    /// Running background jobs.
    pub fn running(&self) -> Vec<Arc<Job>> {
        locked(&self.registry).items.iter().filter(|j| j.finished().is_none()).cloned().collect()
    }

    /// Newest first.
    pub fn list(&self, root: Option<&str>) -> Vec<Arc<Job>> {
        let mut jobs: Vec<_> =
            locked(&self.registry).items.iter().filter(|j| root.is_none_or(|r| j.root == r)).cloned().collect();
        jobs.sort_by(|a, b| b.started.total_cmp(&a.started));
        jobs
    }

    fn job(id: String, start: &Start, pid: Option<u32>, started: f64, state: State) -> Job {
        Job {
            id,
            session_id: start.session_id.clone(),
            root: start.root.clone(),
            command: start.command.clone(),
            directory: start.directory.display().to_string(),
            started,
            timeout: start.timeout,
            turn_id: start.turn_id.clone(),
            tool_call_id: start.tool_call_id.clone(),
            pid,
            state: Mutex::new(state),
            changed: tokio::sync::Notify::new(),
            woken: AtomicU64::new(0),
            done: CancellationToken::new(),
            cursors: Mutex::default(),
            shown: Mutex::default(),
            task: Mutex::default(),
        }
    }

    /// Retain a finished foreground command's output.
    #[allow(clippy::too_many_arguments)]
    pub fn archive(
        &self,
        session_id: &str,
        root: &str,
        directory: &Path,
        command: &str,
        started: f64,
        text: &str,
        code: i32,
        timed_out: bool,
        hidden: &str,
    ) -> Result<Arc<Job>, ToolError> {
        let mut registry = locked(&self.registry);
        registry.trim()?;
        let kept = py::head(text, MAX_OUTPUT);
        let state = State {
            output: kept.to_owned(),
            size: py::len(kept),
            dropped: py::len(&text[kept.len()..]),
            finished: Some(nx_base::time::now()),
            exit_code: Some(code),
            timed_out,
            hidden: hidden.to_owned(),
            silent: true,
            ..State::default()
        };
        let start = Start {
            session_id: session_id.into(),
            root: root.into(),
            command: command.into(),
            directory: directory.into(),
            ..Start::default()
        };
        let job = Arc::new(Self::job(nx_base::ids::new_id("job"), &start, None, started, state));
        job.done.cancel();
        registry.items.push(job.clone());
        Ok(job)
    }

    /// Start a background command. No await, so a cancelled caller cannot leave an unregistered process.
    pub fn start(&self, start: Start, on_finish: OnFinish) -> Result<Arc<Job>, ToolError> {
        let mut registry = locked(&self.registry);
        if registry.closing {
            return Err(ToolError::new("the daemon is shutting down"));
        }
        if registry.items.iter().filter(|j| j.finished().is_none()).count() >= MAX_LIVE {
            return Err(ToolError(format!("live background bash job limit ({MAX_LIVE}) reached; kill one first")));
        }
        registry.trim()?;
        let fail = |e: std::io::Error| ToolError(e.to_string());
        let status = StatusFile::new().map_err(fail)?;
        let (mut child, mut pipe) =
            spawn_shell(&start.command, &start.directory, start.env.clone(), &status.0).map_err(fail)?;
        let job = Arc::new(Self::job(
            nx_base::ids::new_id("job"),
            &start,
            child.id(),
            nx_base::time::now(),
            State::default(),
        ));
        registry.items.push(job.clone());
        let running = job.clone();
        let (closing, finishing) = (self.closing.clone(), self.finishing.clone());
        let task = tokio::spawn(async move {
            let job = running;
            let mut group = Group(job.pid);
            let drain = async {
                let mut pending = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = pipe.read(&mut chunk).await?;
                    pending.extend_from_slice(&chunk[..n]);
                    job.retain(&decode(&mut pending, n == 0));
                    if n == 0 {
                        return child.wait().await;
                    }
                }
            };
            tokio::pin!(drain);
            let result = match job.timeout {
                Some(seconds) => match tokio::time::timeout(Duration::from_secs_f64(seconds), &mut drain).await {
                    Ok(result) => result,
                    Err(_) => {
                        // A child may still hold stdout after the shell exits.
                        job.signal(|s| s.timed_out = true);
                        drain.await
                    }
                },
                None => drain.await,
            };
            let (code, error) = match result {
                Ok(exit) => {
                    group.0 = None;
                    (Some(return_code(exit)), None)
                }
                // A broken pipe or read error must still finish the job visibly.
                Err(e) => (None, Some(format!("OSError: {e}"))),
            };
            let pipestatus = tokio::fs::read(&status.0).await.ok();
            drop(status);
            let silent = {
                let mut s = locked(&job.state);
                s.exit_code = code;
                s.error = error;
                if !s.killed
                    && !s.timed_out
                    && let Some(raw) = pipestatus
                {
                    s.pipestatus = String::from_utf8_lossy(&raw).into_owned();
                    if code == Some(0) {
                        s.hidden = hidden_failures(&s.pipestatus, &s.output);
                    }
                }
                s.finished = Some(nx_base::time::now());
                s.silent
            };
            job.changed.notify_waiters();
            job.done.cancel();
            if !silent && !closing.is_cancelled() {
                let finish = on_finish(job.clone());
                finishing.spawn(async move {
                    tokio::select! {
                        () = closing.cancelled() => {}
                        () = finish => {}
                    }
                });
            }
        });
        *locked(&job.task) = Some(task);
        Ok(job)
    }

    async fn settle(jobs: &[Arc<Job>]) {
        let done = futures::future::join_all(jobs.iter().map(|j| j.done.cancelled()));
        if tokio::time::timeout(Duration::from_secs(1), done).await.is_ok() {
            return;
        }
        // Something outside the group still holds the output: stop reading it.
        for job in jobs.iter().filter(|j| !j.done.is_cancelled()) {
            if let Some(task) = locked(&job.task).take() {
                task.abort();
            }
            {
                let mut s = locked(&job.state);
                s.killed = true;
                s.finished = Some(nx_base::time::now());
            }
            job.changed.notify_waiters();
            job.done.cancel();
        }
    }

    pub async fn kill(&self, job_id: &str, root: Option<&str>, user: bool) -> Result<Arc<Job>, ToolError> {
        let job = self.get(job_id, root)?;
        if job.finished().is_none() {
            job.signal(|s| {
                s.killed = true;
                s.user_stopped = user;
            });
            Self::settle(std::slice::from_ref(&job)).await;
        }
        Ok(job)
    }

    async fn stop(jobs: Vec<Arc<Job>>, silent: bool) {
        let running: Vec<_> = jobs.into_iter().filter(|j| j.finished().is_none()).collect();
        for job in &running {
            job.signal(|s| {
                s.silent = silent;
                s.killed = true;
            });
        }
        Self::settle(&running).await;
    }

    pub async fn cancel_for(&self, session_ids: &HashSet<String>, silent: bool) {
        let jobs = self.list(None).into_iter().filter(|j| session_ids.contains(&j.session_id)).collect();
        Self::stop(jobs, silent).await;
        locked(&self.registry).items.retain(|j| !session_ids.contains(&j.session_id));
    }

    pub async fn shutdown(&self) {
        locked(&self.registry).closing = true;
        Self::stop(self.list(None), true).await;
        self.closing.cancel();
        self.finishing.close();
        self.finishing.wait().await;
        locked(&self.registry).items.clear();
    }
}

/// An incremental UTF-8 decoder with replacement: keep an unfinished sequence for the next chunk.
fn decode(pending: &mut Vec<u8>, last: bool) -> String {
    let mut keep = 0;
    if !last {
        for back in 1..=pending.len().min(3) {
            let byte = pending[pending.len() - back];
            if byte & 0xC0 != 0x80 {
                let need = match byte {
                    0xC2..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF4 => 4,
                    _ => 1,
                };
                if need > back {
                    keep = back;
                }
                break;
            }
        }
    }
    let rest = pending.split_off(pending.len() - keep);
    let text = String::from_utf8_lossy(pending).into_owned();
    *pending = rest;
    text
}
