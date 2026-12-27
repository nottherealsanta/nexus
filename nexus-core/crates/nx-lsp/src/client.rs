//! A small standalone LSP client: JSON-RPC 2.0 over a language server's stdio.
//!
//! It owns the child process group and exposes what the manager needs: start/initialize/shutdown, pid and
//! process-group ownership, an exit signal, progress and server-status notifications, and document
//! open/change/close. It does not find executables, choose roots or manage idle time.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub const METHOD_NOT_FOUND: i64 = -32601;
pub const CONTENT_MODIFIED: i64 = -32801;

pub const ENCODINGS: [&str; 3] = ["utf-16", "utf-8", "utf-32"];
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_MESSAGE_BYTES: i64 = 64 * 1024 * 1024;
pub const DEFAULT_STDERR_LIMIT: usize = 64 * 1024;
const DECODE_THREAD_THRESHOLD: usize = 256 * 1024;
const ENCODE_THREAD_THRESHOLD: usize = 256 * 1024;

pub fn default_client_capabilities() -> Value {
    json!({
        "workspace": {
            "configuration": true,
            "workspaceFolders": true,
            "didChangeConfiguration": {"dynamicRegistration": true},
            "diagnostics": {"refreshSupport": true},
        },
        "textDocument": {
            "synchronization": {
                "dynamicRegistration": true,
                "willSave": false,
                "willSaveWaitUntil": false,
                "didSave": false,
            },
            "publishDiagnostics": {"relatedInformation": true, "versionSupport": true},
            "diagnostic": {"dynamicRegistration": true, "relatedDocumentSupport": true},
        },
        "window": {"workDoneProgress": true},
        "general": {"positionEncodings": ENCODINGS},
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum LspError {
    /// The server process exited or could not be started.
    Process(String),
    /// A request did not receive a response in time.
    Timeout(String),
    /// The server sent output that is not valid LSP JSON-RPC framing.
    Protocol(String),
    /// The server answered a request with a JSON-RPC error object.
    JsonRpc { code: Option<i64>, message: String, data: Value },
    /// Misuse of the client.
    Other(String),
}

impl std::fmt::Display for LspError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Process(m) | Self::Timeout(m) | Self::Protocol(m) | Self::Other(m) => f.write_str(m),
            Self::JsonRpc { code, message, .. } => match code {
                Some(code) => write!(f, "JSON-RPC error {code}: {message}"),
                None => write!(f, "JSON-RPC error None: {message}"),
            },
        }
    }
}

impl std::error::Error for LspError {}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The tail of a byte stream, capped at `limit` bytes, with the dropped count kept.
#[derive(Debug, Default)]
pub struct BoundedLog {
    pub limit: usize,
    data: Vec<u8>,
    pub dropped: usize,
}

impl BoundedLog {
    pub fn new(limit: usize) -> Self {
        Self { limit, data: Vec::new(), dropped: 0 }
    }

