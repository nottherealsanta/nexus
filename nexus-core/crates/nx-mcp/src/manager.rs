//! MCP servers: lazy connections, health, restart and one place to call a tool.
//!
//! A server connects the first time something needs it (a search or a call), never at daemon start and
//! never inside `create_session`. Each connection runs in its own task. A server that dies never fails a
//! turn: its tools return an error result and an `mcp.failed` event is published. A failed connect is not
//! retried for a growing delay (5 s up to 60 s) unless the user restarts it.
//!
//! stderr of a stdio server goes to `~/.nexus/logs/mcp/<server>.log` (bounded, truncated when it grows
//! past 1 MiB at the next start), never into context.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::future::join_all;
use nx_base::compat::py_repr;
use nx_base::json::{PyOptions, py_dumps};
use nx_types::{CoreError, CoreResult, McpApi};
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::bridge::{self, clip, first_line, sanitize};
use crate::config::{ServerConfig, parse_all};
use crate::oauth::Auth;
use crate::search::{Index, SearchResult};
use crate::transport::{Client, invalid_param_headers, locked};
use crate::{McpUnavailable, oauth_store};

/// A `tools/list` round trip; `ping` is gone from newer protocol versions.
pub const HEALTH_INTERVAL: Duration = Duration::from_secs(20);
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(10);
pub const RELIST_AFTER: Duration = Duration::from_secs(60);
pub const BACKOFF: [u64; 4] = [5, 15, 30, 60];
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;
pub const MAX_TOOLS: usize = 2000;
/// Resources or prompts returned by one listing.
pub const MAX_LISTED: usize = 200;

pub type Publish = Arc<dyn Fn(&str, Value) + Send + Sync>;
/// Refuses a captured entry that is no longer current.
pub type Guard = Arc<dyn Fn(&ServerConfig) -> Result<(), McpUnavailable> + Send + Sync>;
/// `[mcp.servers]` as plain values.
pub type ReadServers = Box<dyn Fn() -> Value + Send + Sync>;
/// Changes when the source of [`ReadServers`] does.
pub type Stamp = Box<dyn Fn() -> String + Send + Sync>;

fn unavailable(message: impl Into<String>) -> McpUnavailable {
    McpUnavailable(message.into())
}

pub fn log_path(folder: Option<&str>, name: &str) -> PathBuf {
    let home = nx_base::paths::home().unwrap_or_else(|_| nx_base::paths::default_home());
    let mut path = home.join("logs").join("mcp");
    if let Some(folder) = folder {
        path = path.join(folder);
    }
    path.join(format!("{}.log", bridge::part(name)))
}

#[derive(Default)]
struct State {
    state: &'static str,
    error: Option<String>,
    /// Tools as `tools/list` returned them.
    tools: Vec<Value>,
    /// What the server says about itself, sanitized and clipped.
    instructions: String,
    listed_at: Option<Instant>,
    failures: usize,
    retry_after: Option<Instant>,
    auth_required: bool,
    client: Option<Arc<Client>>,
    task: Option<JoinHandle<()>>,
    /// Turns true when the current attempt has connected or failed.
    ready: Option<watch::Receiver<bool>>,
    stop: CancellationToken,
    retired: bool,
}

pub struct Connection {
    pub config: ServerConfig,
    /// Where its OAuth sign-in is kept (`oauth_store`).
    pub scope: String,
    log_file: PathBuf,
    publish: Publish,
    guard: Option<Guard>,
    inner: Mutex<State>,
}

impl Connection {
    pub fn new(
        config: ServerConfig,
        publish: Publish,
        log_file: PathBuf,
        guard: Option<Guard>,
        scope: &str,
    ) -> Arc<Self> {
        let inner = Mutex::new(State { state: "idle", ..Default::default() });
        Arc::new(Self { config, scope: scope.into(), log_file, publish, guard, inner })
    }

