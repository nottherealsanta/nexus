//! A JSON-RPC MCP client over stdio, streamable HTTP and the older HTTP+SSE transport.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine;
use reqwest::{Response, StatusCode, Url};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::ServerConfig;
use crate::oauth::{Auth, LoginError};

/// `mcp_types.version`: what `initialize` may agree on, and the stateless revision `server/discover` offers.
pub const HANDSHAKE_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", LATEST_HANDSHAKE_VERSION];
pub const LATEST_HANDSHAKE_VERSION: &str = "2025-11-25";
pub const MODERN_VERSION: &str = "2026-07-28";
const VERSION_HEADER: &str = "mcp-protocol-version";
const DISCOVER_TIMEOUT: f64 = 10.0;
const RECONNECTION_DELAY: Duration = Duration::from_secs(1);
const MAX_RECONNECTION_ATTEMPTS: u32 = 2;
const CONNECTION_CLOSED: i64 = -32000;
const REQUEST_TIMEOUT: i64 = -32001;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL_ERROR: i64 = -32603;
/// One message larger than this ends the connection instead of filling memory.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const TERMINATION_TIMEOUT: Duration = Duration::from_secs(2);
const INHERITED_ENV: [&str; 6] = ["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"];

pub(crate) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `httpx2` keeps the method of these redirects of a GET, and of these of a request with a body: what
/// the SDK follows (`stream_within_origin`), and only within the origin.
pub(crate) const GET_REDIRECTS: &[u16] = &[301, 302, 303, 307, 308];
pub(crate) const SEND_REDIRECTS: &[u16] = &[307, 308];
/// `httpx2`'s limit for transport requests; the SDK's OAuth requests follow at most 5.
const MAX_REDIRECTS: usize = 20;
pub(crate) const MAX_AUTH_REDIRECTS: usize = 5;

/// The same scheme, host and port (or http to https on the default ports), bringing no new userinfo.
fn within_origin(from: &Url, to: &Url) -> bool {
    let userinfo = |url: &Url| (url.username().to_string(), url.password().map(str::to_string));
    let upgrade = from.scheme() == "http"
        && to.scheme() == "https"
        && from.host_str() == to.host_str()
        && from.port().is_none()
        && to.port().is_none();
    (from.origin() == to.origin() || upgrade)
        && (userinfo(to) == (String::new(), None) || userinfo(to) == userinfo(from))
}

