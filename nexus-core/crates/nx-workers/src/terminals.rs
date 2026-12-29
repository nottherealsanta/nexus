//! Core-owned PTYs. Terminal data is separate from the session event log.
//!
//! The shell is started directly: `setsid` and `TIOCSCTTY` run between fork and exec, so no helper process or
//! subcommand is needed to give it a controlling terminal. Calls that persist write SQLite: make them off the
//! async threads.

use std::collections::{HashSet, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use nx_base::json::py_dumps;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, watch};

use crate::screen::Screen;

pub const MAX_TERMINALS: usize = 16;
pub const MAX_RETAINED_TERMINALS: usize = 64;
pub const MAX_ATTACHMENTS: usize = 16;
pub const RING_BYTES: usize = 1024 * 1024;
const RING_FRAMES: usize = 4096;
pub const MAX_INPUT: usize = 16 * 1024;
const LEASE: Duration = Duration::from_secs(30);
const DEFAULT_NAME: &str = "Terminal";
const MAX_NAME: usize = 80;
const QUEUE_FRAMES: usize = 256;

/// Extra environment for a shell started in a workspace (`cargo_env.extra_env`).
pub type ExtraEnv = Arc<dyn Fn(&str) -> Vec<(String, String)> + Send + Sync>;

#[derive(Debug)]
pub enum TerminalError {
    /// HTTP 409.
    Conflict(String),
    /// HTTP 404.
    NotFound(String),
    /// HTTP 400.
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(m) | Self::NotFound(m) | Self::Invalid(m) | Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for TerminalError {}

impl From<io::Error> for TerminalError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<rusqlite::Error> for TerminalError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Io(error.to_string())
    }
}

type Result<T> = std::result::Result<T, TerminalError>;

fn conflict<T>(message: &str) -> Result<T> {
    Err(TerminalError::Conflict(message.into()))
}