    pub fn append(&mut self, chunk: &[u8]) {
        if chunk.len() >= self.limit {
            self.dropped += self.data.len() + chunk.len() - self.limit;
            self.data = chunk[chunk.len() - self.limit..].to_vec();
            return;
        }
        self.data.extend_from_slice(chunk);
        let excess = self.data.len().saturating_sub(self.limit);
        if excess > 0 {
            self.dropped += excess;
            self.data.drain(..excess);
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.data).into_owned()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

// --- positions and paths ----------------------------------------------------------------------------------------

fn units(c: char, encoding: &str) -> usize {
    match encoding {
        "utf-16" => c.len_utf16(),
        "utf-8" => c.len_utf8(),
        _ => 1,
    }
}

/// `(start, end)` character offsets of every line, the end excluding `\n` and a `\r` before it.
fn line_bounds(chars: &[char]) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut start = 0;
    let end_of = |start: usize, mut end: usize| {
        if end > start && chars[end - 1] == '\r' {
            end -= 1;
        }
        (start, end)
    };
    for (index, c) in chars.iter().enumerate() {
        if *c == '\n' {
            lines.push(end_of(start, index));
            start = index + 1;
        }
    }
    lines.push(end_of(start, chars.len()));
    lines
}

fn position(chars: &[char], lines: &[(usize, usize)], offset: usize, encoding: &str) -> Value {
    let offset = offset.min(chars.len());
    let line = lines.partition_point(|(start, _)| *start <= offset).saturating_sub(1);
    let (start, end) = lines[line];
    let character: usize = chars[start..offset.min(end)].iter().map(|c| units(*c, encoding)).sum();
    json!({"line": line, "character": character})
}

/// Convert a character offset to an LSP `{"line", "character"}` position in `encoding` units.
pub fn position_from_offset(text: &str, offset: usize, encoding: &str) -> Value {
    let chars: Vec<char> = text.chars().collect();
    position(&chars, &line_bounds(&chars), offset, encoding)
}

/// Convert an LSP position in `encoding` units to a character offset, clamped to the line.
pub fn offset_from_position(text: &str, position: &Value, encoding: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let lines = line_bounds(&chars);
    let line = position.get("line").and_then(Value::as_i64).unwrap_or(0).max(0) as usize;
    let Some(&(start, end)) = lines.get(line) else { return chars.len() };
    let wanted = position.get("character").and_then(Value::as_i64).unwrap_or(0);
    if wanted <= 0 {
        return start;
    }
    let (mut used, mut index) = (0usize, start);
    while index < end {
        let size = units(chars[index], encoding);
        if used + size > wanted as usize {
            break;
        }
        used += size;
        index += 1;
    }
    index
}

/// An LSP range for two character offsets in `text`.
pub fn range_from_offsets(text: &str, start: usize, end: usize, encoding: &str) -> Value {
    let (start, end) = if end < start { (end, start) } else { (start, end) };
    let chars: Vec<char> = text.chars().collect();
    let lines = line_bounds(&chars);
    json!({"start": position(&chars, &lines, start, encoding), "end": position(&chars, &lines, end, encoding)})
}

/// Python's `Path.resolve()`: absolute, symlinks followed, and a missing tail kept.
pub fn resolve(path: &Path) -> PathBuf {
    fn walk(out: &mut PathBuf, path: &Path, depth: usize) {
        for part in path.components() {
            match part {
                Component::Prefix(_) | Component::RootDir => *out = PathBuf::from("/"),
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(name) => {
                    out.push(name);
                    if depth < 40
                        && let Ok(target) = std::fs::read_link(&out)
                    {
                        out.pop();
                        walk(out, &target, depth + 1);
                    }
                }
            }
        }
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::from("/");
    walk(&mut out, &absolute, 0);
    out
}

pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in resolve(path).as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

pub fn uri_to_path(uri: &str) -> Result<PathBuf, LspError> {
    use std::os::unix::ffi::OsStringExt;
    let error = || LspError::Other(format!("not a file URI: {}", nx_base::compat::py_repr(uri)));
    let (scheme, rest) = uri.split_once(':').ok_or_else(error)?;
    if !scheme.eq_ignore_ascii_case("file") {
        return Err(error());
    }
    let rest = match rest.strip_prefix("//") {
        Some(rest) => rest.find('/').map_or("", |at| &rest[at..]),
        None => rest,
    };
    let path = rest.split(['?', '#']).next().unwrap_or("").as_bytes();
    let mut bytes = Vec::with_capacity(path.len());
    let mut at = 0;
    while at < path.len() {
        let hex = |i: usize| path.get(i).and_then(|b| (*b as char).to_digit(16));
        match (path[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                bytes.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, ..) => {
                bytes.push(byte);
                at += 1;
            }
        }
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

fn uri_for(path_or_uri: &str) -> String {
    if path_or_uri.contains("://") { path_or_uri.to_owned() } else { file_uri(Path::new(path_or_uri)) }
}

// --- the client -------------------------------------------------------------------------------------------------

type Callback<T> = Option<Box<dyn Fn(T) + Send + Sync>>;
type NotificationCallback = Option<Box<dyn Fn(&str, Option<&Value>) + Send + Sync>>;
type ProgressCallback = Option<Box<dyn Fn(&Value, &Value) + Send + Sync>>;
type DiagnosticsCallback = Option<Box<dyn Fn(&str, &[Value]) + Send + Sync>>;

/// Called from the reader task; they must not block.
#[derive(Default)]
pub struct Callbacks {
    pub on_notification: NotificationCallback,
    pub on_progress: ProgressCallback,
    pub on_server_status: Callback<Value>,
    pub on_diagnostics: DiagnosticsCallback,
    pub on_diagnostics_refresh: Option<Box<dyn Fn() + Send + Sync>>,
    pub on_exit: Callback<Option<i32>>,
}

pub struct ClientOptions {
    pub name: String,
    pub request_timeout: Duration,
    pub stderr_limit: usize,
    pub initialization_options: Value,
    pub settings: Map<String, Value>,
    pub position_encoding: String,
    pub callbacks: Callbacks,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            name: "language server".into(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            stderr_limit: DEFAULT_STDERR_LIMIT,
            initialization_options: Value::Null,
            settings: Map::new(),
            position_encoding: "utf-16".into(),
            callbacks: Callbacks::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Document {
    pub text: String,
    pub language_id: String,
    pub version: i64,
}

#[derive(Default)]
struct State {
    next_id: i64,
    pending: HashMap<i64, oneshot::Sender<Result<Value, LspError>>>,
    documents: HashMap<String, Document>,
    diagnostics: HashMap<String, Vec<Value>>,
    diagnostics_versions: HashMap<String, Option<i64>>,
    progress: Vec<(Value, Value)>,
    progress_tokens: Vec<Value>,
    server_status: Map<String, Value>,
    registrations: Vec<Value>,
    server_capabilities: Map<String, Value>,
    server_info: Map<String, Value>,
    settings: Map<String, Value>,
    position_encoding: String,
    protocol_error: Option<LspError>,
    initialized: bool,
}

struct Outgoing {
    message: Value,
    done: oneshot::Sender<Result<(), LspError>>,
}

struct Inner {
    name: String,
    request_timeout: Duration,
    initialization_options: Value,
    callbacks: Callbacks,
    state: Mutex<State>,
    stderr: Mutex<BoundedLog>,
    outbox: Mutex<Option<mpsc::UnboundedSender<Outgoing>>>,
    outbox_closed: AtomicBool,
    closing: AtomicBool,
    pid: Mutex<Option<i32>>,
    group_gone: AtomicBool,
    /// `Some(code)` once the process has been reaped.
    exit: watch::Sender<Option<i32>>,
    refresh: watch::Sender<u64>,
}

/// One language server process spoken to over stdio.
pub struct LspClient {
    argv: Vec<String>,
    cwd: PathBuf,
    env: Option<Vec<(String, String)>>,
    inner: Arc<Inner>,
    started: AtomicBool,
    closed: AtomicBool,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl LspClient {
    pub fn new(
        argv: Vec<String>,
        cwd: impl Into<PathBuf>,
        env: Option<Vec<(String, String)>>,
        options: ClientOptions,
    ) -> Self {
        let state = State {
            next_id: 1,
            settings: options.settings,
            position_encoding: options.position_encoding,
            ..State::default()
        };
        let inner = Inner {
            name: options.name,
            request_timeout: options.request_timeout,
            initialization_options: options.initialization_options,
            callbacks: options.callbacks,
            state: Mutex::new(state),
            stderr: Mutex::new(BoundedLog::new(options.stderr_limit)),
            outbox: Mutex::new(None),
            outbox_closed: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            pid: Mutex::new(None),
            group_gone: AtomicBool::new(false),
            exit: watch::Sender::new(None),
            refresh: watch::Sender::new(0),
        };
        Self {
            argv,
            cwd: cwd.into(),
            env,
            inner: Arc::new(inner),
            started: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
        }
    }

    /// Spawn the server in its own session and start reading its streams.
    pub async fn start(&self) -> Result<(), LspError> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(LspError::Other("LSP client already started".into()));
        }
        let fail = |error: String| {
            self.started.store(false, Ordering::SeqCst);
            LspError::Process(format!("could not start {}: {error}", self.inner.name))
        };
        let Some(program) = self.argv.first() else { return Err(fail("empty command".into())) };
        let mut command = Command::new(program);
        command.args(&self.argv[1..]).current_dir(&self.cwd);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(env) = &self.env {
            command.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
        }
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|e| fail(e.to_string()))?;
        *lock(&self.inner.pid) = child.id().map(|id| id as i32);
        let (Some(stdin), Some(stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(fail("no pipes".into()));
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        *lock(&self.inner.outbox) = Some(sender);
        let errors = self.inner.clone();
        let mut tasks = lock(&self.tasks);
        tasks.push(tokio::spawn(read_stdout(self.inner.clone(), stdout)));
        tasks.push(tokio::spawn(async move {
            let mut chunk = vec![0; 64 * 1024];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(n) => lock(&errors.stderr).append(&chunk[..n]),
                    Err(_) => {
                        lock(&errors.stderr).append(b"\n[stderr reader failed]\n");
                        break;
                    }
                }
            }
        }));
        tasks.push(tokio::spawn(write_loop(self.inner.clone(), stdin, receiver)));
        tasks.push(tokio::spawn(wait_process(self.inner.clone(), child)));
        Ok(())
    }

    pub fn pid(&self) -> Option<i32> {
        *lock(&self.inner.pid)
    }

    pub fn returncode(&self) -> Option<i32> {
        *self.inner.exit.borrow()
    }

    pub fn stderr_text(&self) -> String {
        lock(&self.inner.stderr).text()
    }

    pub fn stderr_len(&self) -> (usize, usize) {
        let log = lock(&self.inner.stderr);
        (log.len(), log.dropped)
    }

    pub fn protocol_error(&self) -> Option<LspError> {
        lock(&self.inner.state).protocol_error.clone()
    }

    pub fn initialized(&self) -> bool {
        lock(&self.inner.state).initialized
    }

    pub fn position_encoding(&self) -> String {
        lock(&self.inner.state).position_encoding.clone()
    }

    pub fn server_capabilities(&self) -> Map<String, Value> {
        lock(&self.inner.state).server_capabilities.clone()
    }

    pub fn server_info(&self) -> Map<String, Value> {
        lock(&self.inner.state).server_info.clone()
    }

    pub fn server_status(&self) -> Map<String, Value> {
        lock(&self.inner.state).server_status.clone()
    }

    pub fn registrations(&self) -> Vec<Value> {
        lock(&self.inner.state).registrations.clone()
    }

    pub fn progress(&self) -> Vec<(Value, Value)> {
        lock(&self.inner.state).progress.clone()
    }

    pub fn progress_tokens(&self) -> Vec<Value> {
        lock(&self.inner.state).progress_tokens.clone()
    }

    pub fn has_document(&self, uri: &str) -> bool {
        lock(&self.inner.state).documents.contains_key(uri)
    }

    pub fn document(&self, uri: &str) -> Option<Document> {
        lock(&self.inner.state).documents.get(uri).cloned()
    }

    /// The last published diagnostics of `uri` and the document version they were for.
    pub fn diagnostics(&self, uri: &str) -> Option<(Vec<Value>, Option<i64>)> {
        let state = lock(&self.inner.state);
        let items = state.diagnostics.get(uri)?.clone();
        Some((items, state.diagnostics_versions.get(uri).copied().flatten()))
    }

    /// Signal the server's whole process group (the client created it as leader).
    pub fn kill_process_group(&self, signal: i32) {
        self.inner.kill_group(signal);
    }

    /// Wait for the server process to exit and return its exit code.
    pub async fn wait_exit(&self) -> Option<i32> {
        let mut exit = self.inner.exit.subscribe();
        match exit.wait_for(Option::is_some).await {
            Ok(code) => *code,
            Err(_) => None,
        }
    }

    /// Send a notification; waiting for the write to drain is bounded by the timeout.
    pub async fn notify(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<(), LspError> {
        let limit = timeout.unwrap_or(self.inner.request_timeout);
        let mut message = json!({"jsonrpc": "2.0", "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
        self.inner.send(message, Instant::now() + limit).await
    }

    /// Send a request and await its result; one deadline covers send and response. On timeout, or when
    /// the future is dropped, `$/cancelRequest` is queued and never awaited by the caller.
    pub async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, LspError> {
        let limit = timeout.unwrap_or(self.inner.request_timeout);
        if !self.started.load(Ordering::SeqCst) || self.pid().is_none() {
            return Err(LspError::Process(format!("{} is not started", self.inner.name)));
        }
        let deadline = Instant::now() + limit;
        let (sender, receiver) = oneshot::channel();
        let id = {
            let mut state = lock(&self.inner.state);
            let id = state.next_id;
            state.next_id += 1;
            state.pending.insert(id, sender);
            id
        };
        let mut guard = CancelGuard { inner: &self.inner, id, armed: true };
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
        let timed_out = || LspError::Timeout(format!("{method} timed out after {}s", limit.as_secs_f64()));
        match self.inner.send(message, deadline).await {
            Ok(()) => {}
            Err(LspError::Timeout(_)) => return Err(timed_out()),
            Err(error) => {
                guard.armed = false;
                lock(&self.inner.state).pending.remove(&id);
                return Err(error);
            }
        }
        match tokio::time::timeout_at(deadline, receiver).await {
            Ok(result) => {
                guard.armed = false;
                result.unwrap_or_else(|_| Err(LspError::Process(format!("{} shut down", self.inner.name))))
            }
            Err(_) => Err(timed_out()),
        }
    }

    /// Run the initialize/initialized handshake and negotiate the position encoding.
    pub async fn initialize(
        &self,
        root_path: Option<&Path>,
        workspace_folders: &[PathBuf],
        capabilities: Option<Value>,
        timeout: Option<Duration>,
    ) -> Result<Value, LspError> {
        self.initialize_with(root_path.map(file_uri), root_path, workspace_folders, capabilities, timeout).await
    }

    pub async fn initialize_with(
        &self,
        root_uri: Option<String>,
        root_path: Option<&Path>,
        workspace_folders: &[PathBuf],
        capabilities: Option<Value>,
        timeout: Option<Duration>,
    ) -> Result<Value, LspError> {
        if self.initialized() {
            return Err(LspError::Other("LSP client already initialized".into()));
        }
        let mut params = json!({
            "processId": std::process::id(),
            "clientInfo": {"name": "nexus"},
            "capabilities": capabilities.unwrap_or_else(default_client_capabilities),
        });
        if let Some(uri) = root_uri {
            params["rootUri"] = uri.into();
        }
        if let Some(path) = root_path {
            params["rootPath"] = path.to_string_lossy().into_owned().into();
        }
        if !workspace_folders.is_empty() {
            params["workspaceFolders"] = workspace_folders
                .iter()
                .map(|folder| {
                    let name = resolve(folder).file_name().map(|n| n.to_string_lossy().into_owned());
                    json!({"uri": file_uri(folder), "name": name.unwrap_or_default()})
                })
                .collect();
        }
        if !self.inner.initialization_options.is_null() {
            params["initializationOptions"] = self.inner.initialization_options.clone();
        }
        let result = self.request("initialize", params, timeout).await?;
        if !result.is_object() {
            return Err(LspError::Protocol("initialize returned a non-object result".into()));
        }
        let capabilities = match result.get("capabilities") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => return Err(LspError::Protocol("initialize capabilities are not an object".into())),
        };
        {
            let mut state = lock(&self.inner.state);
            state.server_info = result.get("serverInfo").and_then(Value::as_object).cloned().unwrap_or_default();
            let encoding = capabilities.get("positionEncoding").filter(|v| !v.is_null()).cloned();
            state.server_capabilities = capabilities;
            if let Some(encoding) = encoding {
                let Some(known) = encoding.as_str().filter(|e| ENCODINGS.contains(e)) else {
                    return Err(LspError::Protocol(format!(
                        "server chose unsupported position encoding {}",
                        encoding.as_str().map_or_else(|| encoding.to_string(), nx_base::compat::py_repr)
                    )));
                };
                state.position_encoding = known.to_owned();
            }
            state.initialized = true;
        }
        self.notify("initialized", json!({}), None).await?;
        Ok(result)
    }

    /// Replace the settings returned for `workspace/configuration` requests.
    pub fn configure(&self, settings: Map<String, Value>) {
        lock(&self.inner.state).settings = settings;
    }

    pub async fn did_change_configuration(&self, settings: Option<Map<String, Value>>) -> Result<(), LspError> {
        if let Some(settings) = settings {
            self.configure(settings);
        }
        let settings = lock(&self.inner.state).settings.clone();
        self.notify("workspace/didChangeConfiguration", json!({"settings": settings}), None).await
    }

    // --- documents and diagnostics ----------------------------------------------------------------------------

    pub async fn open_document(
        &self,
        path: impl AsRef<Path>,
        text: &str,
        language_id: &str,
        version: i64,
    ) -> Result<String, LspError> {
        let uri = uri_for(&path.as_ref().to_string_lossy());
        let params = json!({"textDocument": {"uri": uri, "languageId": language_id, "version": version, "text": text}});
        self.notify("textDocument/didOpen", params, None).await?;
        let document = Document { text: text.to_owned(), language_id: language_id.to_owned(), version };
        lock(&self.inner.state).documents.insert(uri.clone(), document);
        Ok(uri)
    }

    /// Send a full didChange.
    pub async fn change_document(
        &self,
        path: impl AsRef<Path>,
        text: &str,
        version: Option<i64>,
    ) -> Result<(), LspError> {
        let uri = uri_for(&path.as_ref().to_string_lossy());
        let document = self.open_state(&uri)?;
        self.send_change(uri, document, vec![json!({"text": text})], text.to_owned(), version).await
    }

    /// Send a ranged didChange; `edits` are character offsets into the current text, applied in order.
    pub async fn edit_document(
        &self,
        path: impl AsRef<Path>,
        edits: &[(usize, usize, String)],
        version: Option<i64>,
    ) -> Result<(), LspError> {
        let uri = uri_for(&path.as_ref().to_string_lossy());
        let document = self.open_state(&uri)?;
        let encoding = self.position_encoding();
        let mut current: Vec<char> = document.text.chars().collect();
        let mut changes = Vec::new();
        for (start, end, replacement) in edits {
            let (start, end) = (*start, *end);
            if end < start || end > current.len() {
                return Err(LspError::Other(format!("edit offsets out of range: {start}..{end} in {}", current.len())));
            }
            let lines = line_bounds(&current);
            changes.push(json!({
                "range": {
                    "start": position(&current, &lines, start, &encoding),
                    "end": position(&current, &lines, end, &encoding),
                },
                "text": replacement,
            }));
            current.splice(start..end, replacement.chars());
        }
        self.send_change(uri, document, changes, current.into_iter().collect(), version).await
    }

    fn open_state(&self, uri: &str) -> Result<Document, LspError> {
        self.document(uri).ok_or_else(|| LspError::Other(format!("document is not open: {uri}")))
    }

    async fn send_change(
        &self,
        uri: String,
        document: Document,
        changes: Vec<Value>,
        text: String,
        version: Option<i64>,
    ) -> Result<(), LspError> {
        let version = version.unwrap_or(document.version + 1);
        let params = json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": changes});
        self.notify("textDocument/didChange", params, None).await?;
        let document = Document { text, language_id: document.language_id, version };
        lock(&self.inner.state).documents.insert(uri, document);
        Ok(())
    }

    pub async fn close_document(&self, path: impl AsRef<Path>) -> Result<(), LspError> {
        let uri = uri_for(&path.as_ref().to_string_lossy());
        self.notify("textDocument/didClose", json!({"textDocument": {"uri": uri}}), None).await?;
        lock(&self.inner.state).documents.remove(&uri);
        Ok(())
    }

    pub async fn pull_diagnostics(
        &self,
        path: impl AsRef<Path>,
        identifier: Option<&str>,
        previous_result_id: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<Value, LspError> {
        let mut params = json!({"textDocument": {"uri": uri_for(&path.as_ref().to_string_lossy())}});
        if let Some(identifier) = identifier {
            params["identifier"] = identifier.into();
        }
        if let Some(previous) = previous_result_id {
            params["previousResultId"] = previous.into();
        }
        let result = self.request("textDocument/diagnostic", params, timeout).await?;
        Ok(if result.is_object() { result } else { json!({"kind": "full", "items": result}) })
    }

    pub async fn workspace_diagnostics(
        &self,
        previous_result_ids: Option<Vec<Value>>,
        timeout: Option<Duration>,
    ) -> Result<Value, LspError> {
        let params = match previous_result_ids {
            Some(ids) => json!({"previousResultIds": ids}),
            None => json!({}),
        };
        let result = self.request("workspace/diagnostic", params, timeout).await?;
        Ok(if result.is_object() { result } else { json!({"items": []}) })
    }

    pub fn diagnostics_refresh_count(&self) -> u64 {
        *self.inner.refresh.borrow()
    }

    /// Wait until the server sends `workspace/diagnostic/refresh` after count `since`.
    pub async fn wait_for_diagnostics_refresh(
        &self,
        since: Option<u64>,
        timeout: Option<Duration>,
    ) -> Result<u64, LspError> {
        let mut refresh = self.inner.refresh.subscribe();
        let target = since.unwrap_or_else(|| *refresh.borrow());
        let wait = async { refresh.wait_for(|count| *count > target).await.map(|count| *count) };
        let result = match timeout {
            Some(limit) => tokio::time::timeout(limit, wait)
                .await
                .map_err(|_| LspError::Timeout("diagnostics refresh timed out".into()))?,
            None => wait.await,
        };
        result.map_err(|_| LspError::Process(format!("{} shut down", self.inner.name)))
    }

    // --- shutdown ---------------------------------------------------------------------------------------------

    /// Politely shut the server down within `timeout`, then make sure its whole group is gone.
    pub async fn shutdown(&self, timeout: Duration) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let inner = &self.inner;
        inner.closing.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        if self.pid().is_some() {
            let exited = async || {
                let _ = tokio::time::timeout_at(deadline, self.wait_exit()).await;
            };
            if self.returncode().is_none() {
                let _ = self.request("shutdown", Value::Null, Some(remaining())).await;
                let _ = self.notify("exit", Value::Null, Some(remaining())).await;
                // Dropping the sender ends the writer, which closes stdin.
                lock(&inner.outbox).take();
                if !remaining().is_zero() {
                    exited().await;
                }
            }
            if self.returncode().is_none() {
                inner.kill_group(libc::SIGTERM);
                if !remaining().is_zero() {
                    exited().await;
                }
            }
            if self.returncode().is_none() {
                inner.kill_group(libc::SIGKILL);
                let limit = remaining().max(Duration::from_millis(100));
                let _ = tokio::time::timeout(limit, self.wait_exit()).await;
            }
            inner.kill_group(libc::SIGKILL);
            inner.fail_pending(LspError::Process(format!("{} shut down", inner.name)));
        }
        inner.outbox_closed.store(true, Ordering::SeqCst);
        lock(&inner.outbox).take();
        let tasks: Vec<_> = lock(&self.tasks).drain(..).collect();
        for (index, task) in tasks.into_iter().enumerate() {
            // The last one reaps the child: give it a moment before giving up.
            if index == 3 && tokio::time::timeout(Duration::from_secs(1), self.wait_exit()).await.is_ok() {
                let _ = task.await;
                continue;
            }
            task.abort();
            let _ = task.await;
        }
        inner.kill_group(libc::SIGKILL);
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::SeqCst) {
            self.inner.kill_group(libc::SIGKILL);
        }
    }
}

struct CancelGuard<'a> {
    inner: &'a Arc<Inner>,
    id: i64,
    armed: bool,
}

impl Drop for CancelGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        lock(&self.inner.state).pending.remove(&self.id);
        if self.inner.exit.borrow().is_none() {
            self.inner.post(json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": self.id}}));
        }
    }
}

impl Inner {
    /// Signal the whole process group, including members left after the leader exited.
    fn kill_group(&self, signal: i32) {
        let Some(pid) = *lock(&self.pid) else { return };
        if pid <= 1 || self.group_gone.load(Ordering::SeqCst) {
            return;
        }
        // SAFETY: plain signal calls on the group this client created.
        if unsafe { libc::killpg(pid, signal) } != 0 && self.exit.borrow().is_some() {
            // An empty group's id can be reused: never signal it again.
            self.group_gone.store(true, Ordering::SeqCst);
        }
    }

    /// Queue a message without waiting for it to be written.
    fn post(&self, message: Value) -> Option<oneshot::Receiver<Result<(), LspError>>> {
        let (done, receiver) = oneshot::channel();
        lock(&self.outbox).as_ref()?.send(Outgoing { message, done }).ok()?;
        Some(receiver)
    }

    async fn send(&self, message: Value, deadline: Instant) -> Result<(), LspError> {
        let closed = || LspError::Process(format!("{} is closed", self.name));
        if lock(&self.pid).is_none() {
            return Err(LspError::Process(format!("{} is not running", self.name)));
        }
        if self.outbox_closed.load(Ordering::SeqCst) {
            return Err(closed());
        }
        if let Some(code) = *self.exit.borrow() {
            return Err(LspError::Process(format!("{} exited (exit code {code})", self.name)));
        }
        let receiver = self.post(message).ok_or_else(closed)?;
        match tokio::time::timeout_at(deadline, receiver).await {
            Ok(result) => result.unwrap_or_else(|_| Err(closed())),
            Err(_) => Err(LspError::Timeout(format!("{} send timed out", self.name))),
        }
    }

    fn fail_pending(&self, error: LspError) {
        let pending: Vec<_> = lock(&self.state).pending.drain().collect();
        for (_, sender) in pending {
            let _ = sender.send(Err(error.clone()));
        }
    }

    fn dispatch(&self, message: Map<String, Value>) -> Result<(), LspError> {
        if let Some(method) = message.get("method") {
            let Some(method) = method.as_str() else {
                return Err(LspError::Protocol("LSP method is not a string".into()));
            };
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            match message.get("id") {
                Some(id) => self.handle_server_request(id.clone(), method, params),
                None => self.handle_notification(method, params),
            }
            return Ok(());
        }
        if let Some(id) = message.get("id")
            && (message.contains_key("result") || message.contains_key("error"))
        {
            let Some(sender) = id.as_i64().and_then(|id| lock(&self.state).pending.remove(&id)) else {
                return Ok(());
            };
            let result = match message.get("error") {
                None | Some(Value::Null) => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                Some(Value::Object(error)) => Err(LspError::JsonRpc {
                    code: error.get("code").and_then(Value::as_i64),
                    message: match error.get("message") {
                        Some(Value::String(text)) => text.clone(),
                        Some(other) => other.to_string(),
                        None => "request failed".into(),
                    },
                    data: error.get("data").cloned().unwrap_or(Value::Null),
                }),
                Some(_) => Err(LspError::Protocol("invalid JSON-RPC error object".into())),
            };
            let _ = sender.send(result);
            return Ok(());
        }
        Err(LspError::Protocol("LSP message has neither a method nor a response id/result".into()))
    }

    fn handle_notification(&self, method: &str, params: Value) {
        let params = if params.is_object() { params } else { json!({}) };
        let callbacks = &self.callbacks;
        match method {
            "textDocument/publishDiagnostics" => {
                if let Some(uri) = params["uri"].as_str() {
                    let items = params["diagnostics"].as_array().cloned().unwrap_or_default();
                    {
                        let mut state = lock(&self.state);
                        state.diagnostics.insert(uri.to_owned(), items.clone());
                        state.diagnostics_versions.insert(uri.to_owned(), params["version"].as_i64());
                    }
                    if let Some(callback) = &callbacks.on_diagnostics {
                        callback(uri, &items);
                    }
                }
            }
            "$/progress" => {
                let (token, value) = (&params["token"], &params["value"]);
                if value.is_object() {
                    {
                        let mut state = lock(&self.state);
                        let at = state.progress.iter().position(|(known, _)| known == token);
                        match (value["kind"] == "end", at) {
                            (true, Some(at)) => {
                                state.progress.remove(at);
                            }
                            (true, None) => {}
                            (false, Some(at)) => state.progress[at].1 = value.clone(),
                            (false, None) => state.progress.push((token.clone(), value.clone())),
                        }
                    }
                    if let Some(callback) = &callbacks.on_progress {
                        callback(token, value);
                    }
                }
            }
            "experimental/serverStatus" => {
                lock(&self.state).server_status = params.as_object().cloned().unwrap_or_default();
                if let Some(callback) = &callbacks.on_server_status {
                    callback(params.clone());
                }
            }
            _ => {}
        }
        if let Some(callback) = &callbacks.on_notification {
            let empty = params.as_object().is_none_or(Map::is_empty);
            callback(method, (!empty).then_some(&params));
        }
    }

    fn handle_server_request(&self, id: Value, method: &str, params: Value) {
        let mut refreshed = false;
        let result = {
            let mut state = lock(&self.state);
            match method {
                "workspace/configuration" => Ok(params["items"]
                    .as_array()
                    .map(|items| {
                        items.iter().map(|item| configuration_value(&state.settings, &item["section"])).collect()
                    })
                    .unwrap_or_else(|| json!([]))),
                "client/registerCapability" => {
                    if let Some(registrations) = params["registrations"].as_array() {
                        state.registrations.extend(registrations.iter().filter(|r| r.is_object()).cloned());
                    }
                    Ok(Value::Null)
                }
                "client/unregisterCapability" => {
                    let list = params
                        .get("unregisterations")
                        .filter(|v| !v.is_null())
                        .or_else(|| params.get("unregistrations"));
                    for item in list.and_then(Value::as_array).into_iter().flatten().filter(|i| i.is_object()) {
                        state.registrations.retain(|r| !(r["id"] == item["id"] && r["method"] == item["method"]));
                    }
                    Ok(Value::Null)
                }
                "window/workDoneProgress/create" => {
                    let token = params["token"].clone();
                    if !state.progress_tokens.contains(&token) {
                        state.progress_tokens.push(token);
                    }
                    Ok(Value::Null)
                }
                "workspace/diagnostic/refresh" => {
                    refreshed = true;
                    Ok(Value::Null)
                }
                _ => Err(json!({"code": METHOD_NOT_FOUND, "message": format!("Method not found: {method}")})),
            }
        };
        if refreshed {
            self.refresh.send_modify(|count| *count += 1);
            if let Some(callback) = &self.callbacks.on_diagnostics_refresh {
                callback();
            }
        }
        self.post(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        });
    }
}

fn configuration_value(settings: &Map<String, Value>, section: &Value) -> Value {
    let Some(section) = section.as_str().filter(|s| !s.is_empty()) else {
        return Value::Object(settings.clone());
    };
    if let Some(value) = settings.get(section) {
        return value.clone();
    }
    let mut parts = section.split('.');
    let mut current = parts.next().and_then(|part| settings.get(part));
    for part in parts {
        current = current.and_then(|value| value.as_object()?.get(part));
    }
    current.cloned().unwrap_or(Value::Null)
}

/// Take one framed message off the front of `buf`.
fn pop_message(buf: &mut Vec<u8>) -> Result<Option<Vec<u8>>, LspError> {
    let protocol = |message: String| Err(LspError::Protocol(message));
    let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        if buf.len() > MAX_HEADER_BYTES {
            return protocol("LSP header too long (missing Content-Length terminator)".into());
        }
        return Ok(None);
    };
    if header_end > MAX_HEADER_BYTES {
        return protocol("LSP header too long".into());
    }
    let mut length: Option<i64> = None;
    for line in String::from_utf8_lossy(&buf[..header_end]).split("\r\n").filter(|l| !l.is_empty()) {
        let Some((key, value)) = line.split_once(':') else {
            return protocol(format!("malformed LSP header line: b{}", nx_base::compat::py_repr(line)));
        };
        if key.trim().eq_ignore_ascii_case("content-length") {
            match value.trim().parse() {
                Ok(parsed) => length = Some(parsed),
                Err(_) => return protocol(format!("invalid Content-Length: b{}", nx_base::compat::py_repr(value))),
            }
        }
    }
    let Some(length) = length else { return protocol("LSP message has no Content-Length".into()) };
    if !(0..=MAX_MESSAGE_BYTES).contains(&length) {
        return protocol(format!("invalid Content-Length: {length}"));
    }
    let end = header_end + 4 + length as usize;
    if buf.len() < end {
        return Ok(None);
    }
    let body = buf[header_end + 4..end].to_vec();
    buf.drain(..end);
    Ok(Some(body))
}

fn decode_message(body: &[u8]) -> Result<Map<String, Value>, LspError> {
    match serde_json::from_slice(body) {
        Ok(Value::Object(message)) => Ok(message),
        Ok(_) => Err(LspError::Protocol("LSP message is not a JSON object".into())),
        Err(error) => Err(LspError::Protocol(format!("malformed LSP JSON: {error}"))),
    }
}

async fn read_stdout(inner: Arc<Inner>, mut stdout: ChildStdout) {
    let mut buf = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    let error = 'read: loop {
        match stdout.read(&mut chunk).await {
            Ok(0) => {
                if inner.closing.load(Ordering::SeqCst) {
                    inner.fail_pending(LspError::Process(format!("{} connection closed", inner.name)));
                } else {
                    let mut exit = inner.exit.subscribe();
                    let _ = tokio::time::timeout(Duration::from_secs(2), exit.wait_for(Option::is_some)).await;
                    let code = inner.exit.borrow().map_or_else(|| "None".into(), |c| c.to_string());
                    inner.fail_pending(LspError::Process(format!(
                        "{} closed its output before answering (exit code {code})",
                        inner.name
                    )));
                }
                return;
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(error) => break LspError::Protocol(format!("{} reader failed: {error}", inner.name)),
        }
        loop {
            let body = match pop_message(&mut buf) {
                Ok(Some(body)) => body,
                Ok(None) => break,
                Err(error) => break 'read error,
            };
            let decoded = if body.len() > DECODE_THREAD_THRESHOLD {
                tokio::task::spawn_blocking(move || decode_message(&body))
                    .await
                    .unwrap_or_else(|e| Err(LspError::Protocol(e.to_string())))
            } else {
                decode_message(&body)
            };
            if let Err(error) = decoded.and_then(|message| inner.dispatch(message)) {
                break 'read error;
            }
        }
    };
    lock(&inner.state).protocol_error = Some(error.clone());
    inner.fail_pending(error);
    inner.kill_group(libc::SIGKILL);
}

fn encode_frame(message: &Value) -> Vec<u8> {
    let body = py_dumps(message, &PyOptions::compact().unicode());
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

/// Whether a message is large enough to encode off the event loop.
fn large(value: &Value, budget: &mut usize) -> bool {
    let size = match value {
        Value::String(text) => text.len() + 2,
        Value::Array(items) => return items.iter().any(|item| large(item, budget)),
        Value::Object(map) => return map.values().any(|item| large(item, budget)),
        _ => 16,
    };
    *budget = budget.saturating_sub(size);
    *budget == 0
}

/// One writer owns stdin, so frames never interleave even when a write blocks.
async fn write_loop(inner: Arc<Inner>, mut stdin: ChildStdin, mut outbox: mpsc::UnboundedReceiver<Outgoing>) {
    while let Some(Outgoing { message, done }) = outbox.recv().await {
        let frame = if large(&message, &mut { ENCODE_THREAD_THRESHOLD }) {
            tokio::task::spawn_blocking(move || encode_frame(&message)).await.ok()
        } else {
            Some(encode_frame(&message))
        };
        let result = match frame {
            None => Err(LspError::Other(format!("could not encode {} message", inner.name))),
            Some(frame) => {
                let written = async {
                    stdin.write_all(&frame).await?;
                    stdin.flush().await
                };
                written.await.map_err(|e| LspError::Process(format!("{} closed its input: {e}", inner.name)))
            }
        };
        let _ = done.send(result);
    }
}

async fn wait_process(inner: Arc<Inner>, mut child: Child) {
    use std::os::unix::process::ExitStatusExt;
    let code = match child.wait().await {
        Ok(status) => status.code().or_else(|| status.signal().map(|s| -s)).unwrap_or(-1),
        Err(_) => -1,
    };
    inner.exit.send_replace(Some(code));
    inner.kill_group(libc::SIGKILL);
    inner.fail_pending(LspError::Process(format!("{} exited (exit code {code})", inner.name)));
    if let Some(callback) = &inner.callbacks.on_exit {
        callback(Some(code));
    }
}