pub(crate) fn http_client(
    connect_timeout: f64,
    read_timeout: Option<Duration>,
    statuses: &'static [u16],
    limit: usize,
) -> Result<reqwest::Client, LoginError> {
    // The Python MCP SDK sends through httpx2; a configured `user-agent` header still replaces this one.
    let client = reqwest::Client::builder().user_agent("python-httpx2/2.16.0");
    let mut builder = client.connect_timeout(Duration::from_secs_f64(connect_timeout)).redirect(
        reqwest::redirect::Policy::custom(move |attempt| {
            let within = attempt.previous().last().is_some_and(|from| within_origin(from, attempt.url()));
            if within && statuses.contains(&attempt.status().as_u16()) && attempt.previous().len() <= limit {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }),
    );
    if let Some(timeout) = read_timeout {
        builder = builder.read_timeout(timeout);
    }
    builder.build().map_err(|e| LoginError(e.to_string()))
}

/// How long a silent stream is waited on: the SDK's `read` timeout as Nexus configures it.
fn read_timeout(config: &ServerConfig) -> Duration {
    let floor = 300.0;
    Duration::from_secs_f64(if config.transport == "sse" { floor } else { config.call_timeout.max(floor) })
}

#[derive(Default)]
struct Router {
    pending: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    closed: CancellationToken,
    changed: Notify,
}

impl Router {
    /// Deliver a message; returns the reply owed for a request from the server. Progress,
    /// cancellation and log notifications need nothing: Nexus asks for no progress and answers a
    /// server's request at once.
    fn route(&self, message: Value) -> Option<Value> {
        let method = message["method"].as_str();
        if method == Some("notifications/tools/list_changed") {
            self.changed.notify_one();
        }
        let id = message.get("id").filter(|v| !v.is_null())?;
        if let Some(method) = method {
            // Nexus offers servers no sampling, elicitation or roots; the SDK's words for that.
            let refusal = match method {
                "ping" => return Some(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
                "sampling/createMessage" => (INVALID_REQUEST, "Sampling not supported"),
                "elicitation/create" => (INVALID_REQUEST, "Elicitation not supported"),
                "roots/list" => (INVALID_REQUEST, "List roots not supported"),
                _ => (METHOD_NOT_FOUND, "Method not found"),
            };
            return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": refusal.0, "message": refusal.1}}));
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

/// The status handling of the Python SDK's transport: every refusal of a request is an MCP error.
struct Failure {
    /// The JSON-RPC code; `None` when the request never reached a server that could judge it.
    code: Option<i64>,
    data: Value,
    text: String,
}

impl Failure {
    fn rpc(code: i64, message: &str) -> Self {
        Self { code: Some(code), data: Value::Null, text: format!("MCPError: {message}") }
    }

    fn closed() -> Self {
        Self::rpc(CONNECTION_CLOSED, "Connection closed")
    }

    fn error(error: &Value) -> Self {
        Self {
            code: Some(error["code"].as_i64().unwrap_or(INTERNAL_ERROR)),
            data: error["data"].clone(),
            text: format!("MCPError: {}", error["message"].as_str().unwrap_or("unknown error")),
        }
    }
}

struct Http {
    client: reqwest::Client,
    /// GET follows more redirects than a request with a body.
    getter: reqwest::Client,
    url: Url,
    headers: reqwest::header::HeaderMap,
    auth: Option<Arc<Auth>>,
    session: Mutex<Option<String>>,
    /// The negotiated protocol version, sent with every request after negotiation.
    version: Mutex<Option<String>>,
    /// The `WWW-Authenticate` of the last 401.
    challenge: Mutex<Option<String>>,
}

impl Http {
    async fn request(&self, method: reqwest::Method, url: &Url) -> reqwest::RequestBuilder {
        let client = if method == reqwest::Method::GET { &self.getter } else { &self.client };
        let mut request = client.request(method, url.clone()).headers(self.headers.clone());
        if let Some(auth) = &self.auth
            && let Some(token) = auth.token().await
        {
            request = request.bearer_auth(token);
        }
        if let Some(session) = locked(&self.session).clone() {
            request = request.header("mcp-session-id", session);
        }
        request
    }

    async fn post(&self, url: &Url, message: &Value, headers: &[(String, String)]) -> Result<Response, Failure> {
        let mut request = self
            .request(reqwest::Method::POST, url)
            .await
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json");
        if !headers.iter().any(|(name, _)| name == VERSION_HEADER)
            && let Some(version) = locked(&self.version).clone()
        {
            request = request.header(VERSION_HEADER, version);
        }
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request.body(nx_base::json::dumps(message)).send().await.map_err(|e| Failure {
            code: None,
            data: Value::Null,
            text: transport_error(e),
        })?;
        self.check(response).await
    }

    /// The server's event stream, opened with a GET (resuming after `last_event_id`).
    async fn events(&self, url: &Url, last_event_id: Option<&str>) -> Result<Response, Failure> {
        let mut request = self.request(reqwest::Method::GET, url).await.header("accept", "text/event-stream");
        if let Some(version) = locked(&self.version).clone() {
            request = request.header(VERSION_HEADER, version);
        }
        if let Some(id) = last_event_id {
            request = request.header("last-event-id", id);
        }
        let response =
            request.send().await.map_err(|e| Failure { code: None, data: Value::Null, text: transport_error(e) })?;
        self.check(response).await
    }

    async fn check(&self, response: Response) -> Result<Response, Failure> {
        let status = response.status();
        let header = response.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).unwrap_or("");
        // A 403 for too narrow a scope needs a new sign-in as a 401 does (the SDK's step-up).
        let step_up = status == StatusCode::FORBIDDEN
            && (header.contains("error=\"insufficient_scope\"") || header.contains("error=insufficient_scope"));
        if status == StatusCode::UNAUTHORIZED || step_up {
            *locked(&self.challenge) = Some(header.to_string());
        }
        if status.is_success() {
            return Ok(response);
        }
        if status.is_redirection() {
            return Err(Failure::rpc(INVALID_REQUEST, "the redirect was not followed"));
        }
        let json = content_type(&response).starts_with("application/json");
        if json
            && let Ok(bytes) = response.bytes().await
            && let Ok(body) = serde_json::from_slice::<Value>(&bytes)
            && body["error"].is_object()
        {
            return Err(Failure::error(&body["error"]));
        }
        Err(match status {
            StatusCode::NOT_FOUND if locked(&self.session).is_some() => {
                Failure::rpc(INVALID_REQUEST, "Session terminated (connection closed)")
            }
            StatusCode::NOT_FOUND => Failure::rpc(METHOD_NOT_FOUND, "Not Found"),
            _ => Failure::rpc(INTERNAL_ERROR, &format!("Server returned an error response (HTTP {})", status.as_u16())),
        })
    }

    /// One request over streamable HTTP, resuming a response stream that ended early.
    async fn exchange(
        &self,
        router: &Router,
        id: i64,
        message: &Value,
        headers: &[(String, String)],
    ) -> Result<Value, Failure> {
        let response = self.post(&self.url, message, headers).await?;
        if response.status() == StatusCode::ACCEPTED {
            return Err(Failure::rpc(INVALID_REQUEST, "server answered a request with 202 Accepted"));
        }
        if message["method"] == "initialize"
            && let Some(session) = response.headers().get("mcp-session-id").and_then(|v| v.to_str().ok())
        {
            *locked(&self.session) = Some(session.to_string());
        }
        let kind = content_type(&response);
        if kind.starts_with("application/json") {
            let mut response = response;
            let mut raw = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| Failure::closed())? {
                raw.extend_from_slice(&chunk);
                if raw.len() > MAX_MESSAGE {
                    return Err(Failure::rpc(INTERNAL_ERROR, "the response is too large"));
                }
            }
            return serde_json::from_slice(&raw)
                .map_err(|e| Failure::rpc(PARSE_ERROR, &format!("Failed to parse JSON response: {e}")));
        }
        if !kind.starts_with("text/event-stream") {
            return Err(Failure::rpc(INVALID_REQUEST, &format!("Unexpected content type: {kind}")));
        }
        let mut events = Events::new(response);
        let mut attempts = 0;
        loop {
            while let Some((event, data)) = events.next().await {
                if event != "message" {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(&data) else { continue };
                if message.get("method").is_none() && message["id"].as_i64() == Some(id) {
                    return Ok(message);
                }
                if let Some(reply) = router.route(message) {
                    let _ = self.post(&self.url, &reply, &[]).await;
                }
            }
            if events.too_large {
                return Err(Failure::rpc(INTERNAL_ERROR, "SSE stream failed: an event is too large"));
            }
            let Some(last) = events.last_id.clone() else {
                return Err(Failure::rpc(CONNECTION_CLOSED, "SSE stream ended without a response"));
            };
            let retry = events.retry;
            loop {
                if attempts >= MAX_RECONNECTION_ATTEMPTS {
                    return Err(Failure::rpc(
                        CONNECTION_CLOSED,
                        "SSE stream ended and reconnection attempts were exhausted",
                    ));
                }
                tokio::time::sleep(retry.unwrap_or(RECONNECTION_DELAY)).await;
                match self.events(&self.url, Some(&last)).await {
                    Ok(response) => {
                        events.resume(response);
                        attempts = 0;
                        break;
                    }
                    Err(_) => attempts += 1,
                }
            }
        }
    }

    /// The standalone GET stream that carries what the server sends outside any request.
    async fn listen(self: Arc<Self>, router: Arc<Router>) {
        let mut events: Option<Events> = None;
        let mut last = None;
        let mut retry = None;
        let mut attempts = 0;
        while attempts < MAX_RECONNECTION_ATTEMPTS {
            match self.events(&self.url, last.as_deref()).await {
                Ok(response) => {
                    let stream = match &mut events {
                        Some(stream) => {
                            stream.resume(response);
                            stream
                        }
                        None => events.insert(Events::new(response)),
                    };
                    while let Some((event, data)) = stream.next().await {
                        if event == "message"
                            && let Ok(message) = serde_json::from_str::<Value>(&data)
                            && let Some(reply) = router.route(message)
                        {
                            let _ = self.post(&self.url, &reply, &[]).await;
                        }
                    }
                    (last, retry) = (stream.last_id.clone(), stream.retry);
                    attempts = if stream.failed { attempts + 1 } else { 0 };
                }
                Err(_) => attempts += 1,
            }
            if attempts < MAX_RECONNECTION_ATTEMPTS {
                tokio::time::sleep(retry.unwrap_or(RECONNECTION_DELAY)).await;
            }
        }
    }
}

fn content_type(response: &Response) -> String {
    response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase()
}

fn transport_error(error: reqwest::Error) -> String {
    let kind = if error.is_connect() { "ConnectError" } else { "TransportError" };
    let mut text = error.without_url().to_string();
    if text.is_empty() {
        text = "request failed".into();
    }
    format!("{kind}: connection failed: {text}")
}

/// Server-sent events of a response: `(event, data)`, remembering the resumption fields.
struct Events {
    response: Response,
    buffer: Vec<u8>,
    event: String,
    data: String,
    last_id: Option<String>,
    retry: Option<Duration>,
    /// The stream broke (rather than ending).
    failed: bool,
    too_large: bool,
}

impl Events {
    fn new(response: Response) -> Self {
        Self {
            response,
            buffer: Vec::new(),
            event: String::new(),
            data: String::new(),
            last_id: None,
            retry: None,
            failed: false,
            too_large: false,
        }
    }

    /// Continue on a new response, keeping the last event id and retry delay.
    fn resume(&mut self, response: Response) {
        self.response = response;
        self.buffer.clear();
        self.event.clear();
        self.data.clear();
        self.failed = false;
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
                        if !data.is_empty() {
                            return Some((if event.is_empty() { "message".into() } else { event }, data));
                        }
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
                    "id" if !value.contains('\0') => self.last_id = Some(value.to_string()).filter(|v| !v.is_empty()),
                    "retry" => self.retry = value.parse().ok().map(Duration::from_millis).or(self.retry),
                    _ => {}
                }
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) => return None,
                Err(_) => {
                    self.failed = true;
                    return None;
                }
            }
            if self.buffer.len() + self.data.len() > MAX_MESSAGE {
                self.too_large = true;
                return None;
            }
        }
    }
}