fn invalid<T>(message: &str) -> Result<T> {
    Err(TerminalError::Invalid(message.into()))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// `secrets.token_urlsafe(18)`.
fn token_urlsafe() -> String {
    let mut raw = [0; 18];
    getrandom::fill(&mut raw).expect("the OS random source");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

pub fn dimensions(rows: &Value, cols: &Value) -> Result<(u16, u16)> {
    let int = |v: &Value, max: u64| v.as_u64().filter(|n| (1..=max).contains(n)).map(|n| n as u16);
    match (int(rows, 200), int(cols, 500)) {
        (Some(rows), Some(cols)) => Ok((rows, cols)),
        _ => invalid("rows must be 1..200 and cols 1..500"),
    }
}

struct Attachment {
    client_id: String,
    created: Instant,
    connected: bool,
    input_seq: i64,
    digest: [u8; 32],
    queue: Option<(mpsc::Sender<Value>, Arc<AtomicBool>)>,
}

struct State {
    name: String,
    rows: u16,
    cols: u16,
    status: &'static str,
    ended: Option<f64>,
    exit_code: Option<i32>,
    signal: Option<i32>,
    screen: Screen,
    /// `(frame, decoded output bytes)`.
    frames: VecDeque<(Value, usize)>,
    retained: usize,
    discarded: usize,
    safe: HashSet<u64>,
    discard_to_boundary: bool,
    seq: u64,
    /// In attach order.
    attachments: Vec<(String, Attachment)>,
    controller: Option<String>,
    control_acquisitions: u64,
    control_releases: u64,
}

struct Persist(Mutex<Connection>);

impl Persist {
    fn save(&self, metadata: &Value) -> Result<()> {
        lock(&self.0).execute(
            "insert or replace into terminal_resource values (?, ?)",
            (metadata["id"].as_str().unwrap_or_default(), py_dumps(metadata, &Default::default())),
        )?;
        Ok(())
    }
}

pub struct Terminal {
    pub id: String,
    pub project_id: String,
    pub workspace: String,
    pub creator: String,
    pub session_id: Option<String>,
    pub created: f64,
    pub pid: i32,
    fd: Mutex<Option<Arc<AsyncFd<OwnedFd>>>>,
    state: Mutex<State>,
    output_done: watch::Sender<bool>,
    finished: watch::Sender<bool>,
    close_lock: tokio::sync::Mutex<()>,
    persist: Option<Arc<Persist>>,
    clock: LeaseClock,
}

fn signal_group(pgid: i32, signal: i32) {
    if pgid > 1 {
        // SAFETY: plain signal call; a vanished or forbidden group is not an error here.
        unsafe { libc::killpg(pgid, signal) };
    }
}

fn set_flags(fd: i32, nonblocking: bool) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor we own.
    unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
            return Err(io::Error::last_os_error());
        }
        if nonblocking {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags == -1 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

fn set_winsize(fd: i32, rows: u16, cols: u16) -> io::Result<()> {
    let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: TIOCSWINSZ reads one winsize.
    if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A new pty as (master, slave), both close-on-exec, so a dead Core hangs up its shells.
pub(crate) fn open_pty(rows: u16, cols: u16) -> io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty fills both descriptors; the optional arguments are null.
    let opened = unsafe {
        libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
    };
    if opened == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both are fresh descriptors owned by nobody else.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    set_flags(master.as_raw_fd(), true)?;
    set_flags(slave.as_raw_fd(), false)?;
    set_winsize(master.as_raw_fd(), rows, cols)?;
    Ok((master, slave))
}

fn login_shell() -> String {
    // Not the developer's shell: its startup files are slow and may drop what a test types early.
    let chosen = if cfg!(test) { None } else { std::env::var("SHELL").ok() };
    chosen.filter(|shell| !shell.is_empty()).unwrap_or_else(|| "/bin/sh".into())
}

struct Spawn<'a> {
    project_id: &'a str,
    workspace: &'a str,
    creator: &'a str,
    session_id: Option<&'a str>,
    rows: u16,
    cols: u16,
}

impl Terminal {
    fn spawn(
        spawn: Spawn<'_>,
        extra: &ExtraEnv,
        persist: Option<Arc<Persist>>,
        clock: LeaseClock,
    ) -> Result<Arc<Self>> {
        let (master, slave) = open_pty(spawn.rows, spawn.cols)?;
        let shell = login_shell();
        let mut command = tokio::process::Command::new(shell);
        command.arg("-i").current_dir(spawn.workspace).env("TERM", "xterm-256color");
        command.envs(extra(spawn.workspace));
        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // SAFETY: setsid and ioctl are async-signal-safe; stdin is the pty slave by now.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        nx_base::spawn::close_inherited_descriptors(command.as_std_mut());
        // SAFETY: the AsyncFd owns the descriptor, which stays open and unchanged until it is dropped.
        let fd = Arc::new(unsafe { AsyncFd::register(master) }.map_err(|e| TerminalError::Io(e.to_string()))?);
        let mut child = command.spawn()?;
        // The command holds the slave; drop it so the master sees end of file with the last user.
        drop(command);
        let pid = child.id().map_or(0, |id| id as i32);
        let terminal = Arc::new(Self {
            id: token_urlsafe(),
            project_id: spawn.project_id.into(),
            workspace: spawn.workspace.into(),
            creator: spawn.creator.into(),
            session_id: spawn.session_id.map(str::to_owned),
            created: nx_base::time::now(),
            pid,
            fd: Mutex::new(Some(fd.clone())),
            state: Mutex::new(State {
                name: DEFAULT_NAME.into(),
                rows: spawn.rows,
                cols: spawn.cols,
                status: "running",
                ended: None,
                exit_code: None,
                signal: None,
                screen: Screen::new(spawn.cols, spawn.rows),
                frames: VecDeque::new(),
                retained: 0,
                discarded: 0,
                safe: HashSet::new(),
                discard_to_boundary: false,
                seq: 0,
                attachments: Vec::new(),
                controller: None,
                control_acquisitions: 0,
                control_releases: 0,
            }),
            output_done: watch::Sender::new(false),
            finished: watch::Sender::new(false),
            close_lock: tokio::sync::Mutex::new(()),
            persist,
            clock,
        });
        let weak = Arc::downgrade(&terminal);
        tokio::spawn(read_loop(weak, fd, terminal.output_done.subscribe()));
        let waiting = terminal.clone();
        tokio::spawn(async move {
            let status = child.wait().await.ok();
            let _ = waiting.output_done.subscribe().wait_for(|done| *done).await;
            let ending = waiting.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let mut state = lock(&ending.state);
                if state.status == "running" {
                    state.status = "exited";
                }
                state.ended = Some(nx_base::time::now());
                if let Some(status) = status {
                    state.exit_code = status.code();
                    state.signal = status.signal();
                }
                let payload = json!({"status": state.status, "exit_code": state.exit_code, "signal": state.signal});
                emit(&ending, &mut state, "exit", payload);
                ending.save(&state);
            })
            .await;
            waiting.finished.send_replace(true);
        });
        terminal.save(&lock(&terminal.state));
        Ok(terminal)
    }

    fn metadata_of(&self, state: &State) -> Value {
        let controller = state
            .controller
            .as_ref()
            .and_then(|id| state.attachments.iter().find(|(aid, _)| aid == id))
            .map(|(_, a)| a.client_id.clone());
        json!({
            "id": self.id, "name": state.name,
            "project_id": self.project_id, "workspace": self.workspace,
            "session_id": self.session_id, "creator": self.creator, "status": state.status,
            "created": self.created, "ended": state.ended, "rows": state.rows, "cols": state.cols,
            "exit_code": state.exit_code, "signal": state.signal,
            "controller": controller,
            "control_acquisitions": state.control_acquisitions, "control_releases": state.control_releases,
        })
    }

    pub fn metadata(&self) -> Value {
        self.metadata_of(&lock(&self.state))
    }

    fn save(&self, state: &State) {
        if let Some(persist) = &self.persist
            && let Err(error) = persist.save(&self.metadata_of(state))
        {
            tracing::error!("could not store terminal {}: {error}", self.id);
        }
    }

    pub fn status(&self) -> &'static str {
        lock(&self.state).status
    }

    pub fn seq(&self) -> u64 {
        lock(&self.state).seq
    }

    fn descriptor(&self) -> Option<Arc<AsyncFd<OwnedFd>>> {
        lock(&self.fd).clone()
    }

    /// Read one chunk of output; false when there is nothing more for now.
    fn read(&self, fd: &OwnedFd) -> io::Result<bool> {
        let mut state = lock(&self.state);
        let mut buffer = [0u8; 16384];
        // SAFETY: reads at most `buffer.len()` bytes into the buffer.
        let count = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if count < 0 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if count <= 0 {
            self.output_done.send_replace(true);
            return Ok(false);
        }
        let data = &buffer[..count as usize];
        state.screen.feed(data);
        let before = state.discarded;
        emit(self, &mut state, "output", json!({"data": BASE64.encode(data)}));
        if state.discarded != before {
            let payload = json!({"bytes": state.discarded, "floor": floor(&state)});
            emit(self, &mut state, "discard", payload);
        }
        Ok(true)
    }

    fn drain(&self, fd: &OwnedFd) {
        for _ in 0..256 {
            if !matches!(self.read(fd), Ok(true)) {
                break;
            }
        }
    }

    pub fn floor(&self) -> u64 {
        floor(&lock(&self.state))
    }

    pub fn checkpoint(&self) -> Value {
        let state = lock(&self.state);
        let (x, y) = state.screen.cursor();
        json!({
            "version": 1, "seq": state.seq, "type": "checkpoint", "rows": state.rows,
            "cols": state.cols, "display": state.screen.display(),
            "cursor": {"x": x, "y": y},
            "alternate": state.screen.alternate(),
            "limitations": ["cell attributes, modes, hidden buffer and parser state are not serialized"],
            "discarded": state.discarded,
        })
    }

    pub fn attach(&self, client_id: &str) -> Result<String> {
        let mut state = lock(&self.state);
        self.expire(&mut state);
        if state.attachments.len() >= MAX_ATTACHMENTS {
            return conflict("too many terminal attachments");
        }
        let id = token_urlsafe();
        let attachment = Attachment {
            client_id: client_id.into(),
            created: (self.clock)(),
            connected: false,
            input_seq: 0,
            digest: [0; 32],
            queue: None,
        };
        state.attachments.push((id.clone(), attachment));
        Ok(id)
    }

    fn expire(&self, state: &mut State) {
        let expired: Vec<String> = state
            .attachments
            .iter()
            .filter(|(_, a)| !a.connected && (self.clock)().saturating_duration_since(a.created) > LEASE)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.detach_locked(state, &id);
        }
    }

    fn position(&self, state: &mut State, aid: &str) -> Result<usize> {
        self.expire(state);
        match state.attachments.iter().position(|(id, _)| id == aid) {
            Some(at) => Ok(at),
            None => conflict("attachment expired or disconnected"),
        }
    }

    /// Fail unless `aid` is a live attachment.
    pub fn check_attachment(&self, aid: &str) -> Result<()> {
        let mut state = lock(&self.state);
        self.position(&mut state, aid).map(|_| ())
    }

    pub fn detach(&self, aid: &str) {
        self.detach_locked(&mut lock(&self.state), aid);
    }

    fn detach_locked(&self, state: &mut State, aid: &str) {
        if let Some(at) = state.attachments.iter().position(|(id, _)| id == aid) {
            let (_, attachment) = state.attachments.remove(at);
            // Dropping the sender ends the stream; a full queue is thrown away with it.
            if let Some((sender, discard)) = attachment.queue
                && sender.capacity() == 0
            {
                discard.store(true, Ordering::SeqCst);
            }
        }
        if state.controller.as_deref() == Some(aid) {
            state.controller = None;
            state.control_releases += 1;
            self.save(state);
            emit(self, state, "control", json!({"controller": null}));
        }
    }

    pub fn control(&self, aid: &str, action: &str) -> Result<()> {
        let mut state = lock(&self.state);
        let at = self.position(&mut state, aid)?;
        if !state.attachments[at].1.connected {
            return conflict("attachment stream is not connected");
        }
        match action {
            "acquire" => {
                if state.controller.as_deref().is_some_and(|c| c != aid) {
                    return conflict("terminal already has a controller");
                }
                if state.controller.is_none() {
                    state.control_acquisitions += 1;
                }
                state.controller = Some(aid.into());
            }
            "release" => {
                if state.controller.as_deref() != Some(aid) {
                    return conflict("not the controller");
                }
                state.controller = None;
                state.control_releases += 1;
            }
            _ => return invalid("invalid control action"),
        }
        self.save(&state);
        let controller = self.metadata_of(&state)["controller"].clone();
        emit(self, &mut state, "control", json!({"controller": controller}));
        Ok(())
    }

    fn require_control(&self, state: &mut State, aid: &str) -> Result<usize> {
        let at = self.position(state, aid)?;
        if !state.attachments[at].1.connected || state.controller.as_deref() != Some(aid) || state.status != "running" {
            return conflict("terminal is not controlled by this attachment");
        }
        Ok(at)
    }

    pub fn input(&self, aid: &str, seq: i64, data: &[u8]) -> Result<()> {
        let mut state = lock(&self.state);
        let at = self.require_control(&mut state, aid)?;
        if data.is_empty() || data.len() > MAX_INPUT {
            return invalid("input must be between 1 and 16384 bytes");
        }
        let digest: [u8; 32] = Sha256::digest(data).into();
        let attachment = &state.attachments[at].1;
        if seq == attachment.input_seq && seq > 0 && digest == attachment.digest {
            return Ok(());
        }
        if Some(seq) != attachment.input_seq.checked_add(1) {
            return conflict("invalid or reused input sequence");
        }
        let written = self.descriptor().map_or(-1, |fd| {
            // SAFETY: writes from a live slice.
            unsafe { libc::write(fd.get_ref().as_raw_fd(), data.as_ptr().cast(), data.len()) }
        });
        if written != data.len() as isize {
            self.detach_locked(&mut state, aid);
            return conflict(if written < 0 {
                "input outcome unknown; attachment revoked"
            } else {
                "partial input; attachment revoked"
            });
        }
        let attachment = &mut state.attachments[at].1;
        attachment.input_seq = seq;
        attachment.digest = digest;
        Ok(())
    }

    pub fn resize(&self, aid: &str, rows: &Value, cols: &Value) -> Result<()> {
        let mut state = lock(&self.state);
        self.require_control(&mut state, aid)?;
        let (rows, cols) = dimensions(rows, cols)?;
        if let Some(fd) = self.descriptor() {
            set_winsize(fd.get_ref().as_raw_fd(), rows, cols)?;
        }
        state.rows = rows;
        state.cols = cols;
        state.screen.resize(rows, cols);
        emit(self, &mut state, "resize", json!({"rows": rows, "cols": cols}));
        self.save(&state);
        Ok(())
    }

    fn foreground(&self) -> Option<i32> {
        let fd = self.descriptor()?;
        // SAFETY: tcgetpgrp only reads.
        let group = unsafe { libc::tcgetpgrp(fd.get_ref().as_raw_fd()) };
        (group >= 0).then_some(group)
    }

    /// True while a command other than the idle shell holds the terminal's foreground.
    pub fn busy(&self) -> bool {
        self.status() == "running" && self.foreground().is_some_and(|g| g > 0 && g != self.pid)
    }

    /// Send INT, TERM or HUP to the foreground job of the controlled terminal.
    pub fn signal(&self, aid: &str, name: &str) -> Result<()> {
        self.require_control(&mut lock(&self.state), aid)?;
        let signal = match name {
            "INT" => libc::SIGINT,
            "TERM" => libc::SIGTERM,
            "HUP" => libc::SIGHUP,
            _ => return invalid("invalid signal"),
        };
        let unavailable = "terminal foreground process is unavailable";
        let Some(group) = self.foreground().filter(|g| *g > 0) else { return conflict(unavailable) };
        // SAFETY: getsid only reads.
        if unsafe { libc::getsid(group) } != self.pid || unsafe { libc::killpg(group, signal) } != 0 {
            return conflict(unavailable);
        }
        Ok(())
    }

    /// Connect an attachment's output stream: what to replay, then live frames.
    pub fn open_stream(self: &Arc<Self>, aid: &str, after: Option<i64>) -> Result<TerminalStream> {
        let mut state = lock(&self.state);
        let at = self.position(&mut state, aid)?;
        if state.attachments[at].1.connected {
            return conflict("attachment is already connected");
        }
        if after.is_some_and(|a| a < 0 || a as u64 > state.seq) {
            return invalid("invalid terminal cursor");
        }
        let after = after.map(|a| a as u64);
        let (sender, receiver) = mpsc::channel(QUEUE_FRAMES);
        let discard = Arc::new(AtomicBool::new(false));
        let attachment = &mut state.attachments[at].1;
        attachment.connected = true;
        attachment.queue = Some((sender, discard.clone()));
        let (floor, head) = (floor(&state), state.seq);
        let gap = floor > 1 && after.is_none_or(|a| a < floor - 1);
        let replay = state
            .frames
            .iter()
            .filter(|(frame, _)| after.is_none_or(|a| gap || frame["seq"].as_u64().is_some_and(|s| s > a)))
            .map(|(frame, _)| frame.clone())
            .collect();
        let gap = gap.then(|| {
            json!({"version": 1, "type": "gap", "seq": floor - 1, "floor": floor, "head": head,
                   "discarded": state.discarded, "reset": BASE64.encode(b"\x1bc"),
                   "rows": state.rows, "cols": state.cols})
        });
        Ok(TerminalStream { gap, replay, terminal: self.clone(), attachment: aid.into(), receiver, discard })
    }

    fn close_descriptor(&self) {
        // The reader task stops on `output_done`, dropping the last reference and so closing the master.
        lock(&self.fd).take();
        self.output_done.send_replace(true);
    }

    pub async fn close(&self) {
        let _closing = self.close_lock.lock().await;
        let running = {
            let mut state = lock(&self.state);
            let running = state.status == "running";
            if running {
                state.status = "closed";
            }
            running
        };
        if running {
            let foreground = self.foreground().unwrap_or(self.pid);
            let separate = foreground > 0 && foreground != self.pid;
            let mut finished = self.finished.subscribe();
            if !*finished.borrow() {
                if separate {
                    signal_group(foreground, libc::SIGHUP);
                    signal_group(foreground, libc::SIGTERM);
                }
                signal_group(self.pid, libc::SIGHUP);
                signal_group(self.pid, libc::SIGTERM);
            }
            if tokio::time::timeout(Duration::from_secs(1), finished.wait_for(|done| *done)).await.is_err() {
                signal_group(self.pid, libc::SIGKILL);
                if let Some(fd) = self.descriptor() {
                    self.drain(fd.get_ref());
                }
                self.close_descriptor();
                let _ = finished.wait_for(|done| *done).await;
            }
            // SAFETY: getsid only reads.
            if separate && unsafe { libc::getsid(foreground) } == self.pid {
                signal_group(foreground, libc::SIGKILL);
            }
        }
        if let Some(fd) = self.descriptor() {
            self.drain(fd.get_ref());
            self.close_descriptor();
        }
        let mut state = lock(&self.state);
        let ids: Vec<String> = state.attachments.iter().map(|(id, _)| id.clone()).collect();
        for id in ids {
            self.detach_locked(&mut state, &id);
        }
    }

    fn retirable(&self) -> bool {
        *self.finished.borrow() && *self.output_done.borrow() && lock(&self.state).attachments.is_empty()
    }
}