    /// `idle`, `connecting`, `connected` or `failed`.
    pub fn state(&self) -> &'static str {
        locked(&self.inner).state
    }

    pub fn error(&self) -> Option<String> {
        locked(&self.inner).error.clone()
    }

    pub fn tools(&self) -> Vec<Value> {
        locked(&self.inner).tools.clone()
    }

    fn changed(&self) -> McpUnavailable {
        unavailable(format!("server {} changed; use the current configuration", self.config.name))
    }

    fn down(&self) -> McpUnavailable {
        let error = self.error().unwrap_or_else(|| "not connected".into());
        unavailable(format!("server {} is unavailable: {error}", self.config.name))
    }

    /// Mark this connection stale at once and cancel its startup or process.
    pub fn retire(&self) {
        let mut inner = locked(&self.inner);
        inner.retired = true;
        inner.stop.cancel();
    }

    /// Re-check that this connection's captured configuration is still current.
    fn check(&self) -> Result<(), McpUnavailable> {
        if locked(&self.inner).retired {
            return Err(self.changed());
        }
        if let Some(guard) = &self.guard {
            guard(&self.config)?;
            // The guard reconciles the current definition and can retire this connection while it
            // runs. A retired connection must not go on to start its process.
            if locked(&self.inner).retired {
                return Err(self.changed());
            }
        }
        Ok(())
    }

    /// Single-flight: concurrent callers share one attempt.
    pub async fn connect(self: &Arc<Self>) -> Result<(), McpUnavailable> {
        let mut ready = {
            let mut inner = locked(&self.inner);
            if inner.retired {
                return Err(self.changed());
            }
            if inner.state == "connected" {
                return Ok(());
            }
            if inner.state == "failed" && inner.retry_after.is_some_and(|at| Instant::now() < at) {
                drop(inner);
                return Err(self.down());
            }
            let running = inner.task.as_ref().is_some_and(|t| !t.is_finished());
            match (&inner.ready, running) {
                (Some(ready), true) => ready.clone(),
                _ => {
                    inner.state = "connecting";
                    inner.error = None;
                    inner.stop = CancellationToken::new();
                    let (sender, receiver) = watch::channel(false);
                    inner.ready = Some(receiver.clone());
                    let stop = inner.stop.clone();
                    inner.task = Some(tokio::spawn(self.clone().run(stop, sender)));
                    receiver
                }
            }
        };
        let limit = Duration::from_secs_f64(self.config.connect_timeout + 5.0);
        if tokio::time::timeout(limit, ready.wait_for(|r| *r)).await.is_err() {
            self.fail(&format!("did not connect within {} s", self.config.connect_timeout));
        }
        if self.state() != "connected" {
            return Err(self.down());
        }
        self.check()
    }

    fn filter(&self, tools: Vec<Value>) -> Vec<Value> {
        let include: HashSet<&str> = self.config.include.iter().map(String::as_str).collect();
        let exclude: HashSet<&str> = self.config.exclude.iter().map(String::as_str).collect();
        tools
            .into_iter()
            .filter(|t| {
                t["name"].as_str().is_some_and(|n| (include.is_empty() || include.contains(n)) && !exclude.contains(n))
            })
            .take(MAX_TOOLS)
            .collect()
    }

    /// A paginated listing, at most `pages` pages and `max` items.
    async fn pages(
        &self,
        client: &Client,
        method: &str,
        key: &str,
        pages: usize,
        max: usize,
    ) -> Result<Vec<Value>, String> {
        let mut found = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..pages {
            let params = if cursor.is_null() { json!({}) } else { json!({"cursor": cursor}) };
            let mut page = client.request(method, params, self.config.call_timeout).await?;
            match page.get_mut(key).map(Value::take) {
                Some(Value::Array(items)) => found.extend(items),
                _ => return Err(format!("MCPError: invalid {method} response")),
            }
            cursor = page.get("nextCursor").cloned().unwrap_or_default();
            if cursor.as_str().is_none_or(str::is_empty) || found.len() >= max {
                break;
            }
        }
        Ok(found)
    }

    async fn list(&self, client: &Client) -> Result<Vec<Value>, String> {
        let found = self.pages(client, "tools/list", "tools", 50, MAX_TOOLS).await?;
        let mut found = found;
        // The stateless protocol drops a tool whose `x-mcp-header` annotations break its rules.
        if client.is_modern() {
            found.retain(|tool| !invalid_param_headers(&tool["inputSchema"]));
        }
        locked(&self.inner).listed_at = Some(Instant::now());
        Ok(self.filter(found))
    }

    pub async fn refresh(&self) {
        let client = {
            let inner = locked(&self.inner);
            if inner.state != "connected" || inner.listed_at.is_some_and(|at| at.elapsed() < RELIST_AFTER) {
                return;
            }
            inner.client.clone()
        };
        let Some(client) = client else { return };
        // A failing server must not fail a search.
        match self.list(&client).await {
            Ok(tools) => self.replace_tools(tools),
            Err(error) => self.fail(&format!("listing tools failed: {error}")),
        }
    }

    fn replace_tools(&self, tools: Vec<Value>) {
        let names = |tools: &[Value]| -> std::collections::BTreeSet<String> {
            tools.iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect()
        };
        let (before, after) = {
            let mut inner = locked(&self.inner);
            let before = names(&inner.tools);
            inner.tools = tools;
            (before, names(&inner.tools))
        };
        if before != after {
            let added: Vec<_> = after.difference(&before).collect();
            let removed: Vec<_> = before.difference(&after).collect();
            (self.publish)(
                "mcp.tools_changed",
                json!({"server": self.config.name, "added": added, "removed": removed}),
            );
        }
    }

    async fn start(&self) -> Result<Arc<Client>, String> {
        let config = &self.config;
        let mut log = None;
        if config.transport == "stdio" {
            let path = self.log_file.clone();
            log = tokio::task::spawn_blocking(move || {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let full = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES);
                if full {
                    std::fs::File::create(&path)?;
                }
                std::fs::OpenOptions::new().create(true).append(true).open(&path)
            })
            .await
            .map_err(|e| e.to_string())?
            .map(Some)
            .map_err(|e| format!("OSError: {e}"))?;
        }
        // Only a stored sign-in sends a token (and refreshes it). Without one the connection only notes a
        // 401, so a background connect never registers a client at the server.
        let mut auth = None;
        if config.oauth.is_some() && config.transport != "stdio" {
            let (scope, captured) = (self.scope.clone(), config.clone());
            let signed_in = tokio::task::spawn_blocking(move || oauth_store::signed_in(&scope, &captured));
            if signed_in.await.unwrap_or(false) {
                auth = Some(Arc::new(Auth::new(&self.scope, config)));
            }
        }
        self.check().map_err(|e| e.0)?;
        Ok(Arc::new(Client::connect(config, log, auth).await?))
    }

    /// Connect, publish, then watch the server until it is stopped or dies.
    async fn serve(&self, client: &Client, ready: &watch::Sender<bool>) -> Result<(), String> {
        let server = client.initialize(self.config.connect_timeout).await?;
        let tools = self.list(client).await?;
        let count = tools.len();
        let instructions = sanitize(server["instructions"].as_str().unwrap_or(""), true);
        {
            let mut inner = locked(&self.inner);
            inner.tools = tools;
            inner.instructions = nx_base::compat::py_strip(&clip(&instructions, 600)).to_string();
            inner.state = "connected";
            inner.error = None;
            inner.failures = 0;
            inner.auth_required = false;
        }
        (self.publish)("mcp.connected", json!({"server": self.config.name, "tools": count}));
        let _ = ready.send(true);
        loop {
            tokio::select! {
                () = client.closed() => return Err("MCPError: Connection closed".into()),
                () = tokio::time::sleep(HEALTH_INTERVAL) => {}
                // Python relists only on the timer; a server that says its list changed is relisted at once.
                () = client.tools_changed() => {}
            }
            let tools = tokio::time::timeout(HEALTH_TIMEOUT, self.list(client))
                .await
                .map_err(|_| "TimeoutError".to_string())??;
            self.replace_tools(tools);
        }
    }

    async fn run(self: Arc<Self>, stop: CancellationToken, ready: watch::Sender<bool>) {
        // Re-check in the task that actually starts the process: editing the entry between `connect()`
        // and this point must stop the spawn.
        if !stop.is_cancelled() {
            match self.check() {
                Err(error) => self.fail(&error.0),
                Ok(()) => {
                    let mut client = None;
                    let outcome = stop
                        .run_until_cancelled(async {
                            let started = self.start().await?;
                            client = Some(started.clone());
                            locked(&self.inner).client = Some(started.clone());
                            self.serve(&started, &ready).await
                        })
                        .await;
                    if let Some(Err(error)) = outcome
                        && !stop.is_cancelled()
                    {
                        if self.config.oauth.is_some() && client.as_ref().is_some_and(|c| c.challenge().is_some()) {
                            locked(&self.inner).auth_required = true;
                            self.fail(SIGN_IN_REQUIRED);
                        } else {
                            self.fail(&error);
                        }
                    }
                    if let Some(client) = client {
                        client.close().await;
                    }
                }
            }
        }
        let was_connected = {
            let mut inner = locked(&self.inner);
            inner.client = None;
            let connected = inner.state == "connected";
            if connected {
                inner.state = "idle";
            }
            connected
        };
        if was_connected {
            (self.publish)("mcp.disconnected", json!({"server": self.config.name}));
        }
        let _ = ready.send(true);
    }

    fn fail(&self, reason: &str) {
        let reason = clip(&sanitize(reason, false), 300);
        let first = {
            let mut inner = locked(&self.inner);
            let first = inner.state != "failed";
            inner.state = "failed";
            inner.error = Some(reason.clone());
            inner.failures += 1;
            let delay = BACKOFF[inner.failures.min(BACKOFF.len()).saturating_sub(1)];
            inner.retry_after = Some(Instant::now() + Duration::from_secs(delay));
            inner.stop.cancel();
            first
        };
        if first {
            (self.publish)("mcp.failed", json!({"server": self.config.name, "error": reason}));
        }
    }

    async fn live_client(self: &Arc<Self>) -> Result<Arc<Client>, McpUnavailable> {
        self.connect().await?;
        self.check()?;
        let client = locked(&self.inner).client.clone();
        client.ok_or_else(|| self.down())
    }

    /// The raw `CallToolResult` (`content`, `structuredContent`, `isError`).
    pub async fn call(self: &Arc<Self>, tool: &str, arguments: Value) -> Result<Value, McpUnavailable> {
        let client = self.live_client().await?;
        // An edit may have landed while `connect()` waited. Check again immediately before handing the
        // call to the transport so a stale connection never executes it.
        self.check()?;
        let params = json!({"name": tool, "arguments": arguments});
        let schema = locked(&self.inner).tools.iter().find(|t| t["name"] == tool).map(|t| t["inputSchema"].clone());
        let headers = schema.map(|s| crate::transport::param_headers(&s, &params["arguments"])).unwrap_or_default();
        let result = client
            .request_with("tools/call", params, self.config.call_timeout, headers)
            .await
            .and_then(|result| self.validate_result(tool, result));
        result.map_err(|error| {
            if self.config.oauth.is_some() && client.challenge().is_some() {
                locked(&self.inner).auth_required = true;
                self.fail(SIGN_IN_REQUIRED);
                return unavailable(format!("server {} is unavailable: {SIGN_IN_REQUIRED}", self.config.name));
            }
            let gone = locked(&self.inner).client.is_none();
            let lower = error.to_lowercase();
            if gone || lower.contains("closed") || lower.contains("connection") {
                self.fail(&error);
                return unavailable(format!("server {} is unavailable: {error}", self.config.name));
            }
            unavailable(format!("{}/{tool} failed: {error}", self.config.name))
        })
    }

    /// A tool that declares an output schema must answer with structured content that fits it.
    fn validate_result(&self, tool: &str, result: Value) -> Result<Value, String> {
        if result["isError"] == true {
            return Ok(result);
        }
        let schema = locked(&self.inner)
            .tools
            .iter()
            .find(|t| t["name"] == tool)
            .and_then(|t| t.get("outputSchema").filter(|s| !s.is_null()).cloned());
        let Some(schema) = schema else { return Ok(result) };
        let Some(structured) = result.get("structuredContent") else {
            return Err(format!(
                "RuntimeError: Tool {tool} has an output schema but did not return structured content"
            ));
        };
        // Without a resolver a `$ref` outside the document is an invalid schema, never fetched.
        let validator = jsonschema::validator_for(&schema)
            .map_err(|e| format!("RuntimeError: Invalid schema for tool {tool}: {e}"))?;
        if let Err(error) = validator.validate(structured) {
            return Err(format!("RuntimeError: Invalid structured content returned by tool {tool}: {error}"));
        }
        Ok(result)
    }

    /// One resources/prompts request on a live connection; a refusal or failure is [`McpUnavailable`].
    async fn ask(self: &Arc<Self>, what: &str, params: Option<Value>, key: &str) -> Result<Vec<Value>, McpUnavailable> {
        let client = self.live_client().await?;
        let answer = match params {
            None => self.pages(&client, what, key, 20, MAX_LISTED).await,
            Some(params) => client
                .request(what, params, self.config.call_timeout)
                .await
                .map(|mut r| r.get_mut(key).and_then(|v| v.as_array_mut()).map(std::mem::take).unwrap_or_default()),
        };
        answer.map_err(|e| unavailable(format!("{} {what} failed: {e}", self.config.name)))
    }

    pub async fn list_resources(self: &Arc<Self>) -> Result<Vec<Value>, McpUnavailable> {
        let found = self.ask("resources/list", None, "resources").await?;
        let text = |v: &Value, limit| clip(&sanitize(v.as_str().unwrap_or(""), false), limit);
        Ok(found
            .iter()
            .take(MAX_LISTED)
            .map(|r| {
                json!({"uri": text(&r["uri"], 500), "name": text(&r["name"], 200),
                    "description": first_line(&sanitize(r["description"].as_str().unwrap_or(""), true), 200),
                    "mime_type": text(&r["mimeType"], 100)})
            })
            .collect())
    }

    /// The resource's text as fenced, bounded untrusted data; binary contents are named, never shown.
    pub async fn read_resource(self: &Arc<Self>, uri: &str) -> Result<String, McpUnavailable> {
        let contents = self.ask("resources/read", Some(json!({"uri": uri})), "contents").await?;
        let blocks: Vec<String> = contents
            .iter()
            .map(|item| {
                let place = clip(&sanitize(item["uri"].as_str().unwrap_or(uri), false), 500);
                match item["text"].as_str() {
                    Some(text) => format!("[resource {place}]\n{text}"),
                    None => {
                        let size = item["blob"].as_str().map_or(0, str::len) * 3 / 4;
                        format!("[binary resource {place} ({size} bytes) not shown]")
                    }
                }
            })
            .collect();
        let body = if blocks.is_empty() { "(the resource is empty)".into() } else { blocks.join("\n\n") };
        Ok(bridge::fence(&body, &self.config.name, "resource", bridge::MAX_TEXT_CHARS))
    }

    pub async fn list_prompts(self: &Arc<Self>) -> Result<Vec<Value>, McpUnavailable> {
        let found = self.ask("prompts/list", None, "prompts").await?;
        let text = |v: &Value, limit| clip(&sanitize(v.as_str().unwrap_or(""), false), limit);
        let line = |v: &Value| first_line(&sanitize(v.as_str().unwrap_or(""), true), 200);
        Ok(found
            .iter()
            .take(MAX_LISTED)
            .map(|p| {
                let arguments: Vec<Value> = p["arguments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| {
                        json!({"name": text(&a["name"], 100), "required": a["required"] == true,
                            "description": line(&a["description"])})
                    })
                    .collect();
                json!({"name": text(&p["name"], 200), "description": line(&p["description"]), "arguments": arguments})
            })
            .collect())
    }

    /// The prompt's messages as fenced, bounded untrusted data. Nothing is sent to a session.
    pub async fn get_prompt(self: &Arc<Self>, name: &str, arguments: Option<Value>) -> Result<String, McpUnavailable> {
        let mut params = json!({"name": name});
        if let Some(arguments) = arguments.filter(|a| a.as_object().is_some_and(|m| !m.is_empty())) {
            params["arguments"] = arguments;
        }
        let messages = self.ask("prompts/get", Some(params), "messages").await?;
        let lines: Vec<String> = messages
            .iter()
            .map(|message| {
                let content = &message["content"];
                let kind = content["type"].as_str().unwrap_or("");
                let body = if kind == "text" {
                    content["text"].as_str().unwrap_or("").to_string()
                } else {
                    format!("[{} content not shown]", if kind.is_empty() { "unsupported" } else { kind })
                };
                let role = clip(&sanitize(message["role"].as_str().unwrap_or(""), false), 20);
                format!("{role}: {body}")
            })
            .collect();
        let body = if lines.is_empty() { "(the prompt has no messages)".into() } else { lines.join("\n\n") };
        Ok(bridge::fence(&body, &self.config.name, "prompt", bridge::MAX_TEXT_CHARS))
    }

    pub async fn close(&self) {
        let task = {
            let mut inner = locked(&self.inner);
            inner.stop.cancel();
            inner.task.take()
        };
        if let Some(mut task) = task
            && tokio::time::timeout(Duration::from_secs(10), &mut task).await.is_err()
        {
            task.abort();
            let _ = task.await;
        }
        let mut inner = locked(&self.inner);
        if inner.state == "connected" || inner.state == "connecting" {
            inner.state = "idle";
        }
    }

    pub fn status(&self) -> Map<String, Value> {
        let (state, error, tools, required) = {
            let inner = locked(&self.inner);
            (inner.state, inner.error.clone(), inner.tools.len(), inner.auth_required)
        };
        let mut row = Map::new();
        row.insert("server".into(), self.config.name.clone().into());
        row.insert("state".into(), state.into());
        row.insert("error".into(), error.into());
        row.insert("tools".into(), tools.into());
        row.extend(self.config.describe());
        if self.config.oauth.is_some() && self.config.transport != "stdio" {
            row.insert("auth".into(), auth_label(&self.scope, &self.config, required).into());
        }
        row
    }
}