enum Wire {
    Stdio { stdin: Arc<Stdin>, child: tokio::sync::Mutex<Child>, group: Group },
    Http(Arc<Http>),
    Sse { http: Arc<Http>, endpoint: Url },
}

pub(crate) struct Client {
    wire: Wire,
    router: Arc<Router>,
    next: AtomicI64,
    reader: Mutex<Option<JoinHandle<()>>>,
    /// Set once the server answered `server/discover`: the stateless 2026 protocol.
    modern: AtomicBool,
}

fn client_info() -> Value {
    json!({"name": "mcp", "version": env!("CARGO_PKG_VERSION")})
}

/// The per-request `_meta` of the stateless protocol.
fn envelope(params: &mut Value, version: &str) {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = version.into();
    params["_meta"]["io.modelcontextprotocol/clientInfo"] = client_info();
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
}

fn modern_headers(method: &str, params: &Value) -> Vec<(String, String)> {
    let mut headers =
        vec![(VERSION_HEADER.to_string(), MODERN_VERSION.to_string()), ("mcp-method".to_string(), method.to_string())];
    let key = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(name) = key.and_then(|k| params[k].as_str()) {
        headers.push(("mcp-name".to_string(), header_value(name)));
    }
    headers
}

/// A value that survives an HTTP header, base64-wrapped when it would not.
fn header_value(value: &str) -> String {
    let sentinel = value.starts_with("=?base64?") && value.ends_with("?=");
    if value.bytes().all(|b| (0x20..=0x7e).contains(&b)) && value == value.trim() && !sentinel {
        value.to_string()
    } else {
        format!("=?base64?{}?=", base64::engine::general_purpose::STANDARD.encode(value))
    }
}