/// A shell that outlives every handle (the service was dropped without `shutdown`) is hung up.
impl Drop for Terminal {
    fn drop(&mut self) {
        if !*self.finished.borrow() {
            signal_group(self.pid, libc::SIGHUP);
        }
    }
}

fn floor(state: &State) -> u64 {
    state.frames.front().and_then(|(f, _)| f["seq"].as_u64()).unwrap_or(state.seq + 1)
}

fn emit(terminal: &Terminal, state: &mut State, kind: &str, payload: Value) {
    state.seq += 1;
    let mut frame = Map::new();
    frame.insert("version".into(), 1.into());
    frame.insert("seq".into(), state.seq.into());
    frame.insert("type".into(), kind.into());
    let size = match (kind, payload["data"].as_str()) {
        ("output", Some(data)) => data.len() / 4 * 3 - data.bytes().rev().take_while(|b| *b == b'=').count(),
        _ => 0,
    };
    if let Value::Object(payload) = payload {
        frame.extend(payload);
    }
    let frame = Value::Object(frame);
    let safe = state.screen.at_boundary();
    if state.discard_to_boundary {
        state.discarded += size;
        state.discard_to_boundary = !safe;
    } else {
        state.frames.push_back((frame.clone(), size));
        state.retained += size;
        if safe {
            state.safe.insert(state.seq);
        }
    }
    let mut removed = 0;
    while !state.frames.is_empty() && (state.retained > RING_BYTES || state.frames.len() > RING_FRAMES) {
        let mut boundary = false;
        while !boundary {
            let Some((old, size)) = state.frames.pop_front() else {
                state.discard_to_boundary = true;
                break;
            };
            state.retained -= size;
            removed += size;
            boundary = old["seq"].as_u64().is_some_and(|seq| state.safe.remove(&seq));
        }
    }
    state.discarded += removed;
    let overflowed: Vec<String> = state
        .attachments
        .iter()
        .filter(|(_, a)| a.queue.as_ref().is_some_and(|(q, _)| q.try_send(frame.clone()).is_err()))
        .filter(|(_, a)| a.queue.as_ref().is_some_and(|(q, _)| !q.is_closed()))
        .map(|(id, _)| id.clone())
        .collect();
    for id in overflowed {
        terminal.detach_locked(state, &id);
    }
}

