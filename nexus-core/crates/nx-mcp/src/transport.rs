//! A JSON-RPC MCP client over stdio, streamable HTTP and the older HTTP+SSE transport.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reqwest::{Response, StatusCode, Url};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::ServerConfig;
use crate::oauth::{Auth, LoginError};

pub const PROTOCOL_VERSION: &str = "2025-11-25";
/// One message larger than this ends the connection instead of filling memory.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const TERMINATION_TIMEOUT: Duration = Duration::from_secs(2);
const INHERITED_ENV: [&str; 6] = ["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"];

pub(crate) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn http_client(connect_timeout: f64) -> Result<reqwest::Client, LoginError> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs_f64(connect_timeout))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| LoginError(e.to_string()))
}

#[derive(Default)]
struct Router {
    pending: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    closed: CancellationToken,
}

impl Router {
    /// Deliver a response; returns the reply owed for a request from the server.
    fn route(&self, message: Value) -> Option<Value> {
        let id = message.get("id").filter(|v| !v.is_null())?;
        if let Some(method) = message["method"].as_str() {
            return Some(match method {
                "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
                _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}),
            });
        }
        if let Some(sender) = id.as_i64().and_then(|id| locked(&self.pending).remove(&id)) {
            let _ = sender.send(message);
        }
        None
    }

    fn close(&self) {
        self.closed.cancel();
        locked(&self.pending).clear();
    }
}

struct Stdin(tokio::sync::Mutex<Option<ChildStdin>>);

impl Stdin {
    async fn send(&self, message: &Value) -> Result<(), String> {
        let mut line = nx_base::json::dumps(message);
        line.push(b'\n');
        let mut guard = self.0.lock().await;
        let stdin = guard.as_mut().ok_or("Connection closed")?;
        stdin.write_all(&line).await.map_err(|_| "Connection closed")?;
        stdin.flush().await.map_err(|_| "Connection closed".to_string())
    }
}

/// Kills the server's process group unless it was reaped (also when a connection is dropped).
struct Group(Mutex<Option<i32>>);

impl Group {
    fn signal(&self, signal: i32) {
        if let Some(pid) = *locked(&self.0) {
            // SAFETY: signalling the group we created; a stale id only yields ESRCH.
            unsafe { libc::killpg(pid, signal) };
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

struct Http {
    client: reqwest::Client,
    url: Url,
    headers: reqwest::header::HeaderMap,
    auth: Option<Arc<Auth>>,
    session: Mutex<Option<String>>,
    /// The `WWW-Authenticate` of the last 401.
    challenge: Mutex<Option<String>>,
}

impl Http {
    async fn request(&self, method: reqwest::Method, url: &Url) -> reqwest::RequestBuilder {
        let mut request = self.client.request(method, url.clone()).headers(self.headers.clone());
        if let Some(auth) = &self.auth
            && let Some(token) = auth.token().await
        {
            request = request.bearer_auth(token);
        }
        if let Some(session) = locked(&self.session).clone() {
            request = request.header("mcp-session-id", session).header("mcp-protocol-version", PROTOCOL_VERSION);
        }
        request
    }

    async fn send(&self, url: &Url, message: &Value) -> Result<Response, String> {
        let response = self
            .request(reqwest::Method::POST, url)
            .await
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(nx_base::json::dumps(message))
            .send()
            .await
            .map_err(transport_error)?;
        self.check(response)
    }

    fn check(&self, response: Response) -> Result<Response, String> {
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            let header = response.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).unwrap_or("");
            *locked(&self.challenge) = Some(header.to_string());
        }
        if status == StatusCode::NOT_FOUND && locked(&self.session).is_some() {
            return Err("MCPError: Session terminated (connection closed)".into());
        }
        if !status.is_success() {
            return Err(format!("HTTPStatusError: the server answered {}", status.as_u16()));
        }
        Ok(response)
    }
}

fn transport_error(error: reqwest::Error) -> String {
    let kind = if error.is_connect() { "ConnectError" } else { "TransportError" };
    let mut text = error.without_url().to_string();
    if text.is_empty() {
        text = "request failed".into();
    }
    format!("{kind}: connection failed: {text}")
}

/// Server-sent events of a response: `(event, data)`.
struct Events {
    response: Response,
    buffer: Vec<u8>,
    event: String,
    data: String,
}

impl Events {
    fn new(response: Response) -> Self {
        Self { response, buffer: Vec::new(), event: String::new(), data: String::new() }
    }

    async fn next(&mut self) -> Option<(String, String)> {
        loop {
            while let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    let event = std::mem::take(&mut self.event);
                    if !self.data.is_empty() {
                        let mut data = std::mem::take(&mut self.data);
                        data.pop();
                        return Some((if event.is_empty() { "message".into() } else { event }, data));
                    }
                    continue;
                }
                let (field, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "event" => self.event = value.to_string(),
                    "data" => {
                        self.data.push_str(value);
                        self.data.push('\n');
                    }
                    _ => {}
                }
            }
            let chunk = self.response.chunk().await.ok()??;
            self.buffer.extend_from_slice(&chunk);
            if self.buffer.len() + self.data.len() > MAX_MESSAGE {
                return None;
            }
        }
    }
}