/// Whether an `x-mcp-header` annotation breaks the 2026 rules (the SDK's `find_invalid_x_mcp_header`):
/// it must sit on an integer, string or boolean property reached only through `properties`, name an
/// RFC 9110 token, and be unique whatever the case.
pub(crate) fn invalid_param_headers(schema: &Value) -> bool {
    let mut seen = HashSet::new();
    // `(schema, reached through `properties` alone and below the root)`
    let mut stack = vec![(schema, true, false)];
    while let Some((node, pure, property)) = stack.pop() {
        let Some(node) = node.as_object() else { continue };
        if let Some(header) = node.get("x-mcp-header") {
            let token = header.as_str().filter(|h| {
                !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            });
            let primitive = matches!(node.get("type").and_then(Value::as_str), Some("integer" | "string" | "boolean"));
            let Some(token) = token.filter(|_| pure && property && primitive) else { return true };
            if !seen.insert(token.to_ascii_lowercase()) {
                return true;
            }
        }
        for (keyword, value) in node {
            let many = |stack: &mut Vec<_>, values: &mut dyn Iterator<Item = _>| {
                stack.extend(values.map(|v| (v, false, false)));
            };
            match keyword.as_str() {
                "properties" => {
                    stack.extend(value.as_object().into_iter().flatten().map(|(_, v)| (v, pure, true)));
                }
                "items"
                | "contains"
                | "unevaluatedItems"
                | "additionalProperties"
                | "propertyNames"
                | "unevaluatedProperties"
                | "not"
                | "if"
                | "then"
                | "else"
                | "contentSchema" => {
                    stack.push((value, false, false));
                }
                "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                    many(&mut stack, &mut value.as_array().into_iter().flatten());
                }
                "patternProperties" | "dependentSchemas" | "$defs" | "definitions" => {
                    many(&mut stack, &mut value.as_object().into_iter().flat_map(|o| o.values()));
                }
                _ => {}
            }
        }
    }
    false
}