/// `signed_in`, `required` (the server answered 401) or `none` (not signed in yet).
pub fn auth_label(scope: &str, config: &ServerConfig, required: bool) -> &'static str {
    if oauth_store::signed_in(scope, config) && !required {
        "signed_in"
    } else if required {
        "required"
    } else {
        "none"
    }
}

const SIGN_IN_REQUIRED: &str = "sign-in required: sign in to this server in Settings, or run `nexus mcp login`";

/// The tools an index was built from.
type IndexKey = Vec<(String, Vec<String>)>;

#[derive(Default)]
struct Servers {
    stamped: Option<String>,
    connections: BTreeMap<String, Arc<Connection>>,
    invalid: Vec<(String, String)>,
    closing: Vec<JoinHandle<()>>,
    index: Option<(IndexKey, Arc<Index>)>,
}

pub struct McpManager {
    publish: Publish,
    read_servers: ReadServers,
    stamp: Stamp,
    workspace: String,
    log_dir: Option<String>,
    guard: Option<Guard>,
    this: Weak<McpManager>,
    inner: Mutex<Servers>,
}

impl McpManager {
    pub fn new(publish: Publish, read_servers: ReadServers, stamp: Stamp) -> Arc<Self> {
        Self::scoped(publish, read_servers, stamp, "", None, None)
    }