enum Wire {
    Stdio { stdin: Arc<Stdin>, child: tokio::sync::Mutex<Child>, group: Group },
    Http(Box<Http>),
    Sse { http: Arc<Http>, endpoint: Url },
}

pub(crate) struct Client {
    wire: Wire,
    router: Arc<Router>,
    next: AtomicI64,
    reader: Mutex<Option<JoinHandle<()>>>,
}

fn headers(config: &ServerConfig) -> Result<reqwest::header::HeaderMap, String> {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in &config.headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("ValueError: {name} is not a header name"))?;
        let value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|_| format!("ValueError: the value of header {name} cannot be sent"))?;
        map.insert(name, value);
    }
    Ok(map)
}

/// Read newline separated JSON messages from a server's stdout.
async fn read_stdout(stdout: tokio::process::ChildStdout, router: Arc<Router>, stdin: Arc<Stdin>) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut reader).take(MAX_MESSAGE as u64).read_until(b'\n', &mut line).await;
        if !matches!(read, Ok(n) if n > 0 && n < MAX_MESSAGE) {
            break;
        }
        // A line that is not a message is noise a server printed; the protocol goes on.
        let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
        if let Some(reply) = router.route(message)
            && stdin.send(&reply).await.is_err()
        {
            break;
        }
    }
    router.close();
}

impl Client {
    /// Start the process or open the transport. `log` receives a stdio server's stderr.
    pub(crate) async fn connect(
        config: &ServerConfig,
        log: Option<std::fs::File>,
        auth: Option<Arc<Auth>>,
    ) -> Result<Self, String> {
        let router = Arc::new(Router::default());
        let mut reader = None;
        let wire = if config.transport == "stdio" {
            let mut command = Command::new(&config.command);
            command
                .args(&config.args)
                .env_clear()
                .envs(INHERITED_ENV.iter().filter_map(|k| {
                    let value = std::env::var(k).ok().filter(|v| !v.starts_with("()"))?;
                    Some((*k, value))
                }))
                .envs(&config.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(log.map_or_else(Stdio::null, Stdio::from))
                .process_group(0)
                .kill_on_drop(true);
            if let Some(cwd) = &config.cwd {
                command.current_dir(cwd);
            }
            let mut child = command.spawn().map_err(|e| {
                let kind = if e.kind() == std::io::ErrorKind::NotFound { "FileNotFoundError" } else { "OSError" };
                format!("{kind}: {e}: '{}'", config.command)
            })?;
            let group = Group(Mutex::new(child.id().and_then(|id| i32::try_from(id).ok())));
            let stdin = Arc::new(Stdin(tokio::sync::Mutex::new(child.stdin.take())));
            let stdout = child.stdout.take().ok_or("Connection closed")?;
            reader = Some(tokio::spawn(read_stdout(stdout, router.clone(), stdin.clone())));
            Wire::Stdio { stdin, child: tokio::sync::Mutex::new(child), group }
        } else {
            let http = Http {
                client: http_client(config.connect_timeout).map_err(|e| e.0)?,
                url: Url::parse(&config.url).map_err(|e| format!("InvalidURL: {e}"))?,
                headers: headers(config)?,
                auth,
                session: Mutex::new(None),
                challenge: Mutex::new(None),
            };
            if config.transport == "sse" {
                let http = Arc::new(http);
                let timeout = Duration::from_secs_f64(config.connect_timeout);
                let (events, endpoint) = tokio::time::timeout(timeout, async {
                    let request = http.request(reqwest::Method::GET, &http.url).await;
                    let response = request.header("accept", "text/event-stream").send().await;
                    let mut events = Events::new(http.check(response.map_err(transport_error)?)?);
                    loop {
                        let (event, data) = events.next().await.ok_or("MCPError: Connection closed")?;
                        if event == "endpoint" {
                            let endpoint = http.url.join(&data).map_err(|e| format!("InvalidURL: {e}"))?;
                            // Credentials must not follow an endpoint to another origin.
                            if endpoint.origin() != http.url.origin() {
                                return Err("ValueError: Endpoint origin does not match connection origin".to_string());
                            }
                            return Ok((events, endpoint));
                        }
                    }
                })
                .await
                .map_err(|_| "TimeoutError: the server sent no endpoint".to_string())??;
                reader = Some(tokio::spawn(read_events(events, router.clone(), http.clone(), endpoint.clone())));
                Wire::Sse { http, endpoint }
            } else {
                Wire::Http(Box::new(http))
            }
        };
        Ok(Self { wire, router, next: AtomicI64::new(0), reader: Mutex::new(reader) })
    }

    /// Resolves when the server went away.
    pub(crate) async fn closed(&self) {
        self.router.closed.cancelled().await;
    }

    pub(crate) fn challenge(&self) -> Option<String> {
        match &self.wire {
            Wire::Stdio { .. } => None,
            Wire::Http(http) => locked(&http.challenge).clone(),
            Wire::Sse { http, .. } => locked(&http.challenge).clone(),
        }
    }

    async fn send(&self, message: &Value) -> Result<(), String> {
        match &self.wire {
            Wire::Stdio { stdin, .. } => stdin.send(message).await,
            Wire::Http(http) => http.send(&http.url, message).await.map(drop),
            Wire::Sse { http, endpoint } => http.send(endpoint, message).await.map(drop),
        }
    }

    async fn exchange(&self, id: i64, message: &Value) -> Result<Value, String> {
        if let Wire::Http(http) = &self.wire {
            let response = http.send(&http.url, message).await?;
            if let Some(session) = response.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
                *locked(&http.session) = Some(session.to_string());
            }
            let kind = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
            if kind.starts_with("text/event-stream") {
                let mut events = Events::new(response);
                while let Some((_, data)) = events.next().await {
                    let Ok(message) = serde_json::from_str::<Value>(&data) else { continue };
                    if message["id"].as_i64() == Some(id) && message.get("method").is_none() {
                        return Ok(message);
                    }
                    if let Some(reply) = self.router.route(message) {
                        http.send(&http.url, &reply).await?;
                    }
                }
                return Err("MCPError: Connection closed".into());
            }
            let mut events = response;
            let mut raw = Vec::new();
            while let Some(chunk) = events.chunk().await.map_err(transport_error)? {
                raw.extend_from_slice(&chunk);
                if raw.len() > MAX_MESSAGE {
                    return Err("MCPError: the response is too large".into());
                }
            }
            return serde_json::from_slice(&raw).map_err(|e| format!("MCPError: invalid response: {e}"));
        }
        let (sender, receiver) = oneshot::channel();
        locked(&self.router.pending).insert(id, sender);
        if self.router.closed.is_cancelled() {
            return Err("MCPError: Connection closed".into());
        }
        self.send(message).await.map_err(|e| format!("MCPError: {e}"))?;
        receiver.await.map_err(|_| "MCPError: Connection closed".into())
    }