/// `Mcp-Param-*` headers: the arguments a tool's schema marks with `x-mcp-header`.
pub(crate) fn param_headers(schema: &Value, arguments: &Value) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    for (name, property) in schema["properties"].as_object().into_iter().flatten() {
        let argument = &arguments[name.as_str()];
        if let Some(token) = property["x-mcp-header"].as_str() {
            let text = match argument {
                Value::String(text) => text.clone(),
                Value::Bool(_) | Value::Number(_) => argument.to_string(),
                _ => continue,
            };
            headers.push((format!("mcp-param-{token}"), header_value(&text)));
        } else {
            headers.extend(param_headers(property, argument));
        }
    }
    headers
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
                client: http_client(config.connect_timeout, Some(read_timeout(config)), SEND_REDIRECTS, MAX_REDIRECTS)
                    .map_err(|e| e.0)?,
                getter: http_client(config.connect_timeout, Some(read_timeout(config)), GET_REDIRECTS, MAX_REDIRECTS)
                    .map_err(|e| e.0)?,
                url: Url::parse(&config.url).map_err(|e| format!("InvalidURL: {e}"))?,
                headers: headers(config)?,
                auth,
                session: Mutex::new(None),
                version: Mutex::new(None),
                challenge: Mutex::new(None),
            };
            if config.transport == "sse" {
                let http = Arc::new(http);
                let timeout = Duration::from_secs_f64(config.connect_timeout);
                let (events, endpoint) = tokio::time::timeout(timeout, async {
                    let response = http.events(&http.url, None).await.map_err(|f| f.text)?;
                    let mut events = Events::new(response);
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
                Wire::Http(Arc::new(http))
            }
        };
        Ok(Self { wire, router, next: AtomicI64::new(0), reader: Mutex::new(reader), modern: AtomicBool::new(false) })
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
            Wire::Http(http) => http.post(&http.url, message, &[]).await.map(drop).map_err(|f| f.text),
            Wire::Sse { http, endpoint } => http.post(endpoint, message, &[]).await.map(drop).map_err(|f| f.text),
        }
    }

    async fn exchange(&self, id: i64, message: &Value, headers: &[(String, String)]) -> Result<Value, Failure> {
        if let Wire::Http(http) = &self.wire {
            return http.exchange(&self.router, id, message, headers).await;
        }
        let (sender, receiver) = oneshot::channel();
        locked(&self.router.pending).insert(id, sender);
        if self.router.closed.is_cancelled() {
            return Err(Failure::closed());
        }
        match &self.wire {
            Wire::Sse { http, endpoint } => drop(http.post(endpoint, message, headers).await?),
            _ => self.send(message).await.map_err(|_| Failure::closed())?,
        }
        receiver.await.map_err(|_| Failure::closed())
    }

    /// One JSON-RPC round trip with its timeout and cancellation notice.
    async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: f64,
        headers: &[(String, String)],
    ) -> Result<Value, Failure> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
        let answer = tokio::time::timeout(Duration::from_secs_f64(timeout), self.exchange(id, &message, headers)).await;
        locked(&self.router.pending).remove(&id);
        let Ok(answer) = answer else {
            // The stateless HTTP protocol cancels by closing the request, which dropping it did.
            let by_stream = self.modern.load(Ordering::Relaxed) && matches!(self.wire, Wire::Http(_));
            if !by_stream && !matches!(method, "initialize" | "server/discover") {
                let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                    "params": {"requestId": id, "reason": "request timed out"}});
                let _ = tokio::time::timeout(Duration::from_secs(1), self.send(&cancel)).await;
            }
            return Err(Failure::rpc(
                REQUEST_TIMEOUT,
                &format!("Timed out while waiting for a response to {method} after {timeout} seconds"),
            ));
        };
        let mut answer = answer?;
        if let Some(error) = answer.get("error").filter(|e| !e.is_null()) {
            return Err(Failure::error(error));
        }
        match answer.get_mut("result") {
            Some(result) => Ok(result.take()),
            None => Err(Failure::rpc(INTERNAL_ERROR, "invalid response")),
        }
    }

    /// One request; the error is `Kind: message` as the Python client reports it.
    pub(crate) async fn request(&self, method: &str, params: Value, timeout: f64) -> Result<Value, String> {
        self.request_with(method, params, timeout, Vec::new()).await
    }

    /// The server answered `server/discover`: the stateless protocol.
    pub(crate) fn is_modern(&self) -> bool {
        self.modern.load(Ordering::Relaxed)
    }

    /// [`Client::request`] with the `Mcp-Param-*` headers of a tool call (stateless protocol only).
    pub(crate) async fn request_with(
        &self,
        method: &str,
        mut params: Value,
        timeout: f64,
        param_headers: Vec<(String, String)>,
    ) -> Result<Value, String> {
        let mut headers = Vec::new();
        let modern = self.modern.load(Ordering::Relaxed);
        if modern {
            if params.is_null() {
                params = json!({});
            }
            envelope(&mut params, MODERN_VERSION);
            headers = modern_headers(method, &params);
            headers.extend(param_headers);
        }
        let result = self.call(method, params, timeout, &headers).await.map_err(|f| f.text)?;
        if result["resultType"] == "input_required" {
            return Err("MCPError: the server asked for input, which Nexus does not give to MCP servers".into());
        }
        Ok(result)
    }

    /// Negotiate as the Python SDK's default `mode="auto"` does: probe `server/discover`, and fall
    /// back to the `initialize` handshake unless the server proves it speaks the stateless protocol.
    /// Returns the server's `DiscoverResult` or `InitializeResult`.
    pub(crate) async fn initialize(&self, timeout: f64) -> Result<Value, String> {
        let modern_named =
            |data: &Value| data["supported"].as_array().is_some_and(|v| v.iter().any(|v| v == MODERN_VERSION));
        for attempt in 0..2 {
            let mut params = json!({});
            envelope(&mut params, MODERN_VERSION);
            let headers = modern_headers("server/discover", &params);
            match self.call("server/discover", params, DISCOVER_TIMEOUT, &headers).await {
                Ok(result) => {
                    let versions = result["supportedVersions"].as_array();
                    if !versions.is_some_and(|v| v.iter().any(|v| v == MODERN_VERSION)) {
                        return self.handshake(timeout).await.map_err(|f| f.text);
                    }
                    self.modern.store(true, Ordering::Relaxed);
                    if let Wire::Http(http) = &self.wire {
                        *locked(&http.version) = Some(MODERN_VERSION.into());
                    }
                    return Ok(result);
                }
                Err(Failure { code: None, text, .. }) => return Err(text),
                Err(failure) => {
                    if failure.code == Some(UNSUPPORTED_PROTOCOL_VERSION)
                        && let Some(supported) = failure.data["supported"].as_array()
                    {
                        if attempt == 0 && modern_named(&failure.data) {
                            continue;
                        }
                        if !supported.iter().any(|v| v.as_str().is_some_and(|v| HANDSHAKE_VERSIONS.contains(&v))) {
                            return Err(failure.text);
                        }
                    }
                    match self.handshake(timeout).await {
                        Ok(result) => return Ok(result),
                        Err(f)
                            if f.code == Some(UNSUPPORTED_PROTOCOL_VERSION)
                                && attempt == 0
                                && modern_named(&f.data) => {}
                        Err(f) => return Err(f.text),
                    }
                }
            }
        }
        Err("MCPError: no protocol version could be agreed".into())
    }

    async fn handshake(&self, timeout: f64) -> Result<Value, Failure> {
        let params = json!({
            "protocolVersion": LATEST_HANDSHAKE_VERSION, "capabilities": {},
            "clientInfo": client_info(),
        });
        let result = self.call("initialize", params, timeout, &[]).await?;
        let version = result["protocolVersion"].as_str().unwrap_or("");
        if !HANDSHAKE_VERSIONS.contains(&version) {
            return Err(Failure {
                code: None,
                data: Value::Null,
                text: format!("RuntimeError: Unsupported protocol version from the server: {version}"),
            });
        }
        if let Wire::Http(http) = &self.wire {
            *locked(&http.version) = Some(version.to_string());
        }
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        tokio::time::timeout(Duration::from_secs_f64(timeout), self.send(&initialized))
            .await
            .map_err(|_| Failure::rpc(REQUEST_TIMEOUT, "Timed out"))?
            .map_err(|text| Failure { code: None, data: Value::Null, text })?;
        if let Wire::Http(http) = &self.wire
            && locked(&http.session).is_some()
        {
            *locked(&self.reader) = Some(tokio::spawn(http.clone().listen(self.router.clone())));
        }
        Ok(result)
    }

    /// Resolves after the server announced that its tool list changed.
    pub(crate) async fn tools_changed(&self) {
        self.router.changed.notified().await;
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
            && http.post(&endpoint, &reply, &[]).await.is_err()
        {
            break;
        }
    }
    router.close();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_silent_event_stream_breaks_after_the_sdks_read_timeout() {
        let config = |entry| crate::config::parse("s", &entry, "").unwrap();
        assert_eq!(read_timeout(&config(json!({"url": "https://h/mcp"}))).as_secs(), 300);
        assert_eq!(read_timeout(&config(json!({"url": "https://h/mcp", "call_timeout_s": 500}))).as_secs(), 500);
        assert_eq!(read_timeout(&config(json!({"url": "https://h/sse", "call_timeout_s": 900}))).as_secs(), 300);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).await;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: one\n\n";
            stream.write_all(head.as_bytes()).await.unwrap();
            std::future::pending::<()>().await;
        });
        let client = http_client(5.0, Some(Duration::from_millis(100)), GET_REDIRECTS, MAX_REDIRECTS).unwrap();
        let mut events = Events::new(client.get(url).send().await.unwrap());
        assert_eq!(events.next().await.unwrap().1, "one");
        assert!(events.next().await.is_none() && events.failed);
        server.abort();
    }
}

#[cfg(test)]
mod user_agent_tests {
    use super::*;

    #[tokio::test]
    async fn mcp_requests_name_themselves() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut stream = listener.accept().unwrap().0;
            let mut head = Vec::new();
            let mut chunk = [0; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                head.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            String::from_utf8(head).unwrap()
        });
        let _ = http_client(5.0, None, &[], 0).unwrap().get(url).send().await;
        assert!(server.join().unwrap().contains("user-agent: python-httpx2/2.16.0\r\n"));
    }
}