async fn read_loop(terminal: Weak<Terminal>, fd: Arc<AsyncFd<OwnedFd>>, mut done: watch::Receiver<bool>) {
    loop {
        let ready = tokio::select! {
            _ = done.wait_for(|done| *done) => return,
            ready = fd.readable() => ready,
        };
        let Ok(mut ready) = ready else { break };
        let Some(terminal) = terminal.upgrade() else { return };
        match ready.try_io(|fd| terminal.read(fd.get_ref())) {
            Ok(Ok(true)) | Err(_) => tokio::task::yield_now().await,
            Ok(_) => return,
        }
    }
    if let Some(terminal) = terminal.upgrade() {
        terminal.output_done.send_replace(true);
    }
}

/// One connected attachment. Dropping it detaches.
pub struct TerminalStream {
    /// The `gap` notice to send first, when output before the cursor was discarded.
    pub gap: Option<Value>,
    pub replay: Vec<Value>,
    terminal: Arc<Terminal>,
    attachment: String,
    receiver: mpsc::Receiver<Value>,
    discard: Arc<AtomicBool>,
}

impl TerminalStream {
    /// The next live frame; `None` once detached. Callers send keepalives while waiting.
    pub async fn next(&mut self) -> Option<Value> {
        let frame = self.receiver.recv().await;
        frame.filter(|_| !self.discard.load(Ordering::SeqCst))
    }
}