    /// One request; the error is `Kind: message` as the Python client reports it.
    pub(crate) async fn request(&self, method: &str, params: Value, timeout: f64) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
        let answer = tokio::time::timeout(Duration::from_secs_f64(timeout), self.exchange(id, &message)).await;
        locked(&self.router.pending).remove(&id);
        let Ok(answer) = answer else {
            let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}});
            let _ = tokio::time::timeout(Duration::from_secs(1), self.send(&cancel)).await;
            return Err(format!("MCPError: Timed out while waiting for a response to {method} after {timeout} seconds"));
        };
        let mut answer = answer?;
        if let Some(error) = answer.get("error").filter(|e| !e.is_null()) {
            return Err(format!("MCPError: {}", error["message"].as_str().unwrap_or("unknown error")));
        }
        match answer.get_mut("result") {
            Some(result) => Ok(result.take()),
            None => Err("MCPError: invalid response".into()),
        }
    }

    /// The handshake; returns the server's `InitializeResult`.
    pub(crate) async fn initialize(&self, timeout: f64) -> Result<Value, String> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION, "capabilities": {},
            "clientInfo": {"name": "mcp", "version": env!("CARGO_PKG_VERSION")},
        });
        let result = self.request("initialize", params, timeout).await?;
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        tokio::time::timeout(Duration::from_secs_f64(timeout), self.send(&initialized))
            .await
            .map_err(|_| "MCPError: Timed out".to_string())??;
        Ok(result)
    }

    /// Close the transport: a child gets its stdin closed, then SIGTERM, then SIGKILL.
    pub(crate) async fn close(&self) {
        match &self.wire {
            Wire::Stdio { stdin, child, group } => {
                let mut child = child.lock().await;
                // A writer stuck on a full pipe must not stall the shutdown.
                if let Ok(mut guard) = tokio::time::timeout(TERMINATION_TIMEOUT, stdin.0.lock()).await {
                    guard.take();
                }
                if tokio::time::timeout(TERMINATION_TIMEOUT, child.wait()).await.is_err() {
                    group.signal(libc::SIGTERM);
                    if tokio::time::timeout(TERMINATION_TIMEOUT, child.wait()).await.is_err() {
                        group.signal(libc::SIGKILL);
                        let _ = tokio::time::timeout(TERMINATION_TIMEOUT, child.wait()).await;
                    }
                }
                // Grandchildren that outlived the server.
                group.signal(libc::SIGKILL);
                locked(&group.0).take();
            }
            Wire::Http(http) => {
                if locked(&http.session).is_some() {
                    let request = http.request(reqwest::Method::DELETE, &http.url).await;
                    let _ = request.timeout(TERMINATION_TIMEOUT).send().await;
                }
            }
            Wire::Sse { .. } => {}
        }
        self.router.close();
        if let Some(reader) = locked(&self.reader).take() {
            reader.abort();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(reader) = locked(&self.reader).take() {
            reader.abort();
        }
    }
}

async fn read_events(mut events: Events, router: Arc<Router>, http: Arc<Http>, endpoint: Url) {
    while let Some((event, data)) = events.next().await {
        if event != "message" {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&data) else { continue };
        if let Some(reply) = router.route(message)
            && http.send(&endpoint, &reply).await.is_err()
        {
            break;
        }
    }
    router.close();
}
