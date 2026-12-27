//! Minimal ACP v1 stdio JSON-RPC transport for the Antigravity external worker (`workers/acp.py`).
//!
//! Transport only: it owns one child process, frames NDJSON, correlates requests with responses, forwards
//! notifications and answers client-side requests such as permission prompts.

use std::collections::HashMap;
use std::future::Future;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use nx_base::compat::py_repr;
use nx_base::json::{PyOptions, loads, py_dumps};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::base::{
    BoundedLines, MAX_DIAGNOSTIC_BYTES, MAX_DIAGNOSTIC_CHARS, OwnedProc, WorkerError, child_env, diagnostic_text, head,
};

pub const PROTOCOL_VERSION: i64 = 1;
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_STREAM_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_QUEUED_NOTIFICATIONS: usize = 1024;
pub const MAX_INBOUND_REQUESTS: usize = 64;
const EXIT_GRACE: Duration = Duration::from_secs(10);
const EOF_GRACE: Duration = Duration::from_secs(2);
const STDERR_GRACE: Duration = Duration::from_millis(200);
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const REQUEST_CANCELLED: i64 = -32800;

#[derive(Clone, Debug, PartialEq)]
pub enum AcpError {
    /// The agent process could not be started, closed its pipes or exited.
    Process(String),
    /// The agent violated the expected JSON-RPC/ACP framing.
    Protocol(String),
    /// A request produced no response before its caller-supplied timeout.
    Timeout(String),
    /// A JSON-RPC error response, with the remote fields kept for callers.
    Response { method: String, code: i64, message: String, data: Box<Value> },
    /// A callback failed.
    Callback(String),
    /// Refused input (Python `ValueError`).
    Invalid(String),
}