impl Drop for TerminalStream {
    fn drop(&mut self) {
        self.terminal.detach(&self.attachment);
    }
}

#[derive(Default)]
struct Registry {
    /// In creation order.
    terminals: Vec<Arc<Terminal>>,
    retired: Vec<Value>,
}

impl Registry {
    fn live(&self, id: &str) -> Option<Arc<Terminal>> {
        self.terminals.iter().find(|t| t.id == id).cloned()
    }

    fn retired(&mut self, id: &str) -> Option<&mut Value> {
        self.retired.iter_mut().find(|m| m["id"] == id)
    }
}

/// What attachment leases are measured with.
pub type LeaseClock = Arc<dyn Fn() -> Instant + Send + Sync>;

pub struct TerminalService {
    registry: Mutex<Registry>,
    persist: Option<Arc<Persist>>,
    extra_env: ExtraEnv,
    clock: LeaseClock,
}

impl TerminalService {
    /// `db` keeps resource rows across restarts; open it on the Core database.
    pub fn new(db: Option<Connection>, extra_env: ExtraEnv) -> Result<Self> {
        if let Some(db) = &db {
            db.busy_timeout(Duration::from_secs(5))?;
            db.execute(
                "create table if not exists terminal_resource (id text primary key, metadata text not null)",
                (),
            )?;
            let rows: Vec<(String, String)> = db
                .prepare("select id, metadata from terminal_resource")?
                .query_map((), |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            let transaction = db.unchecked_transaction()?;
            for (id, raw) in rows {
                let Ok(Value::Object(mut metadata)) = nx_base::json::loads(&raw) else { continue };
                if metadata.get("status").and_then(Value::as_str) == Some("running") {
                    metadata.insert("status".into(), "ended".into());
                    metadata.insert("reason".into(), "core_restart".into());
                    metadata.insert("ended".into(), nx_base::time::now().into());
                }
                if metadata.shift_remove("background_job_id").is_some_and(|v| !v.is_null()) {
                    // Linked to an agent bash job by an older build; the dock is user-only now.
                    metadata.insert("status".into(), "closed".into());
                    if metadata.get("ended").is_none_or(|v| v.is_null() || v.as_f64() == Some(0.0)) {
                        metadata.insert("ended".into(), nx_base::time::now().into());
                    }
                }
                metadata.shift_remove("turn_id");
                metadata.shift_remove("tool_call_id");
                metadata.insert("controller".into(), Value::Null);
                transaction.execute(
                    "update terminal_resource set metadata=? where id=?",
                    (py_dumps(&Value::Object(metadata), &Default::default()), id),
                )?;
            }
            transaction.commit()?;
        }
        Ok(Self {
            registry: Mutex::default(),
            persist: db.map(|db| Arc::new(Persist(Mutex::new(db)))),
            extra_env,
            clock: Arc::new(Instant::now),
        })
    }

    /// Measure the attachment leases of later terminals with `clock`.
    pub fn with_lease_clock(mut self, clock: LeaseClock) -> Self {
        self.clock = clock;
        self
    }

    fn save(&self, metadata: &Value) -> Result<()> {
        match &self.persist {
            Some(persist) => persist.save(metadata),
            None => Ok(()),
        }
    }

    fn rows(&self) -> Result<Vec<Value>> {
        let Some(persist) = &self.persist else { return Ok(Vec::new()) };
        let db = lock(&persist.0);
        let rows: Vec<String> = db
            .prepare("select metadata from terminal_resource")?
            .query_map((), |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows.iter().filter_map(|raw| nx_base::json::loads(raw).ok()).collect())
    }

    pub fn list(&self, project_id: &str) -> Result<Vec<Value>> {
        let rows = self.rows()?;
        let registry = lock(&self.registry);
        if self.persist.is_none() {
            let live = registry.terminals.iter().filter(|t| t.project_id == project_id).map(|t| t.metadata());
            return Ok(live
                .chain(registry.retired.iter().filter(|m| m["project_id"] == project_id).cloned())
                .collect());
        }
        Ok(rows
            .into_iter()
            .filter(|row| row["project_id"] == project_id)
            .map(|mut row| {
                let id = row["id"].as_str().unwrap_or_default().to_owned();
                if let Some(terminal) = registry.live(&id) {
                    return terminal.metadata();
                }
                if let Some(retired) = registry.retired.iter().find(|m| m["id"] == id.as_str()) {
                    return retired.clone();
                }
                default_name(&mut row);
                row
            })
            .collect())
    }

    pub fn metadata(&self, id: &str) -> Result<Value> {
        {
            let registry = lock(&self.registry);
            if let Some(terminal) = registry.live(id) {
                return Ok(terminal.metadata());
            }
            if let Some(retired) = registry.retired.iter().find(|m| m["id"] == id) {
                return Ok(retired.clone());
            }
        }
        if let Some(persist) = &self.persist {
            let raw: Option<String> = lock(&persist.0)
                .query_row("select metadata from terminal_resource where id=?", [id], |row| row.get(0))
                .optional()?;
            if let Some(mut metadata) = raw.and_then(|raw| nx_base::json::loads(&raw).ok()) {
                default_name(&mut metadata);
                return Ok(metadata);
            }
        }
        Err(TerminalError::NotFound("unknown terminal".into()))
    }

    /// The `GET /api/terminal/{id}` body: metadata plus `busy`.
    pub fn resource(&self, id: &str) -> Result<Value> {
        let mut metadata = self.metadata(id)?;
        let terminal = lock(&self.registry).live(id);
        metadata["busy"] = terminal.is_some_and(|t| t.busy()).into();
        Ok(metadata)
    }

    pub fn rename(&self, id: &str, name: &Value) -> Result<Value> {
        let Some(name) = name.as_str() else { return invalid("invalid terminal name") };
        let name = nx_base::compat::py_strip(name);
        let control = regex::Regex::new(r"\p{C}").map_err(|e| TerminalError::Io(e.to_string()))?;
        if name.is_empty() || name.chars().count() > MAX_NAME || control.is_match(name) {
            return invalid("terminal name must be 1..80 characters without control characters");
        }
        let mut metadata = self.metadata(id)?;
        let terminal = lock(&self.registry).live(id);
        if let Some(terminal) = terminal {
            let mut state = lock(&terminal.state);
            state.name = name.into();
            terminal.save(&state);
            emit(&terminal, &mut state, "rename", json!({"name": name}));
            return Ok(terminal.metadata_of(&state));
        }
        metadata["name"] = name.into();
        if let Some(retired) = lock(&self.registry).retired(id) {
            *retired = metadata.clone();
        }
        self.save(&metadata)?;
        Ok(metadata)
    }

    /// Start a shell. `rows` and `cols` are the request's JSON values. Needs a Tokio runtime.
    pub fn create(
        &self,
        project_id: &str,
        workspace: &str,
        creator: &str,
        session_id: Option<&str>,
        rows: &Value,
        cols: &Value,
    ) -> Result<Arc<Terminal>> {
        let (rows, cols) = dimensions(rows, cols)?;
        let mut registry = lock(&self.registry);
        if registry.terminals.iter().filter(|t| t.status() == "running").count() >= MAX_TERMINALS {
            return conflict("terminal limit reached");
        }
        if registry.terminals.len() >= MAX_RETAINED_TERMINALS {
            let oldest = registry
                .terminals
                .iter()
                .filter(|t| t.retirable())
                .min_by(|a, b| {
                    let age = |t: &Terminal| lock(&t.state).ended.unwrap_or(t.created);
                    age(a).total_cmp(&age(b))
                })
                .cloned();
            let Some(old) = oldest else { return conflict("terminal retention limit reached") };
            old.close_descriptor();
            let metadata = old.metadata();
            self.save(&metadata)?;
            if self.persist.is_none() {
                registry.retired.push(metadata);
                if registry.retired.len() > MAX_RETAINED_TERMINALS {
                    registry.retired.remove(0);
                }
            }
            registry.terminals.retain(|t| !Arc::ptr_eq(t, &old));
        }
        if !Path::new(workspace).is_dir() {
            return invalid("workspace does not exist");
        }
        let spawn = Spawn { project_id, workspace, creator, session_id, rows, cols };
        let terminal = Terminal::spawn(spawn, &self.extra_env, self.persist.clone(), self.clock.clone())?;
        registry.terminals.push(terminal.clone());
        Ok(terminal)
    }

    /// Close a resource for good: terminate it if running, and mark an ended one `closed`, which hides it.
    pub async fn dismiss(&self, id: &str) -> Result<Value> {
        let terminal = lock(&self.registry).live(id);
        if let Some(terminal) = terminal {
            terminal.close().await;
            let mut state = lock(&terminal.state);
            if matches!(state.status, "exited" | "ended") {
                state.status = "closed";
                terminal.save(&state);
            }
            return Ok(terminal.metadata_of(&state));
        }
        let mut metadata = self.metadata(id)?;
        if metadata["status"] != "closed" {
            metadata["status"] = "closed".into();
            if let Some(retired) = lock(&self.registry).retired(id) {
                *retired = metadata.clone();
            }
            self.save(&metadata)?;
        }
        Ok(metadata)
    }

    pub fn get(&self, id: &str) -> Result<Arc<Terminal>> {
        lock(&self.registry).live(id).ok_or_else(|| TerminalError::NotFound("unknown terminal".into()))
    }

    pub async fn shutdown(&self) {
        let terminals = lock(&self.registry).terminals.clone();
        let mut closing = tokio::task::JoinSet::new();
        for terminal in terminals {
            closing.spawn(async move { terminal.close().await });
        }
        while closing.join_next().await.is_some() {}
    }
}

fn default_name(metadata: &mut Value) {
    if let Value::Object(map) = metadata
        && !map.contains_key("name")
    {
        map.insert("name".into(), DEFAULT_NAME.into());
    }
}

/// The workspace of a new terminal: an existing directory inside the project (or the session's directory).
/// Blocking.
pub fn resolve_workspace(raw: &str, base: &Path, for_session: bool) -> Result<PathBuf> {
    let missing = || TerminalError::Invalid("workspace does not exist".into());
    let workspace = std::fs::canonicalize(nx_base::paths::expand_user(raw)).map_err(|_| missing())?;
    if !workspace.is_dir() {
        return invalid("workspace is not a directory");
    }
    let base = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    if !workspace.starts_with(base) {
        return invalid(if for_session { "workspace does not match session" } else { "workspace is outside project" });
    }
    Ok(workspace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(db: Option<Connection>) -> TerminalService {
        TerminalService::new(db, Arc::new(|_| Vec::new())).unwrap()
    }

    fn new(service: &TerminalService) -> Arc<Terminal> {
        let workspace = std::env::temp_dir();
        service.create("p", &workspace.to_string_lossy(), "me", None, &json!(24), &json!(80)).unwrap()
    }

    async fn output_until(stream: &mut TerminalStream, seen: &mut Vec<u8>, wanted: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !String::from_utf8_lossy(seen).contains(wanted) {
                let frame = stream.next().await.expect("stream ended");
                if frame["type"] == "output" {
                    seen.extend(BASE64.decode(frame["data"].as_str().unwrap()).unwrap());
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {wanted:?} in {:?}", String::from_utf8_lossy(seen)));
    }

    #[tokio::test]
    async fn shell_control_input_resize_and_close() {
        let service = service(None);
        let terminal = new(&service);
        let aid = terminal.attach("me").unwrap();
        assert_eq!(terminal.control(&aid, "acquire").unwrap_err().to_string(), "attachment stream is not connected");
        let mut stream = terminal.open_stream(&aid, None).unwrap();
        terminal.control(&aid, "acquire").unwrap();
        terminal.resize(&aid, &json!(30), &json!(90)).unwrap();
        // The controlling terminal is real, and the echoed input does not contain the expected output.
        terminal.input(&aid, 1, b"stty size </dev/tty; echo ma''rk\n").unwrap();
        terminal.input(&aid, 1, b"stty size </dev/tty; echo ma''rk\n").unwrap();
        assert!(terminal.input(&aid, 3, b"x").is_err());
        let mut seen = Vec::new();
        output_until(&mut stream, &mut seen, "30 90").await;
        output_until(&mut stream, &mut seen, "mark").await;
        assert!(!terminal.busy());
        terminal.input(&aid, 2, b"sleep 30\n").unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !terminal.busy() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let foreground = terminal.foreground().unwrap();
        service.shutdown().await;
        assert_eq!(terminal.status(), "closed");
        while stream.next().await.is_some() {}
        // SAFETY: signal 0 only checks existence.
        assert_ne!(unsafe { libc::kill(terminal.pid, 0) }, 0);
        tokio::time::timeout(Duration::from_secs(5), async {
            // SAFETY: as above.
            while unsafe { libc::killpg(foreground, 0) } == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(terminal.metadata()["control_releases"], 1);
    }

    /// Attach, connect the stream and take control.
    fn controlled(terminal: &Arc<Terminal>) -> (String, TerminalStream) {
        let aid = terminal.attach("me").unwrap();
        let stream = terminal.open_stream(&aid, None).unwrap();
        terminal.control(&aid, "acquire").unwrap();
        (aid, stream)
    }

    async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    fn group_gone(group: i32) -> bool {
        // SAFETY: signal 0 only checks existence.
        unsafe { libc::killpg(group, 0) != 0 }
    }

    #[tokio::test]
    async fn replay_and_snapshot_follow_resize_wide_characters_and_alternate_screen() {
        let service = service(None);
        let terminal = new(&service);
        let (aid, mut stream) = controlled(&terminal);
        let mut seen = Vec::new();
        terminal.input(&aid, 1, "printf '\\033[?1049h\\033[H\\033[2J中文🎉|'; echo do''ne\n".as_bytes()).unwrap();
        output_until(&mut stream, &mut seen, "done\r\n").await;
        terminal.resize(&aid, &json!(20), &json!(40)).unwrap();
        let shot = terminal.checkpoint();
        assert_eq!(
            (shot["alternate"].as_bool(), shot["rows"].as_u64(), shot["cols"].as_u64()),
            (Some(true), Some(20), Some(40))
        );
        let display: Vec<&str> = shot["display"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(display.iter().any(|line| line.starts_with("中文🎉|done")), "{display:?}");
        assert_eq!(display.len(), 20);
        terminal.input(&aid, 2, b"printf '\\033[?1049l'; echo ba''ck\n").unwrap();
        output_until(&mut stream, &mut seen, "back\r\n").await;
        assert_eq!(terminal.checkpoint()["alternate"], false);

        // A reconnect from the start replays the raw bytes and the resize, in sequence.
        let other = terminal.attach("other").unwrap();
        let replay = terminal.open_stream(&other, Some(0)).unwrap();
        assert!(replay.gap.is_none());
        let kinds: Vec<&str> = replay.replay.iter().filter_map(|f| f["type"].as_str()).collect();
        assert!(kinds.contains(&"resize") && kinds.contains(&"control"), "{kinds:?}");
        let bytes: Vec<u8> = replay
            .replay
            .iter()
            .filter(|f| f["type"] == "output")
            .flat_map(|f| BASE64.decode(f["data"].as_str().unwrap()).unwrap())
            .collect();
        assert!(String::from_utf8_lossy(&bytes).contains("中文🎉|"));
        let numbers: Vec<u64> = replay.replay.iter().filter_map(|f| f["seq"].as_u64()).collect();
        assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1));
        let after = terminal.attach("late").unwrap();
        let tail = terminal.open_stream(&after, Some(numbers[numbers.len() - 1] as i64)).unwrap();
        assert!(tail.replay.is_empty());
        assert!(terminal.open_stream(&after, None).is_err());
        service.shutdown().await;
    }

    #[tokio::test]
    async fn signals_and_close_end_the_terminals_own_groups_only() {
        // A test run started as `cmd &` ignores SIGINT, and the shell would inherit that. The Core catches it, so
        // its children get the default.
        // SAFETY: restoring the default disposition installs no handler.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        let service = service(None);
        // SAFETY: setsid in the child only; the group is this test's own.
        let mut command = std::process::Command::new("sleep");
        unsafe {
            use std::os::unix::process::CommandExt;
            command.arg("30").pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut unrelated = command.spawn().unwrap();
        let terminal = new(&service);
        let (aid, _stream) = controlled(&terminal);
        terminal.input(&aid, 1, b"sleep 30\n").unwrap();
        eventually("the job", || terminal.busy()).await;
        let interrupted = terminal.foreground().unwrap();
        assert!(terminal.signal(&aid, "KILL").is_err());
        terminal.signal(&aid, "INT").unwrap();
        eventually("the interrupt", || group_gone(interrupted)).await;

        // A job that ignores the polite signals is killed with its children.
        terminal.input(&aid, 2, b"sh -c 'trap \"\" HUP TERM; sleep 30 & sleep 30'\n").unwrap();
        eventually("the stubborn job", || terminal.busy()).await;
        let stubborn = terminal.foreground().unwrap();
        service.shutdown().await;
        eventually("the stubborn group", || group_gone(stubborn)).await;
        eventually("the shell group", || group_gone(terminal.pid)).await;
        assert!(unrelated.try_wait().unwrap().is_none());
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
    }

    #[test]
    fn a_runtime_that_ends_without_shutdown_hangs_up_the_shell() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let service = service(None);
        let pid = runtime.block_on(async { new(&service).pid });
        drop(service);
        drop(runtime);
        let started = Instant::now();
        let mut status = 0;
        // SAFETY: reaps only the shell this test started.
        while unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == 0 {
            assert!(started.elapsed() < Duration::from_secs(10), "the shell survived");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[tokio::test]
    async fn limits_control_conflicts_and_invalid_requests() {
        let service = service(None);
        let terminals: Vec<_> = (0..MAX_TERMINALS).map(|_| new(&service)).collect();
        let full = service.create("p", "/tmp", "me", None, &json!(24), &json!(80));
        assert_eq!(full.err().unwrap().to_string(), "terminal limit reached");
        assert!(service.create("p", "/tmp", "me", None, &json!(0), &json!(80)).is_err());
        assert!(service.create("p", "/tmp", "me", None, &json!(true), &json!(80)).is_err());
        let terminal = &terminals[0];
        let (aid, _stream) = controlled(terminal);
        let second = terminal.attach("other").unwrap();
        assert_eq!(terminal.control(&second, "acquire").unwrap_err().to_string(), "attachment stream is not connected");
        let _second = terminal.open_stream(&second, None).unwrap();
        assert_eq!(terminal.control(&second, "acquire").unwrap_err().to_string(), "terminal already has a controller");
        assert_eq!(terminal.control(&second, "release").unwrap_err().to_string(), "not the controller");
        assert!(terminal.input(&second, 1, b"x").is_err());
        assert!(terminal.input(&aid, 1, &[b'x'; MAX_INPUT + 1]).is_err());
        assert!(terminal.input(&aid, 1, b"").is_err());
        for _ in 2..MAX_ATTACHMENTS {
            terminal.attach("more").unwrap();
        }
        assert_eq!(terminal.attach("one too many").unwrap_err().to_string(), "too many terminal attachments");
        assert!(terminal.open_stream(&aid, Some(10_000)).is_err());
        terminal.detach(&aid);
        assert_eq!(terminal.metadata()["controller"], Value::Null);
        service.shutdown().await;
        assert!(terminals.iter().all(|t| t.status() == "closed"));
        assert!(service.get("missing").is_err());
    }

    #[tokio::test]
    async fn unconnected_attachments_expire_after_their_lease() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let clock = now.clone();
        let service = service(None).with_lease_clock(Arc::new(move || *clock.lock().unwrap()));
        let terminal = new(&service);
        let watching = terminal.attach("watching").unwrap();
        let _stream = terminal.open_stream(&watching, None).unwrap();
        let (timely, late) = (terminal.attach("timely").unwrap(), terminal.attach("late").unwrap());
        for _ in 3..MAX_ATTACHMENTS {
            terminal.attach("filler").unwrap();
        }
        *now.lock().unwrap() += LEASE;
        assert!(terminal.attach("full").is_err());
        let _timely = terminal.open_stream(&timely, None).unwrap();
        *now.lock().unwrap() += Duration::from_millis(1);
        let expired = terminal.open_stream(&late, None).map(drop).unwrap_err().to_string();
        assert_eq!(expired, "attachment expired or disconnected");
        terminal.attach("room again").unwrap();
        terminal.check_attachment(&watching).unwrap();
        terminal.check_attachment(&timely).unwrap();
        service.shutdown().await;
    }

    #[tokio::test]
    async fn an_abrupt_exit_loses_no_output() {
        let service = service(None);
        for _ in 0..5 {
            let terminal = new(&service);
            let aid = terminal.attach("me").unwrap();
            let _stream = terminal.open_stream(&aid, None).unwrap();
            terminal.control(&aid, "acquire").unwrap();
            terminal.input(&aid, 1, b"head -c 500000 /dev/zero | tr '\\0' Q; printf 'E%sD' N; kill -9 $$\n").unwrap();
            tokio::time::timeout(Duration::from_secs(10), terminal.finished.subscribe().wait_for(|d| *d))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(terminal.metadata()["signal"], 9);
            let aid = terminal.attach("after").unwrap();
            let replay = terminal.open_stream(&aid, Some(0)).unwrap();
            let output: Vec<u8> = replay
                .replay
                .iter()
                .filter(|frame| frame["type"] == "output")
                .flat_map(|frame| BASE64.decode(frame["data"].as_str().unwrap()).unwrap())
                .collect();
            let tail = String::from_utf8_lossy(&output[output.len().saturating_sub(40)..]).into_owned();
            // The echoed command holds lone `Q`s, so count the one long run.
            let run = output.split(|b| *b != b'Q').map(<[u8]>::len).max();
            assert_eq!(run, Some(500_000), "{tail}");
            assert!(tail.ends_with("QEND"), "{tail}");
        }
        service.shutdown().await;
    }

    #[tokio::test]
    async fn exit_status_discard_and_rows_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let first = service(Some(Connection::open(&path).unwrap()));
        let terminal = new(&first);
        let aid = terminal.attach("me").unwrap();
        let mut stream = terminal.open_stream(&aid, None).unwrap();
        terminal.control(&aid, "acquire").unwrap();
        terminal.input(&aid, 1, b"head -c 3000000 /dev/zero | tr '\\0' a; exit 7\n").unwrap();
        tokio::time::timeout(Duration::from_secs(10), terminal.finished.subscribe().wait_for(|d| *d))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(terminal.metadata()["exit_code"], 7);
        assert!(terminal.floor() > 1);
        // The reader did not keep up with 256 queued frames, so it was revoked.
        while stream.next().await.is_some() {}
        let aid = terminal.attach("me").unwrap();
        let replay = terminal.open_stream(&aid, Some(0)).unwrap();
        assert_eq!(replay.gap.as_ref().unwrap()["floor"], terminal.floor());
        assert_eq!(replay.replay.last().unwrap()["type"], "exit");
        first.rename(&terminal.id, &json!("  build  ")).unwrap();
        assert!(first.rename(&terminal.id, &json!("a\u{7}")).is_err());
        let running = new(&first);
        let second = service(Some(Connection::open(&path).unwrap()));
        let rows = second.list("p").unwrap();
        assert_eq!(rows[0]["name"], "build");
        assert_eq!((rows[1]["status"].as_str(), rows[1]["reason"].as_str()), (Some("ended"), Some("core_restart")));
        first.shutdown().await;
        assert_eq!(second.dismiss(&running.id).await.unwrap()["status"], "closed");
    }
}