    pub fn scoped(
        publish: Publish,
        read_servers: ReadServers,
        stamp: Stamp,
        workspace: &str,
        log_dir: Option<String>,
        guard: Option<Guard>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            publish,
            read_servers,
            stamp,
            workspace: workspace.into(),
            log_dir,
            guard,
            this: this.clone(),
            inner: Default::default(),
        })
    }

    /// Read `[mcp.servers]` again: new servers appear, changed or removed ones close, the rest keep
    /// running.
    pub fn configure(&self) {
        let stamped = (self.stamp)();
        let (servers, invalid) = parse_all(&(self.read_servers)(), &self.workspace);
        let mut inner = locked(&self.inner);
        inner.stamped = Some(stamped);
        inner.invalid = invalid;
        let servers: HashMap<String, ServerConfig> = servers.into_iter().collect();
        let stale: Vec<String> = inner
            .connections
            .iter()
            .filter(|(name, c)| servers.get(*name) != Some(&c.config))
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            let Some(old) = inner.connections.remove(&name) else { continue };
            old.retire();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                inner.closing.push(runtime.spawn(async move { old.close().await }));
            }
        }
        for (name, config) in servers {
            if inner.connections.contains_key(&name) {
                continue;
            }
            let this = self.this.clone();
            let guard: Guard = Arc::new(move |config| match this.upgrade() {
                Some(manager) => manager.validate(config),
                None => Err(unavailable("MCP is shutting down")),
            });
            let log = log_path(self.log_dir.as_deref(), &name);
            let connection = Connection::new(config, self.publish.clone(), log, Some(guard), self.connections_scope());
            inner.connections.insert(name, connection);
        }
    }

    /// Refuse a connection whose captured entry is no longer the current one.
    fn validate(&self, config: &ServerConfig) -> Result<(), McpUnavailable> {
        self.ready();
        if let Some(guard) = &self.guard {
            guard(config)?;
            // The guard may have reconciled a changed file and replaced this connection.
            self.ready();
        }
        match locked(&self.inner).connections.get(&config.name) {
            Some(current) if current.config == *config => Ok(()),
            _ => Err(unavailable(format!(
                "server {} changed since this connection was read; use the current definition",
                config.name
            ))),
        }
    }

    pub fn connections_scope(&self) -> &str {
        self.log_dir.as_deref().unwrap_or("global")
    }

    pub fn closing(&self) -> bool {
        locked(&self.inner).closing.iter().any(|t| !t.is_finished())
    }

    /// Wait for connections retired by `configure()` to finish closing.
    pub async fn settle(&self) {
        loop {
            let tasks = std::mem::take(&mut locked(&self.inner).closing);
            if tasks.is_empty() {
                return;
            }
            join_all(tasks).await;
        }
    }

    /// Apply an edit and finish its stale cancellations before using a connection.
    async fn ensure_current(&self) {
        self.ready();
        while self.closing() {
            self.settle().await;
            self.ready();
        }
    }

    pub fn log_path(&self, name: &str) -> PathBuf {
        log_path(self.log_dir.as_deref(), name)
    }

    fn ready(&self) {
        let stamp = (self.stamp)();
        if locked(&self.inner).stamped.as_ref() != Some(&stamp) {
            self.configure();
        }
    }

    pub fn names(&self, enabled_only: bool) -> Vec<String> {
        self.ready();
        locked(&self.inner)
            .connections
            .iter()
            .filter(|(_, c)| c.config.enabled || !enabled_only)
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// The connection of a name as last configured, if any.
    pub fn get(&self, name: &str) -> Option<Arc<Connection>> {
        locked(&self.inner).connections.get(name).cloned()
    }

    pub fn status(&self) -> Vec<Value> {
        self.ready();
        let (connections, mut invalid) = {
            let inner = locked(&self.inner);
            (inner.connections.values().cloned().collect::<Vec<_>>(), inner.invalid.clone())
        };
        let mut rows: Vec<Value> = connections
            .iter()
            .map(|c| {
                let mut row = c.status();
                if !c.config.enabled {
                    row.insert("state".into(), "disabled".into());
                }
                row.into()
            })
            .collect();
        invalid.sort();
        rows.extend(
            invalid
                .iter()
                .map(|(n, e)| json!({"server": n, "state": "invalid", "error": e, "tools": 0, "enabled": false})),
        );
        rows
    }

    fn known(&self, name: &str) -> Result<Arc<Connection>, McpUnavailable> {
        self.ready();
        let inner = locked(&self.inner);
        if let Some((_, error)) = inner.invalid.iter().find(|(n, _)| n == name) {
            return Err(unavailable(format!("server {name} has an invalid entry: {error}")));
        }
        let found = inner.connections.get(name).cloned();
        found.ok_or_else(|| unavailable(format!("no MCP server named {}", py_repr(name))))
    }

    /// One valid entry, enabled or not (sign-in works on a switched-off server).
    pub fn config_for(&self, name: &str) -> Result<ServerConfig, McpUnavailable> {
        Ok(self.known(name)?.config.clone())
    }

    pub fn connection(&self, name: &str) -> Result<Arc<Connection>, McpUnavailable> {
        let connection = self.known(name)?;
        if !connection.config.enabled {
            return Err(unavailable(format!("server {name} is switched off in Settings")));
        }
        Ok(connection)
    }

    /// Bring every named server online, in parallel. `{name: null}` when connected, else the reason it
    /// is not.
    pub async fn connect_all(&self, names: &[String]) -> Map<String, Value> {
        self.ensure_current().await;
        let results = join_all(names.iter().map(|name| async move {
            let result = match self.connection(name) {
                Ok(connection) => connection.connect().await,
                Err(error) => Err(error),
            };
            (name.clone(), result.err().map_or(Value::Null, |e| e.0.into()))
        }))
        .await;
        results.into_iter().collect()
    }

    /// The connected servers among `names` (see [`McpApi::listing_rows`]).
    pub fn rows(&self, names: &[String]) -> Vec<Value> {
        names
            .iter()
            .filter_map(|n| self.get(n))
            .filter(|c| c.state() == "connected")
            .map(|c| {
                let inner = locked(&c.inner);
                json!({"server": c.config.name, "instructions": inner.instructions, "tools": inner.tools})
            })
            .collect()
    }

    pub async fn restart(&self, name: &str) -> Result<Value, McpUnavailable> {
        self.ensure_current().await;
        let connection = self.connection(name)?;
        connection.close().await;
        {
            let mut inner = locked(&connection.inner);
            (inner.failures, inner.retry_after, inner.state, inner.error) = (0, None, "idle", None);
        }
        let _ = connection.connect().await; // the returned status says what happened
        Ok(connection.status().into())
    }

    /// Close and forget one connection now (its entry changed or was removed).
    pub async fn drop_server(&self, name: &str) {
        let connection = locked(&self.inner).connections.remove(name);
        if let Some(connection) = connection {
            connection.retire();
            connection.close().await;
        }
    }

    /// Connect what is needed and rank its tools; `errors` lists servers that could not be reached.
    pub async fn search(&self, query: &str, servers: &[String], server: Option<&str>, limit: i64) -> SearchResult {
        self.ensure_current().await;
        let wanted: Vec<String> = match server {
            Some(server) => vec![server.to_string()],
            None => servers.to_vec(),
        };
        let errors: Vec<String> = join_all(wanted.iter().map(|name| async move {
            let connection = self.connection(name)?;
            connection.connect().await?;
            connection.refresh().await;
            Ok::<_, McpUnavailable>(())
        }))
        .await
        .into_iter()
        .filter_map(|r| r.err().map(|e| e.0))
        .collect();
        let tools: BTreeMap<String, Vec<Value>> = wanted
            .iter()
            .filter_map(|n| self.get(n))
            .filter(|c| c.state() == "connected")
            .map(|c| (c.config.name.clone(), c.tools()))
            .collect();
        let key: IndexKey =
            tools.iter().map(|(n, ts)| (n.clone(), ts.iter().map(Value::to_string).collect())).collect();
        let index = {
            let mut inner = locked(&self.inner);
            match &inner.index {
                Some((old, index)) if *old == key => index.clone(),
                _ => {
                    let index = Arc::new(Index::new(&tools));
                    inner.index = Some((key, index.clone()));
                    index
                }
            }
        };
        let mut result = index.search(query, server, limit);
        result.errors.extend(errors);
        result
    }

    /// `server/tool` to its connection and tool name (known only once connected).
    pub fn find(&self, target: &str) -> Result<(Arc<Connection>, String), McpUnavailable> {
        let (server, tool) = target.split_once('/').unwrap_or((target, ""));
        if tool.is_empty() {
            return Err(unavailable("name the tool as server/tool, as `mcp_search` shows it"));
        }
        let connection = self.connection(server)?;
        let tools = connection.tools();
        let names = tools.iter().filter_map(|t| t["name"].as_str());
        if names.clone().any(|n| n == tool) {
            return Ok((connection, tool.to_string()));
        }
        let close: Vec<String> = names
            .filter(|n| n.to_lowercase().contains(&tool.to_lowercase()))
            .take(3)
            .map(|n| format!("{server}/{n}"))
            .collect();
        let hint = if close.is_empty() { String::new() } else { format!(" (closest: {})", close.join(", ")) };
        if connection.state() != "connected" {
            return Err(unavailable(format!("server {server} is not connected yet; run `mcp_search` for it first")));
        }
        Err(unavailable(format!("{server} has no tool {}; search again{hint}", py_repr(tool))))
    }

    /// The raw result of `server/tool`, with `is_error` and `structured_content` as Python names them.
    pub async fn call_raw(&self, target: &str, arguments: Value) -> Result<Value, McpUnavailable> {
        self.ensure_current().await;
        let (connection, tool) = self.find(target)?;
        let mut result = connection.call(&tool, arguments).await?;
        Ok(json!({
            "is_error": result["isError"] == true,
            "content": result.get_mut("content").map(Value::take).unwrap_or_else(|| json!([])),
            "structured_content": result.get_mut("structuredContent").map(Value::take).unwrap_or_default(),
        }))
    }

    /// `(fenced text, is_error)`.
    pub async fn call_tool(
        &self,
        target: &str,
        arguments: Value,
        save: Option<bridge::Save<'_>>,
    ) -> Result<(String, bool), McpUnavailable> {
        let result = self.call_raw(target, arguments).await?;
        let server = target.split('/').next().unwrap_or(target);
        Ok(bridge::convert_result(&result, server, save, bridge::MCP_SOURCE))
    }

    pub async fn resources(&self, name: &str) -> Result<Vec<Value>, McpUnavailable> {
        self.ensure_current().await;
        self.connection(name)?.list_resources().await
    }

    pub async fn read_resource(&self, name: &str, uri: &str) -> Result<String, McpUnavailable> {
        self.ensure_current().await;
        self.connection(name)?.read_resource(uri).await
    }

    pub async fn prompts(&self, name: &str) -> Result<Vec<Value>, McpUnavailable> {
        self.ensure_current().await;
        self.connection(name)?.list_prompts().await
    }

    pub async fn get_prompt(
        &self,
        name: &str,
        prompt: &str,
        arguments: Option<Value>,
    ) -> Result<String, McpUnavailable> {
        self.ensure_current().await;
        self.connection(name)?.get_prompt(prompt, arguments).await
    }

    /// `(qualified name for permission rules, read-only)` of a `server/tool`; unknown means a mutating
    /// call.
    pub fn approval_of(&self, target: &str) -> (String, bool) {
        let (server, tool) = target.split_once('/').unwrap_or((target, ""));
        let name = bridge::qualified_name(server, tool);
        let read_only =
            self.get(server).and_then(|c| c.tools().iter().find(|t| t["name"] == tool).map(bridge::read_only));
        (name, read_only.unwrap_or(false))
    }

    /// Every `(server, tool)` known from the named connections (all of them when `names` is `None`).
    pub fn targets(&self, names: Option<&[String]>) -> Vec<(String, String)> {
        self.ready();
        let connections: Vec<Arc<Connection>> = locked(&self.inner).connections.values().cloned().collect();
        connections
            .iter()
            .filter(|c| names.is_none_or(|n| n.contains(&c.config.name)))
            .flat_map(|c| {
                c.tools()
                    .iter()
                    .filter_map(|t| t["name"].as_str().map(|n| (c.config.name.clone(), n.to_string())))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub async fn close(&self) {
        let (connections, closing) = {
            let mut inner = locked(&self.inner);
            let connections: Vec<Arc<Connection>> = std::mem::take(&mut inner.connections).into_values().collect();
            (connections, std::mem::take(&mut inner.closing))
        };
        for connection in &connections {
            connection.retire();
        }
        tokio::join!(join_all(connections.iter().map(|c| c.close())), join_all(closing));
    }
}

/// The fenced listing of [`McpManager::rows`], in the order given; `""` without rows.
pub fn render_listing(rows: &[Value], full: bool, max_listed: usize) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or("").to_string();
    let tools = |row: &Value| row["tools"].as_array().cloned().unwrap_or_default();
    let total: usize = rows.iter().map(|r| tools(r).len()).sum();
    if full {
        let definitions: Vec<Value> = rows
            .iter()
            .flat_map(|row| {
                tools(row)
                    .iter()
                    .map(|t| {
                        json!({"tool": format!("{}/{}", text(row, "server"), text(t, "name")),
                            "description": text(t, "description"), "input_schema": bridge::input_schema(t),
                            "may_change_state": !bridge::read_only(t)})
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let body = py_dumps(&definitions.into(), &PyOptions::default().unicode().indented(1));
        return bridge::fence(&body, "mcp", "tool-definitions", bridge::MAX_LISTING_CHARS);
    }
    let mut lines = Vec::new();
    for row in rows {
        let server = text(row, "server");
        if total <= max_listed {
            for t in tools(row) {
                lines.push(format!("{server}/{}: {}", text(&t, "name"), first_line(&text(&t, "description"), 200)));
            }
        } else {
            let instructions = text(row, "instructions");
            let about = if instructions.is_empty() { &server } else { &instructions };
            lines.push(format!("{server} ({} tools): {about}", tools(row).len()));
        }
    }
    if total > max_listed {
        lines.push(format!("{total} tools in all, more than {max_listed}: find them with `mcp_tool_search`."));
    }
    let body = if lines.is_empty() { "(no tools)".into() } else { lines.join("\n") };
    bridge::fence(&body, "mcp", "tool-list", bridge::MAX_LISTING_CHARS)
}

#[async_trait]
impl McpApi for McpManager {
    fn names(&self, enabled_only: bool) -> Vec<String> {
        McpManager::names(self, enabled_only)
    }
    async fn connect_all(&self, names: Vec<String>) -> CoreResult<Value> {
        Ok(McpManager::connect_all(self, &names).await.into())
    }
    fn check(&self, name: &str) -> CoreResult<()> {
        self.connection(name).map(drop).map_err(CoreError::from)
    }
    fn connection_state(&self, name: &str) -> Option<Value> {
        self.get(name).map(|c| json!({"state": c.state(), "error": c.error()}))
    }
    fn listing_rows(&self, names: &[String]) -> Vec<Value> {
        self.rows(names)
    }
    fn listing(&self, rows: &[Value], full: bool, max_listed: usize) -> String {
        render_listing(rows, full, max_listed)
    }
    fn approval(&self, target: &str) -> CoreResult<(String, bool)> {
        Ok(self.approval_of(target))
    }
    async fn call(&self, target: &str, args: Value) -> CoreResult<Value> {
        Ok(self.call_raw(target, args).await?)
    }
}