impl std::fmt::Display for AcpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Response { method, code, message, .. } => {
                write!(f, "ACP {} failed ({code}): {message}", safe_text(method, 100))
            }
            Self::Process(text)
            | Self::Protocol(text)
            | Self::Timeout(text)
            | Self::Callback(text)
            | Self::Invalid(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for AcpError {}

pub(crate) fn safe_text(value: &str, limit: usize) -> String {
    head(&diagnostic_text(value.as_bytes()), limit)
}

/// A `session/request_permission` result; `None` asks for the cancelled outcome.
pub fn permission_outcome(option_id: Option<&str>) -> Value {
    match option_id {
        None => json!({"outcome": {"outcome": "cancelled"}}),
        Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
    }
}

/// Why a client request handler failed.
#[derive(Clone, Debug)]
pub enum HandlerError {
    /// The input was refused (answered as invalid params).
    Invalid(String),
    /// The handler broke (answered as an internal error, naming the failure).
    Failed(String),
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
pub type MessageCallback = Arc<dyn Fn(Vec<u8>) -> BoxFuture<Result<(), WorkerError>> + Send + Sync>;
pub type NotificationCallback = Arc<dyn Fn(String, Value) -> BoxFuture<Result<(), WorkerError>> + Send + Sync>;
/// Returns the chosen outcome object, or `None` for the cancelled outcome.
pub type PermissionHandler = Arc<dyn Fn(Value) -> BoxFuture<Result<Option<Value>, HandlerError>> + Send + Sync>;
pub type RequestHandler = Arc<dyn Fn(Value) -> BoxFuture<Result<Value, HandlerError>> + Send + Sync>;

pub struct AcpOptions {
    pub executable: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The source of the allowlisted child environment; `None` is this process's.
    pub environ: Option<HashMap<String, String>>,
    pub on_message: Option<MessageCallback>,
    pub on_notification: Option<NotificationCallback>,
    pub on_permission: Option<PermissionHandler>,
    pub request_handlers: HashMap<String, RequestHandler>,
    pub message_limit: usize,
    pub stream_limit: usize,
    pub max_queued_notifications: usize,
    pub max_inbound_requests: usize,
}

impl AcpOptions {
    pub fn new(executable: impl Into<String>, args: &[&str], cwd: &Path) -> Self {
        Self {
            executable: executable.into(),
            args: args.iter().map(|&a| a.to_owned()).collect(),
            cwd: cwd.to_path_buf(),
            environ: None,
            on_message: None,
            on_notification: None,
            on_permission: None,
            request_handlers: HashMap::new(),
            message_limit: MAX_MESSAGE_BYTES,
            stream_limit: MAX_STREAM_BYTES,
            max_queued_notifications: MAX_QUEUED_NOTIFICATIONS,
            max_inbound_requests: MAX_INBOUND_REQUESTS,
        }
    }
}

/// Counts one inbound request until dropped.
struct Unanswered(Arc<AtomicUsize>);

impl Unanswered {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for Unanswered {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Pending {
    method: String,
    reply: oneshot::Sender<Result<Value, AcpError>>,
}

struct Inner {
    options: AcpOptions,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    /// Keyed by the id's JSON text, so `1` and `"1"` stay distinct.
    pending: Mutex<HashMap<String, Pending>>,
    failure: Mutex<Option<AcpError>>,
    notes: Mutex<Vec<String>>,
    stderr: Mutex<Vec<u8>>,
    inbound: Mutex<JoinSet<()>>,
    /// Inbound requests with no answer yet. Not the size of `inbound`: its task is still writing an answer when the
    /// agent may already have read it and finished the prompt.
    unanswered: Arc<AtomicUsize>,
    closed: AtomicBool,
    stop: CancellationToken,
    exit: watch::Sender<Option<i32>>,
    reader_done: watch::Sender<bool>,
    stderr_done: watch::Sender<bool>,
    queued: watch::Sender<usize>,
    notifications: mpsc::UnboundedSender<(String, Value)>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn request_id(value: &Value) -> Result<String, AcpError> {
    let valid = value.is_i64() || value.is_u64() || value.as_str().is_some_and(|s| !s.is_empty());
    if valid {
        Ok(value.to_string())
    } else {
        Err(AcpError::Protocol("ACP request id must be an integer or a non-empty string".into()))
    }
}

fn valid_params(params: &Value) -> bool {
    matches!(params, Value::Null | Value::Object(_) | Value::Array(_))
}

fn message(method: &str, id: Option<i64>, params: Value) -> Value {
    let mut out = Map::new();
    out.insert("jsonrpc".into(), "2.0".into());
    if let Some(id) = id {
        out.insert("id".into(), id.into());
    }
    out.insert("method".into(), method.into());
    if !params.is_null() {
        out.insert("params".into(), params);
    }
    Value::Object(out)
}

impl Inner {
    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn note(&self, text: String) {
        let mut notes = lock(&self.notes);
        if !notes.contains(&text) {
            notes.push(text);
        }
    }

    fn fail_pending(&self, error: &AcpError) {
        let pending: Vec<Pending> = lock(&self.pending).drain().map(|(_, p)| p).collect();
        for entry in pending {
            // A dropped receiver is a request nobody waits for.
            let _ = entry.reply.send(Err(error.clone()));
        }
    }

    fn fail(&self, error: AcpError) {
        let first = lock(&self.failure).get_or_insert(error).clone();
        self.fail_pending(&first);
        if self.exit.borrow().is_none() && !self.closed() {
            self.stop.cancel();
        }
    }

    fn check_running(&self) -> Result<(), AcpError> {
        let failure = lock(&self.failure).clone();
        if self.closed() {
            return Err(failure.unwrap_or_else(|| AcpError::Process("ACP client is not running".into())));
        }
        if let Some(failure) = failure {
            return Err(failure);
        }
        if let Some(code) = *self.exit.borrow() {
            let error = AcpError::Process(format!("ACP agent exited with code {code}"));
            self.fail(error.clone());
            return Err(error);
        }
        Ok(())
    }

    async fn write(&self, message: &Value) -> Result<(), AcpError> {
        self.check_running()?;
        let mut payload = py_dumps(message, &PyOptions::compact().unicode()).into_bytes();
        if payload.len() > self.options.message_limit {
            return Err(AcpError::Invalid(format!(
                "ACP message exceeds {} bytes; refusing to truncate",
                self.options.message_limit
            )));
        }
        payload.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        self.check_running()?;
        let written = match stdin.as_mut() {
            Some(pipe) => match pipe.write_all(&payload).await {
                Ok(()) => pipe.flush().await,
                Err(error) => Err(error),
            },
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        written.map_err(|cause| {
            let error = AcpError::Process(format!("ACP agent closed stdin ({})", cause.kind()));
            self.fail(error.clone());
            error
        })
    }

    async fn answer_error(&self, id: Value, code: i64, text: &str) {
        let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": safe_text(text, 300)}});
        if let Err(error) = self.write(&reply).await {
            tracing::debug!("ACP error reply was not sent: {error}");
        }
    }

    async fn answer_request(self: Arc<Self>, method: String, id: Value, params: Value, open: Unanswered) {
        let result = if let Some(handler) = self.options.request_handlers.get(&method) {
            handler(params).await
        } else if !params.is_object() {
            Err(HandlerError::Invalid("session/request_permission params must be an object".into()))
        } else if let Some(handler) = &self.options.on_permission {
            handler(params).await.map(|choice| choice.unwrap_or_else(|| permission_outcome(None)))
        } else {
            self.note(
                "session/request_permission was answered cancelled because no permission callback is configured".into(),
            );
            Ok(permission_outcome(None))
        };
        let name = py_repr(&safe_text(&method, 100));
        // Before the write: the agent can act on the answer as soon as its last byte is in the pipe.
        drop(open);
        let failure = match result {
            Ok(result) => match self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result})).await {
                Ok(()) => None,
                Err(AcpError::Invalid(text)) => Some(HandlerError::Invalid(text)),
                Err(_) => None,
            },
            Err(error) => Some(error),
        };
        match failure {
            None => {}
            Some(HandlerError::Invalid(text)) => {
                self.note(format!("client handler for {name} rejected its input"));
                self.answer_error(id, INVALID_PARAMS, &format!("invalid params for {method}: {text}")).await;
            }
            Some(HandlerError::Failed(kind)) => {
                self.note(format!("client handler for {name} failed ({kind})"));
                self.answer_error(id, INTERNAL_ERROR, &format!("client handler for {method} failed ({kind})")).await;
            }
        }
    }

    fn dispatch_request(self: &Arc<Self>, method: &str, id: Value, params: Value) {
        let mut inbound = lock(&self.inbound);
        while inbound.try_join_next().is_some() {}
        let inner = Arc::clone(self);
        let open = Unanswered::new(&self.unanswered);
        let name = safe_text(method, 100);
        if method != "session/request_permission" && !self.options.request_handlers.contains_key(method) {
            self.note(format!("unsupported client request {} was answered with method not found", py_repr(&name)));
            let text = format!("method {method} is not supported");
            inbound.spawn(async move {
                drop(open);
                inner.answer_error(id, METHOD_NOT_FOUND, &text).await;
            });
        } else if inbound.len() >= self.options.max_inbound_requests {
            inbound.spawn(async move {
                drop(open);
                inner.answer_error(id, INTERNAL_ERROR, "client inbound request limit reached").await;
            });
        } else {
            inbound.spawn(inner.answer_request(method.to_owned(), id, params, open));
        }
    }

    fn dispatch(self: &Arc<Self>, incoming: Value) -> Result<(), AcpError> {
        let protocol = |text: &str| Err(AcpError::Protocol(text.into()));
        let Value::Object(mut incoming) = incoming else { return protocol("ACP message was not a JSON object") };
        if incoming.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return protocol("ACP message did not declare JSON-RPC 2.0");
        }
        if let Some(method) = incoming.get("method") {
            let Some(method) = method.as_str().filter(|m| !m.is_empty() && !m.contains('\0')).map(str::to_owned) else {
                return protocol("ACP message had an invalid method");
            };
            let answered = incoming.contains_key("result") || incoming.contains_key("error");
            let id = incoming.remove("id");
            let params = incoming.remove("params").unwrap_or(Value::Null);
            let Some(id) = id else {
                if method == "$/cancel_request" {
                    self.cancel_request(&params);
                } else if !valid_params(&params) {
                    return protocol("ACP notification had invalid params");
                } else if *self.queued.borrow() >= self.options.max_queued_notifications {
                    self.fail(AcpError::Protocol(
                        "ACP notification backlog limit reached; later updates were not retained".into(),
                    ));
                } else {
                    self.queued.send_modify(|n| *n += 1);
                    if self.notifications.send((method, params)).is_err() {
                        self.queued.send_replace(0);
                    }
                }
                return Ok(());
            };
            if answered {
                return protocol("ACP request also contained a response field");
            }
            if !valid_params(&params) {
                return protocol("ACP request had invalid params");
            }
            request_id(&id)?;
            self.dispatch_request(&method, id, params);
            return Ok(());
        }
        let Some(id) = incoming.remove("id") else {
            return protocol("ACP message was neither a request, response nor notification");
        };
        let key = request_id(&id)?;
        let result = incoming.remove("result");
        let error = incoming.remove("error");
        if result.is_some() == error.is_some() {
            return protocol("ACP response must contain exactly one of result or error");
        }
        let Some(pending) = lock(&self.pending).remove(&key) else {
            let shown = id.as_str().map_or_else(|| id.to_string(), str::to_owned);
            self.note(format!("ignored a response for unknown request id {}", py_repr(&safe_text(&shown, 100))));
            return Ok(());
        };
        let reply = match error {
            None => Ok(result.unwrap_or(Value::Null)),
            Some(error) => {
                if !error.is_object() {
                    return protocol("ACP error response was not an object");
                }
                let (Some(code), Some(text)) = (error["code"].as_i64(), error["message"].as_str()) else {
                    return protocol("ACP error response lacked an integer code or string message");
                };
                Err(AcpError::Response {
                    method: pending.method,
                    code,
                    message: safe_text(text, 500),
                    data: Box::new(error["data"].clone()),
                })
            }
        };
        // A dropped receiver is a request nobody waits for.
        let _ = pending.reply.send(reply);
        Ok(())
    }

    fn cancel_request(&self, params: &Value) {
        let Ok(key) = request_id(&params["requestId"]) else { return };
        if let Some(pending) = lock(&self.pending).remove(&key) {
            let error = AcpError::Response {
                method: pending.method,
                code: REQUEST_CANCELLED,
                message: "Request cancelled".into(),
                data: Box::new(Value::Null),
            };
            let _ = pending.reply.send(Err(error));
        }
    }

    async fn read(self: Arc<Self>, stdout: ChildStdout) {
        let mut lines = BoundedLines::new(stdout, self.options.message_limit, self.options.stream_limit);
        let failure = loop {
            let raw = match lines.next().await {
                Ok(Some(raw)) => raw,
                Ok(None) => break None,
                Err(error) => break Some(AcpError::Protocol(error.to_string())),
            };
            if let Some(callback) = &self.options.on_message
                && let Err(error) = callback(raw.clone()).await
            {
                break Some(AcpError::Callback(format!("ACP raw message callback failed ({error})")));
            }
            let parsed = std::str::from_utf8(&raw).ok().and_then(|text| loads(text).ok());
            let Some(parsed) = parsed else {
                break Some(AcpError::Protocol("ACP agent sent malformed JSON; the stream was not interpreted".into()));
            };
            if let Err(error) = self.dispatch(parsed) {
                break Some(error);
            }
        };
        if let Some(failure) = failure {
            self.fail(failure);
        }
        if !self.closed() && lock(&self.failure).is_none() {
            let detail = self.exit.borrow().map(|c| format!(" (exit code {c})")).unwrap_or_default();
            self.fail(AcpError::Process(format!("ACP agent closed its output{detail}")));
        }
        self.reader_done.send_replace(true);
    }

    async fn drain_stderr(self: Arc<Self>, mut stderr: ChildStderr) {
        let mut chunk = [0; 4096];
        // Stderr is diagnostic; a read failure must not fail the transport.
        while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
            let mut tail = lock(&self.stderr);
            tail.extend_from_slice(&chunk[..read]);
            if tail.len() > MAX_DIAGNOSTIC_BYTES {
                let excess = tail.len() - MAX_DIAGNOSTIC_BYTES;
                tail.drain(..excess);
                self.note(format!("stderr clipped to its last {} KiB", MAX_DIAGNOSTIC_BYTES / 1024));
            }
        }
        self.stderr_done.send_replace(true);
    }

    async fn notify_loop(self: Arc<Self>, mut queue: mpsc::UnboundedReceiver<(String, Value)>) {
        while let Some((method, params)) = queue.recv().await {
            if let Some(callback) = &self.options.on_notification
                && let Err(error) = callback(method, params).await
            {
                self.fail(AcpError::Callback(format!("ACP notification callback failed ({error})")));
                break;
            }
            self.queued.send_modify(|n| *n = n.saturating_sub(1));
        }
        self.queued.send_replace(0);
    }

    /// Own the process: reap it when it exits, stop it when asked. Aborting this task kills the group.
    async fn leader(self: Arc<Self>, mut process: OwnedProc) {
        let status = tokio::select! {
            status = process.child().wait() => status.ok(),
            () = self.stop.cancelled() => {
                if let Err(error) = process.stop().await {
                    tracing::warn!("ACP agent did not stop: {error}");
                }
                process.exited()
            }
        };
        let Some(status) = status else { return };
        let code = status.code().unwrap_or_else(|| -status.signal().unwrap_or(0));
        self.exit.send_replace(Some(code));
        if self.closed() {
            return;
        }
        let mut reader = self.reader_done.subscribe();
        if tokio::time::timeout(EXIT_GRACE, reader.wait_for(|done| *done)).await.is_err() {
            self.fail(AcpError::Process(format!("ACP agent exited with code {code} but its output remained open")));
        }
    }
}

/// One ACP agent process speaking JSON-RPC 2.0 over stdin/stdout. Every inbound line reaches `on_message` exactly
/// as received, before parsing. Notifications run in order on their own task and inbound requests on their own
/// tasks, so both may issue client requests without deadlocking the reader. Dropping the client kills the group.
pub struct AcpClient {
    inner: Arc<Inner>,
    tasks: tokio::sync::Mutex<Vec<JoinHandle<()>>>,
    aborts: Vec<tokio::task::AbortHandle>,
    pid: i32,
    ids: AtomicI64,
}

impl AcpClient {
    /// Spawn the agent in its own process group and begin reading its streams.
    pub fn start(mut options: AcpOptions) -> Result<Self, AcpError> {
        let invalid = |text: &str| AcpError::Invalid(text.into());
        if options.executable.is_empty() || options.executable.contains('\0') {
            return Err(invalid("ACP executable must be a non-empty path or name"));
        }
        if options.args.iter().any(|a| a.contains('\0')) {
            return Err(invalid("ACP arguments must be strings without NUL"));
        }
        options.cwd =
            std::fs::canonicalize(&options.cwd).map_err(|_| invalid("ACP cwd must be an existing directory"))?;
        if !options.cwd.is_dir() {
            return Err(invalid("ACP cwd must be a directory"));
        }
        for (name, value) in [
            ("message_limit", options.message_limit),
            ("stream_limit", options.stream_limit),
            ("max_queued_notifications", options.max_queued_notifications),
            ("max_inbound_requests", options.max_inbound_requests),
        ] {
            if value == 0 {
                return Err(invalid(&format!("ACP {name} must be a positive integer")));
            }
        }
        let mut argv = vec![options.executable.clone()];
        argv.extend(options.args.iter().cloned());
        let env = child_env(options.environ.as_ref());
        let could_not = |detail: String| {
            AcpError::Process(format!("could not start ACP agent {}: {detail}", py_repr(&options.executable)))
        };
        let mut process = OwnedProc::piped(&argv, &options.cwd, &env).map_err(|e| could_not(e.kind().to_string()))?;
        let child = process.child();
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(could_not("missing pipes".into()));
        };
        let pid = process.pid().unwrap_or_default();
        let (notifications, queue) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            options,
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            pending: Mutex::default(),
            failure: Mutex::default(),
            notes: Mutex::default(),
            stderr: Mutex::default(),
            inbound: Mutex::default(),
            unanswered: Arc::default(),
            closed: AtomicBool::new(false),
            stop: CancellationToken::new(),
            exit: watch::Sender::new(None),
            reader_done: watch::Sender::new(false),
            stderr_done: watch::Sender::new(false),
            queued: watch::Sender::new(0),
            notifications,
        });
        let tasks = vec![
            tokio::spawn(Arc::clone(&inner).read(stdout)),
            tokio::spawn(Arc::clone(&inner).drain_stderr(stderr)),
            tokio::spawn(Arc::clone(&inner).notify_loop(queue)),
            tokio::spawn(Arc::clone(&inner).leader(process)),
        ];
        let aborts = tasks.iter().map(JoinHandle::abort_handle).collect();
        Ok(Self { inner, tasks: tokio::sync::Mutex::new(tasks), aborts, pid, ids: AtomicI64::new(1) })
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn exit_code(&self) -> Option<i32> {
        *self.inner.exit.borrow()
    }

    /// Sanitized, clipped stderr tail; credentials in labelled fields are redacted.
    pub fn diagnostics(&self) -> String {
        head(&diagnostic_text(&lock(&self.inner.stderr)), MAX_DIAGNOSTIC_CHARS)
    }

    /// Inbound requests (permission, fs, terminal) that have not been answered yet.
    pub fn pending_inbound(&self) -> usize {
        self.inner.unanswered.load(Ordering::SeqCst)
    }

    pub fn notes(&self) -> Vec<String> {
        lock(&self.inner.notes).clone()
    }

    pub fn failure(&self) -> Option<AcpError> {
        lock(&self.inner.failure).clone()
    }

    /// Send ACP initialize with protocol version 1 and require that version back.
    pub async fn initialize(&self, client_capabilities: Value, timeout: Option<Duration>) -> Result<Value, AcpError> {
        let params = json!({"protocolVersion": PROTOCOL_VERSION, "clientCapabilities": client_capabilities});
        let result = self.request("initialize", params, timeout).await?;
        if result["protocolVersion"].as_i64() != Some(PROTOCOL_VERSION) {
            let error = AcpError::Protocol(format!("ACP agent did not negotiate protocol version {PROTOCOL_VERSION}"));
            self.inner.fail(error.clone());
            return Err(error);
        }
        Ok(result)
    }

    fn check(method: &str, params: &Value) -> Result<(), AcpError> {
        if method.is_empty() || method.contains('\0') {
            return Err(AcpError::Invalid("ACP method must be a non-empty string without NUL".into()));
        }
        if !valid_params(params) {
            return Err(AcpError::Invalid("ACP params must be an object, an array or None".into()));
        }
        Ok(())
    }

    /// Send a request and return its result, or the correlated failure. `Value::Null` params are omitted.
    /// A timeout, or dropping the future, sends `$/cancel_request`.
    pub async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, AcpError> {
        struct Forget<'a>(&'a Arc<Inner>, i64);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                if lock(&self.0.pending).remove(&self.1.to_string()).is_some()
                    && let Ok(runtime) = tokio::runtime::Handle::try_current()
                {
                    let (inner, id) = (Arc::clone(self.0), self.1);
                    runtime.spawn(async move {
                        let cancel = message("$/cancel_request", None, json!({"requestId": id}));
                        if let Err(error) = inner.write(&cancel).await {
                            tracing::debug!("ACP cancel was not sent: {error}");
                        }
                    });
                }
            }
        }
        Self::check(method, &params)?;
        self.inner.check_running()?;
        let id = self.ids.fetch_add(1, Ordering::SeqCst);
        let (reply, response) = oneshot::channel();
        lock(&self.inner.pending).insert(id.to_string(), Pending { method: method.to_owned(), reply });
        if let Err(error) = self.inner.write(&message(method, Some(id), params)).await {
            lock(&self.inner.pending).remove(&id.to_string());
            return Err(error);
        }
        let _forget = Forget(&self.inner, id);
        let response = match timeout {
            None => response.await,
            Some(limit) => tokio::time::timeout(limit, response).await.map_err(|_| {
                AcpError::Timeout(format!(
                    "ACP request {} timed out after {}s",
                    py_repr(&safe_text(method, 100)),
                    limit.as_secs_f64()
                ))
            })?,
        };
        response.unwrap_or_else(|_| Err(AcpError::Process("ACP client was closed".into())))
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), AcpError> {
        Self::check(method, &params)?;
        self.inner.write(&message(method, None, params)).await
    }

    /// Wait until every notification delivered so far has reached its callback.
    pub async fn flush_notifications(&self) {
        let mut queued = self.inner.queued.subscribe();
        // The sender lives in `inner`, so the wait cannot fail.
        let _ = queued.wait_for(|n| *n == 0).await;
    }

    /// Stop the owned process group and tasks. Safe to call more than once.
    pub async fn close(&self) {
        let inner = &self.inner;
        inner.closed.store(true, Ordering::SeqCst);
        let closed = AcpError::Process("ACP client was closed".into());
        inner.fail_pending(&closed);
        lock(&inner.failure).get_or_insert(closed);
        let mut tasks = self.tasks.lock().await;
        // ACP agents are expected to exit cleanly when stdin reaches EOF; give that a bounded chance before
        // escalating to process signals. A writer stuck on a full pipe is released by the stop.
        if let Ok(mut stdin) = tokio::time::timeout(EOF_GRACE, inner.stdin.lock()).await {
            stdin.take();
        }
        let mut exit = inner.exit.subscribe();
        if tokio::time::timeout(EOF_GRACE, exit.wait_for(Option::is_some)).await.is_err() {
            inner.stop.cancel();
            if tokio::time::timeout(Duration::from_secs(5), exit.wait_for(Option::is_some)).await.is_err() {
                tracing::warn!("ACP agent {} did not exit", self.pid);
            }
        }
        let mut stderr = inner.stderr_done.subscribe();
        // A descendant may keep stderr open; its tail is then whatever arrived.
        let _ = tokio::time::timeout(STDERR_GRACE, stderr.wait_for(|done| *done)).await;
        let mut inbound = std::mem::take(&mut *lock(&inner.inbound));
        inbound.shutdown().await;
        for task in tasks.drain(..) {
            task.abort();
            // Aborted tasks report cancellation, which is the intent.
            let _ = task.await;
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        lock(&self.inner.inbound).abort_all();
        for task in &self.aborts {
            task.abort();
        }
    }
}
