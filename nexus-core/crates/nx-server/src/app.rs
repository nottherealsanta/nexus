//! The application layer of `server.py`: routing, token check, error envelope, idempotency keys,
//! request timing, GZip and body limits.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use futures::{Stream, StreamExt};
use nx_base::json::{self, PyOptions};
use nx_browser::install::Installer;
use nx_files::file_watch::FileWatches;
use nx_runtime::Runtime;
use nx_services::push::{PushService, WebPushSender};
use nx_services::wake::WakeService;
use nx_store::NewMutation;
use nx_types::{CoreError, EventSink, Publish};
use nx_voice::manager::VoiceManager;
use nx_voice::speech::SpeechService;
use nx_workers::TerminalService;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::client_views::ClientViews;
use crate::http::{Body, BodySource, HttpRequest, HttpResponse, Query, error_response, json_object};
use crate::idempotency::{self, MutationLocks};
use crate::pwa::PwaHost;
use crate::recorder::Recorder;
use crate::voice::TtsJob;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const API_VERSION_MAJOR: i64 = 1;
pub const API_VERSION_MINOR: i64 = 8;

pub const MAX_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_PROMPT_BYTES: usize = 12 * 1024 * 1024;
pub const MAX_FILE_BODY_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_RECORDER_JSON: usize = 4096;
/// `voice.audio.MAX_WAV_BYTES = 44 + 16000 * 1 * 2 * 3600`.
pub const MAX_WAV_BYTES: usize = 44 + 16_000 * 2 * 3600;
pub const GZIP_MINIMUM_SIZE: usize = 500;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
pub type Handler = fn(Arc<App>, Ctx) -> BoxFuture<Result<HttpResponse, CoreError>>;

/// One `starlette.routing.Route`: a path pattern, the methods it answers and its handler.
#[derive(Clone, Copy)]
pub struct RouteSpec {
    pub methods: &'static [&'static str],
    pub pattern: &'static str,
    pub wrapped: bool,
    pub handler: Handler,
}

/// The code this process runs, and how to ask what the executable on disk is now.
pub struct Config {
    pub token: String,
    pub url: String,
    pub code: String,
    pub code_on_disk: Arc<dyn Fn() -> String + Send + Sync>,
}

impl Config {
    pub fn new(token: impl Into<String>, url: impl Into<String>) -> Self {
        let code = crate::source::fingerprint();
        Self { token: token.into(), url: url.into(), code, code_on_disk: Arc::new(crate::source::fingerprint) }
    }
}

pub struct App {
    pub runtime: Arc<Runtime>,
    pub token: String,
    pub url: String,
    pub code: String,
    pub code_on_disk: Arc<dyn Fn() -> String + Send + Sync>,
    pub client_views: Arc<ClientViews>,
    pub mutation_locks: MutationLocks,
    pub shutdown: CancellationToken,
    pub open_streams: AtomicUsize,
    pub started: f64,
    /// Requests that change something run here, so a client that disconnects cannot cancel them.
    pub owned: TaskTracker,
    /// Held while the native folder picker is open.
    pub picker_lock: tokio::sync::Mutex<()>,
    pub file_watches: FileWatches,
    /// The running file grep per (project, session or worktree, root); a newer one cancels it.
    pub greps: Mutex<HashMap<(String, String, String), CancellationToken>>,
    /// Serializes settings writes.
    pub config_lock: tokio::sync::Mutex<()>,
    /// The settings revision last announced on the bus; settings writes update it under `config_lock`
    /// so the file watcher does not announce the same write twice.
    pub config_revision: Mutex<Option<String>>,
    /// MCP sign-ins removed since start (`scope:name`): their state reads `signed_out`, not `idle`.
    pub signed_out: Mutex<HashSet<String>>,
    /// MCP sign-ins in progress.
    pub logins: Arc<nx_mcp::oauth::Logins>,
    /// The user's terminals.
    pub terminals: Arc<TerminalService>,
    pub providers: crate::routes::providers::State,
    voice: std::sync::OnceLock<VoiceManager>,
    speech: std::sync::OnceLock<SpeechService>,
    pub tts_job: Mutex<TtsJob>,
    pub wake: Arc<WakeService>,
    pub push: PushService,
    pub pwa: PwaHost,
    pub search: Arc<nx_tools::searchservice::Service>,
    recorder: Mutex<Option<Arc<Recorder>>>,
    timings: Mutex<Vec<Value>>,
    /// The Nexus Browser download; settable before first use (tests with a local archive).
    pub browser_install: std::sync::OnceLock<Arc<Installer>>,
    /// The WebRTC offer prepared ahead of a GPT-Live call; `serve` runs it.
    pub live_pool: std::sync::OnceLock<Arc<nx_voice::live::warm::WarmPeerPool>>,
}

pub fn build_app(runtime: Arc<Runtime>, token: &str, url: &str) -> Arc<App> {
    build_app_with(runtime, Config::new(token, url))
}

pub fn build_app_with(runtime: Arc<Runtime>, config: Config) -> Arc<App> {
    let weak = Arc::downgrade(&runtime);
    let file_watches = FileWatches::new(Arc::new(move |kind: &str, data: Value| {
        if let Some(runtime) = weak.upgrade() {
            nx_files::worktrees::invalidate_event(kind, &data);
            if let Err(error) = runtime.bus.publish(kind, data, Publish::default()) {
                tracing::warn!("publishing {kind} failed: {}", error.message());
            }
        }
    }));
    let providers = crate::routes::providers::State::new(runtime.store.db().path().to_path_buf());
    let database = runtime.store.db().path().to_path_buf();
    let terminals = Arc::new(crate::routes::terminals::service(&database).expect("the terminal service"));
    let weak = Arc::downgrade(&runtime);
    let logins = Arc::new(nx_mcp::oauth::Logins::new(move |kind: &str, data: Value| {
        if let Some(runtime) = weak.upgrade()
            && let Err(error) = runtime.bus.publish(kind, data, Publish::default())
        {
            tracing::warn!("publishing {kind} failed: {}", error.message());
        }
    }));
    let client_views = ClientViews::new();
    let wake = crate::wake::service(Arc::new(runtime.bus.clone()), client_views.clone());
    let push = PushService::new(None, Arc::new(WebPushSender::default()), None, nx_services::system_clock());
    let pwa = PwaHost::new(Arc::new(runtime.bus.clone()), Default::default());
    let config_revision = nx_config::ConfigFile::user()
        .ok()
        .and_then(|file| file.read().ok())
        .and_then(|data| data["revision"].as_str().map(str::to_owned));
    runtime.set_core_env(&config.url, &config.token);
    let weak = runtime.weak();
    client_views.on_detach(Arc::new(move |stream_id: &str| {
        if let Some(runtime) = weak.upgrade() {
            runtime.browser().detach_viewer_client(stream_id);
        }
    }));
    let app = Arc::new(App {
        runtime,
        token: config.token,
        url: config.url,
        code: config.code,
        code_on_disk: config.code_on_disk,
        client_views,
        mutation_locks: MutationLocks::default(),
        shutdown: CancellationToken::new(),
        open_streams: AtomicUsize::new(0),
        started: nx_base::time::now(),
        owned: TaskTracker::new(),
        picker_lock: Default::default(),
        file_watches,
        greps: Default::default(),
        config_lock: Default::default(),
        config_revision: Mutex::new(config_revision),
        signed_out: Default::default(),
        providers,
        logins,
        terminals,
        voice: Default::default(),
        speech: Default::default(),
        tts_job: Default::default(),
        wake,
        push,
        pwa,
        search: Arc::new(nx_tools::searchservice::Service::new(crate::search_url)),
        recorder: Default::default(),
        timings: Mutex::new(Vec::new()),
        browser_install: Default::default(),
        live_pool: Default::default(),
    });
    crate::wake::warm_on_hold(&app);
    if let Err(error) = crate::services::install(&app.runtime).and_then(|_| crate::manager_live::install(&app, None)) {
        tracing::error!("the services did not start: {}", error.message());
    }
    app
}

/// One in-flight request: path params, query, headers and the body (read at most once).
pub struct Ctx {
    pub params: Vec<(String, String)>,
    pub query: Query,
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub peer: Option<IpAddr>,
    /// In a mutex only so that `&Ctx` can be held across an await.
    body: Mutex<BodySource>,
    cached: Option<Vec<u8>>,
    /// `request.state.mutation`: set for a keyed `/prompt` or `/continue` so the runtime records the
    /// acceptance with the turn.
    pub mutation: Option<NewMutation>,
}

impl Ctx {
    pub fn param(&self, name: &str) -> &str {
        self.params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or("")
    }

    pub fn query_param(&self, name: &str) -> &str {
        self.query.get(name).unwrap_or("")
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn is_local(&self, url: &str) -> bool {
        let request = HttpRequest {
            method: self.method.clone(),
            path: self.path.clone(),
            query_string: String::new(),
            headers: self.headers.clone(),
            body: BodySource::Bytes(Vec::new()),
            peer: self.peer,
        };
        crate::local::local(&request, url)
    }

    /// `request.stream()`: the body in pieces. A broken connection ends the stream early, which the readers'
    /// length, JSON and checksum checks refuse.
    pub fn body_stream(&mut self) -> std::pin::Pin<Box<dyn Stream<Item = Vec<u8>> + Send>> {
        if let Some(bytes) = &self.cached {
            return Box::pin(futures::stream::iter([bytes.clone()]));
        }
        let body = self.body.get_mut().unwrap_or_else(PoisonError::into_inner);
        match std::mem::replace(body, BodySource::Bytes(Vec::new())) {
            BodySource::Bytes(bytes) => Box::pin(futures::stream::iter([bytes])),
            BodySource::Incoming(body) => Box::pin(
                body.into_data_stream()
                    .take_while(|chunk| std::future::ready(chunk.is_ok()))
                    .filter_map(|chunk| std::future::ready(chunk.ok().map(|bytes| bytes.to_vec()))),
            ),
        }
    }

    /// The raw body, refusing anything over `limit` with `message` (`request.body()` plus a length check).
    pub async fn raw_body(&mut self, limit: usize, message: &str) -> Result<&[u8], CoreError> {
        if self.cached.is_none() {
            let body = self.body.get_mut().unwrap_or_else(PoisonError::into_inner);
            let bytes = match std::mem::replace(body, BodySource::Bytes(Vec::new())) {
                BodySource::Bytes(bytes) => {
                    if bytes.len() > limit {
                        return Err(CoreError::Invalid(message.to_owned()));
                    }
                    bytes
                }
                BodySource::Incoming(body) => {
                    let read = axum::body::to_bytes(body, limit.saturating_add(1)).await;
                    match read {
                        Ok(bytes) => {
                            if bytes.len() > limit {
                                return Err(CoreError::Invalid(message.to_owned()));
                            }
                            bytes.to_vec()
                        }
                        Err(_) => return Err(CoreError::Invalid(message.to_owned())),
                    }
                }
            };
            self.cached = Some(bytes);
        }
        Ok(self.cached.as_deref().unwrap_or_default())
    }

    /// `server._body`: the JSON object body, with the route's size limit.
    pub async fn body(&mut self) -> Result<Map<String, Value>, CoreError> {
        let limit = body_limit(&self.method, &self.path);
        let raw = self.raw_body(limit, "request body too large").await?;
        json_object(raw)
    }

    pub async fn json(&mut self, limit: usize, message: &str) -> Result<Map<String, Value>, CoreError> {
        let raw = self.raw_body(limit, message).await?;
        json_object(raw)
    }
}

fn is_recorder_path(path: &str) -> bool {
    path == "/api/recordings" || path.starts_with("/api/recordings/")
}

fn is_wake_path(path: &str) -> bool {
    path == "/api/wake" || path.starts_with("/api/wake/") || path == "/api/voice/playback"
}

/// `_body_limit`: the largest body a route accepts.
pub fn body_limit(method: &str, path: &str) -> usize {
    if path == "/api/voice/transcribe" || path == "/api/browser/ext/transcribe" {
        return MAX_WAV_BYTES;
    }
    if is_recorder_path(path) {
        return MAX_RECORDER_JSON;
    }
    if method == "PUT" && path.ends_with("/file") {
        return MAX_FILE_BODY_BYTES;
    }
    if path == "/api/browser/ext/comment" {
        return MAX_PROMPT_BYTES;
    }
    if path.ends_with("/prompt") { MAX_PROMPT_BYTES } else { MAX_BODY_BYTES }
}

fn mutating(method: &str) -> bool {
    matches!(method, "POST" | "PATCH" | "DELETE")
}

/// Match a Starlette path pattern (`/api/session/{id}/fork`) against a decoded path.
fn match_path(pattern: &str, path: &str) -> Option<Vec<(String, String)>> {
    if !pattern.contains('{') {
        return (pattern == path).then(Vec::new);
    }
    let p: Vec<&str> = pattern.split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    if p.len() != s.len() {
        return None;
    }
    let mut params = Vec::new();
    for (spec, actual) in p.iter().zip(s.iter()) {
        if let Some(name) = spec.strip_prefix('{').and_then(|x| x.strip_suffix('}')) {
            if actual.is_empty() {
                return None;
            }
            params.push((name.to_owned(), (*actual).to_owned()));
        } else if spec != actual {
            return None;
        }
    }
    Some(params)
}

fn route_matches_method(spec: &RouteSpec, method: &str) -> bool {
    spec.methods.contains(&method) || (method == "HEAD" && spec.methods.contains(&"GET"))
}

fn allow_header(spec: &RouteSpec) -> String {
    let mut methods: Vec<&str> = Vec::new();
    for method in spec.methods {
        if *method == "HEAD" {
            continue;
        }
        methods.push(method);
        if *method == "GET" {
            methods.push("HEAD");
        }
    }
    methods.join(", ")
}

pub(crate) fn constant_time_eq(given: &str, expected: &str) -> bool {
    let a = given.as_bytes();
    let b = expected.as_bytes();
    let mut diff = (a.len() ^ b.len()) as u8;
    let max = a.len().max(b.len());
    for index in 0..max {
        let x = *a.get(index).unwrap_or(&0);
        let y = *b.get(index).unwrap_or(&0);
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn thread_cpu() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is plain data the call fills; CLOCK_THREAD_CPUTIME_ID is always available on the targets here.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } == 0;
    if ok { ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9 } else { 0.0 }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round_ties_even() / 10.0
}

/// Path fragments of a URL, percent-decoded. Every route path is ASCII.
fn path_only(target: &str) -> &str {
    target.split_once('?').map_or(target, |(path, _)| path)
}

impl App {
    /// Record the revision a settings write just produced, before announcing it.
    pub fn note_config_revision(&self, revision: &Value) {
        *self.config_revision.lock().unwrap_or_else(PoisonError::into_inner) =
            revision.as_str().map(str::to_owned);
    }

    /// Answer one request as the Starlette app would: routing order, auth, idempotency, the error
    /// envelope, `server-timing`, `x-nexus-trace` and the GZip middleware.
    pub async fn handle(self: &Arc<Self>, req: HttpRequest) -> HttpResponse {
        let query = Query::parse(&req.query_string);
        let trace = req.get_header("x-nexus-trace").map(str::to_owned);
        let accept_gzip = req.get_header("accept-encoding").is_some_and(|value| value.contains("gzip"));
        let specs = crate::routes::specs();
        let mut partial: Option<&RouteSpec> = None;
        for spec in &specs {
            if let Some(params) = match_path(spec.pattern, &req.path) {
                if route_matches_method(spec, &req.method) {
                    let ctx = Ctx {
                        params,
                        query,
                        method: req.method.clone(),
                        path: req.path.clone(),
                        headers: req.headers.clone(),
                        peer: req.peer,
                        body: Mutex::new(req.body),
                        cached: None,
                        mutation: None,
                    };
                    let response = if matches!(req.method.as_str(), "GET" | "HEAD") {
                        self.clone().dispatch(*spec, ctx, trace).await
                    } else {
                        let app = self.clone();
                        let task = self.owned.spawn({
                            let spec = *spec;
                            async move { app.dispatch(spec, ctx, trace).await }
                        });
                        task.await.unwrap_or_else(|error| {
                            tracing::error!("request handler panicked: {error}");
                            HttpResponse::plain(500, "Internal Server Error")
                        })
                    };
                    return gzip_wrap(accept_gzip, response);
                }
                if partial.is_none() {
                    partial = Some(spec);
                }
            }
        }
        if let Some(spec) = partial {
            let allow = allow_header(spec);
            let mut response = HttpResponse::plain(405, "Method Not Allowed");
            response.headers.insert(0, ("allow".into(), allow));
            return gzip_wrap(accept_gzip, response);
        }
        if req.path != "/" {
            let toggled = if req.path.ends_with('/') {
                req.path.trim_end_matches('/').to_owned()
            } else {
                format!("{}/", req.path)
            };
            if !toggled.is_empty() && specs.iter().any(|spec| match_path(spec.pattern, &toggled).is_some()) {
                let host = req.get_header("host").map(str::to_owned).unwrap_or_else(|| {
                    crate::local::parse_url(&self.url).map(|parsed| parsed.authority).unwrap_or_default()
                });
                let mut url = format!("http://{host}{toggled}");
                if !req.query_string.is_empty() {
                    url.push('?');
                    url.push_str(&req.query_string);
                }
                let location = redirect_quote(&url);
                let mut response = HttpResponse::response(307, Vec::new(), None, Vec::new());
                response.set_header("location", location);
                return gzip_wrap(accept_gzip, response);
            }
        }
        let response = HttpResponse::plain(404, "Not Found");
        gzip_wrap(accept_gzip, response)
    }

    async fn dispatch(self: Arc<Self>, spec: RouteSpec, ctx: Ctx, trace: Option<String>) -> HttpResponse {
        if spec.wrapped {
            return self.run_wrapped(&spec, ctx, trace.as_deref()).await;
        }
        match (spec.handler)(self.clone(), ctx).await {
            Ok(response) => response,
            Err(error) => error_response(&error),
        }
    }

    async fn run_wrapped(self: &Arc<Self>, spec: &RouteSpec, ctx: Ctx, trace_header: Option<&str>) -> HttpResponse {
        let started = Instant::now();
        let cpu0 = thread_cpu();
        let method = ctx.method.clone();
        let trace: Option<String> =
            trace_header.map(|text| text.chars().take(64).collect::<String>()).filter(|text| !text.is_empty());
        let mut response = self.wrapped_route(spec, ctx).await;
        let wall = started.elapsed().as_secs_f64() * 1000.0;
        let cpu = (thread_cpu() - cpu0) * 1000.0;
        let (ms, cpu_ms) = (round1(wall), round1(cpu));
        let body_len = match &response.body {
            Body::Bytes(bytes) => Some(bytes.len()),
            Body::Stream(_) => None,
        };
        let entry = json!({
            "at": round3(nx_base::time::now()), "route": format!("{method} {}", spec.pattern),
            "status": response.status, "ms": ms, "cpu_ms": cpu_ms, "bytes": body_len, "trace": trace,
        });
        if let Ok(mut timings) = self.timings.lock() {
            if timings.len() >= 1000 {
                timings.remove(0);
            }
            timings.push(entry);
        }
        let header = format!("app;dur={}, cpu;dur={}", json::py_float_repr(ms), json::py_float_repr(cpu_ms));
        response.set_header("server-timing", header);
        if let Some(trace) = &trace {
            response.set_header("x-nexus-trace", trace.clone());
        }
        response
    }

    async fn wrapped_route(self: &Arc<Self>, spec: &RouteSpec, ctx: Ctx) -> HttpResponse {
        if !self.token.is_empty() {
            let header = ctx.header("authorization").unwrap_or("");
            let mut given = header.strip_prefix("Bearer ").unwrap_or(header);
            if ctx.path == "/api/event" && given.is_empty() {
                given = ctx.query.get("token").unwrap_or("");
            }
            if !constant_time_eq(given, &self.token) {
                return HttpResponse::error(401, "missing or wrong token (see daemon.json)");
            }
        }
        // Terminals: with no token, locality is the only credential, so it is checked before any replay.
        if self.token.is_empty()
            && spec.pattern.starts_with("/api/terminal")
            && let Some(refused) = crate::routes::terminals::refusal(self, &ctx)
        {
            return refused;
        }
        match self.wrapped_inner(spec, ctx).await {
            Ok(response) => response,
            Err(error) => error_response(&error),
        }
    }

    async fn wrapped_inner(self: &Arc<Self>, spec: &RouteSpec, mut ctx: Ctx) -> Result<HttpResponse, CoreError> {
        let method = ctx.method.clone();
        let path = ctx.path.clone();
        let key = match ctx.header("idempotency-key").map(str::to_owned) {
            None => return (spec.handler)(self.clone(), ctx).await,
            Some(key) => {
                idempotency::check_key(&key).map_err(CoreError::Invalid)?;
                key
            }
        };
        if !mutating(&method) || is_recorder_path(&path) || is_wake_path(&path) {
            return (spec.handler)(self.clone(), ctx).await;
        }
        let limit = body_limit(&method, &path);
        let raw = ctx.raw_body(limit, "request body too large").await?.to_vec();
        let if_match = ctx.header("if-match").map(str::to_owned);
        let query = ctx.query.multi_items().to_vec();
        let fingerprint =
            idempotency::fingerprint(&method, &path, &query, if_match.as_deref(), &raw).map_err(CoreError::Invalid)?;
        let lock = self.mutation_locks.lock(&key).await;
        let entry = self
            .runtime
            .store
            .r({
                let key = key.clone();
                move |db| db.mutation(&key)
            })
            .await
            .map_err(CoreError::from)?;
        if let Some(entry) = entry
            && let Some(response) = self.replay(&key, &fingerprint, &entry).await?
        {
            drop(lock);
            return Ok(response);
        }
        let keyed_turn = path.ends_with("/prompt") || path.ends_with("/continue");
        if !keyed_turn {
            let operation = format!("{method} {path}");
            let (store, key2, fp, target) =
                (self.runtime.store.clone(), key.clone(), fingerprint.clone(), path.clone());
            store
                .w(move |db| db.begin_mutation(&key2, &fp, &operation, &target, None).map(|_| ()))
                .await
                .map_err(CoreError::from)?;
        } else {
            ctx.mutation = Some(NewMutation {
                key: key.clone(),
                fingerprint: fingerprint.clone(),
                operation: if path.ends_with("/prompt") { "prompt" } else { "continue" }.into(),
                target: path.clone(),
                state: Some("accepted".into()),
                status: Some(202),
                body: Some(json!({"status": "busy", "idempotency_key": key})),
                turn_id: None,
                resource: None,
                resolved: None,
                expires: None,
            });
        }
        let response = match (spec.handler)(self.clone(), ctx).await {
            Ok(response) => response,
            Err(error) => error_response(&error),
        };
        if !keyed_turn {
            let payload = response_payload(&response);
            let resource: Option<String> = payload.as_ref().and_then(|payload| {
                let map = payload.as_object()?;
                let value = map.get("id").or_else(|| map.get("path"));
                match value? {
                    Value::String(text) => Some(text.clone()),
                    Value::Number(number) => Some(number.to_string()),
                    _ => None,
                }
            });
            let (store, status) = (self.runtime.store.clone(), i64::from(response.status));
            let (key2, payload2, resource2) = (key.clone(), payload.clone(), resource.clone());
            store
                .w(move |db| {
                    db.finish_mutation(&key2, status, payload2.as_ref(), resource2.as_deref(), None).map(|_| ())
                })
                .await
                .map_err(CoreError::from)?;
        }
        drop(lock);
        Ok(response)
    }

    /// The stored acceptance for a key, or None after deleting an expired one; a different payload or a
    /// pending intent is a 409.
    async fn replay(&self, key: &str, fingerprint: &str, entry: &Value) -> Result<Option<HttpResponse>, CoreError> {
        let state = entry.get("state").and_then(Value::as_str).unwrap_or("");
        let expires = entry.get("expires").and_then(Value::as_f64);
        if state == "resolved" && expires.is_some_and(|expires| expires < nx_base::time::now()) {
            let (store, key) = (self.runtime.store.clone(), key.to_owned());
            store.w(move |db| db.delete_mutation(&key)).await.map_err(CoreError::from)?;
            return Ok(None);
        }
        let operation = entry.get("operation").and_then(Value::as_str).unwrap_or("").to_owned();
        let target = entry.get("target").and_then(Value::as_str).unwrap_or("").to_owned();
        if entry.get("fingerprint").and_then(Value::as_str) != Some(fingerprint) {
            let message = format!(
                "idempotency key {} was already used for {operation} {target}; reusing a key for a different request is refused",
                nx_base::compat::py_repr(key)
            );
            let mut payload = Map::new();
            payload.insert("key".into(), json!(key));
            payload.insert("operation".into(), json!(operation));
            payload.insert("target".into(), json!(target));
            return Err(CoreError::Conflict {
                message,
                code: Some("idempotency_key_reused".into()),
                payload: Some(payload),
            });
        }
        if state == "pending" {
            let message = format!(
                "keyed operation {operation} {target} has no recorded outcome; inspect the target before retrying with a new key"
            );
            let mut payload = Map::new();
            payload.insert("key".into(), json!(key));
            payload.insert("operation".into(), json!(operation));
            payload.insert("target".into(), json!(target));
            return Err(CoreError::Conflict {
                message,
                code: Some("mutation_outcome_unknown".into()),
                payload: Some(payload),
            });
        }
        let status = entry.get("status").and_then(Value::as_i64).unwrap_or(200) as u16;
        let headers = vec![
            ("idempotent-replayed", "true".to_owned()),
            ("idempotency-key", key.to_owned()),
            ("cache-control", "no-store".to_owned()),
        ];
        let body = entry.get("body").filter(|body| !body.is_null());
        Ok(Some(match body {
            None => HttpResponse::response(status, Vec::new(), None, headers),
            Some(body) => HttpResponse::json_with(status, body, headers),
        }))
    }

    /// Wait for open event-stream bodies to finish after shutdown was requested.
    pub async fn drain_streams(&self, attempts: usize) {
        for _ in 0..attempts {
            if self.open_streams.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::task::yield_now().await;
        }
    }

    pub fn voice(&self) -> &VoiceManager {
        self.voice.get_or_init(crate::voice::manager)
    }

    /// The Nexus Browser download.
    pub fn installer(&self) -> &Arc<Installer> {
        self.browser_install.get_or_init(|| {
            let home = nx_base::paths::home().unwrap_or_else(|_| nx_base::paths::default_home());
            Arc::new(Installer::new(nx_browser::install::Dirs::new(home)))
        })
    }

    /// `Perf.json` over the last 1000 requests. Loop stalls and turn starts are not measured.
    pub fn perf_report(&self) -> Value {
        let entries = self.timings.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let slow_ms = std::env::var("NEXUS_PERF_SLOW_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(250.0_f64);
        let mut routes: std::collections::BTreeMap<&str, Vec<&Value>> = Default::default();
        for entry in &entries {
            routes.entry(entry["route"].as_str().unwrap_or_default()).or_default().push(entry);
        }
        let mut rows: Vec<(f64, Value)> = routes
            .into_iter()
            .map(|(route, found)| {
                let mut times: Vec<f64> = found.iter().filter_map(|e| e["ms"].as_f64()).collect();
                times.sort_by(f64::total_cmp);
                let total: f64 = times.iter().sum();
                let pct = |q: f64| times.get(((q * times.len() as f64) as usize).min(times.len().saturating_sub(1)));
                let bytes: u64 = found.iter().filter_map(|e| e["bytes"].as_u64()).sum();
                let row = json!({"route": route, "count": found.len(),
                    "errors": found.iter().filter(|e| e["status"].as_u64() >= Some(500)).count(),
                    "mean_ms": round1(total / found.len() as f64), "p50_ms": pct(0.5), "p95_ms": pct(0.95),
                    "max_ms": times.last(), "mean_bytes": bytes / found.len() as u64});
                (total, row)
            })
            .collect();
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        let slow: Vec<&Value> = entries.iter().filter(|e| e["ms"].as_f64() >= Some(slow_ms)).collect();
        let slow = &slow[slow.len().saturating_sub(200)..];
        json!({"since": round3(self.started), "pid": std::process::id(), "slow_ms": slow_ms,
            "turn_start_slow_ms": 500.0, "cpu_percent": 0.0,
            "loop": {"ticks": 0, "max_late_ms": 0.0, "late": {"100ms": 0, "250ms": 0, "1s": 0}, "tasks": null},
            "routes": rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(), "slow": slow, "stalls": [],
            "slow_turn_starts": [], "inflight": []})
    }

    pub fn speech(&self) -> &SpeechService {
        self.speech.get_or_init(crate::voice::speech)
    }

    /// The recorder, built and started on first use (Python does it at startup). Must run in a Tokio runtime.
    pub fn recorder(&self) -> Result<Arc<Recorder>, nx_recorder::RecorderError> {
        let mut slot = self.recorder.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(recorder) = slot.as_ref() {
            return Ok(recorder.clone());
        }
        let bus: Arc<dyn EventSink> = Arc::new(self.runtime.bus.clone());
        let recorder = Recorder::open(self.client_views.clone(), bus, self.voice().clone())?;
        *slot = Some(recorder.clone());
        Ok(recorder)
    }

    /// Stop answering: end open event streams (`Stream.close`), then shut the runtime down.
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        self.owned.close();
        self.owned.wait().await;
        self.drain_streams(1000).await;
        let recorder = self.recorder.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(recorder) = recorder {
            recorder.host.close().await;
        }
        if let Some(voice) = self.voice.get() {
            voice.close().await;
        }
        if let Some(speech) = self.speech.get() {
            speech.stop().await;
            speech.unload();
        }
        self.push.close().await;
        self.pwa.shutdown().await;
        self.providers.close().await;
        self.terminals.shutdown().await;
        self.runtime.shutdown().await;
    }
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

/// `_json_payload(response)`: the decoded response body, or None when it is empty or not JSON.
fn response_payload(response: &HttpResponse) -> Option<Value> {
    let bytes = response.body_bytes()?;
    if bytes.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    nx_base::json::loads(text).ok()
}

/// The quote set `RedirectResponse` keeps literal.
fn redirect_quote(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for byte in url.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b':' | b'/'
                    | b'%'
                    | b'#'
                    | b'?'
                    | b'='
                    | b'@'
                    | b'['
                    | b']'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'_'
                    | b'.'
                    | b'-'
                    | b'~'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

const EXCLUDED_TYPES: &[&str] = &[
    "application/grpc",
    "application/gzip",
    "application/x-gzip",
    "application/zip",
    "font/woff",
    "font/woff2",
    "text/event-stream",
];

fn excluded_content_type(content_type: &str) -> bool {
    let media = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if media.is_empty() {
        return false;
    }
    if media.starts_with("application/grpc+") || EXCLUDED_TYPES.contains(&media.as_str()) {
        return true;
    }
    matches!(media.split('/').next().unwrap_or(""), "audio" | "image" | "video")
}

fn add_vary(headers: &mut Vec<(String, String)>) {
    if let Some(slot) = headers.iter_mut().find(|(k, _)| k == "vary") {
        if !slot.1.to_ascii_lowercase().contains("accept-encoding") {
            slot.1 = format!("{}, Accept-Encoding", slot.1);
        }
    } else {
        headers.push(("vary".into(), "Accept-Encoding".into()));
    }
}

fn gzip_bytes(body: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(1));
    let _ = encoder.write_all(body);
    encoder.finish().unwrap_or_default()
}

fn gzip_stream(stream: crate::http::ByteStream) -> crate::http::ByteStream {
    use std::io::Write;
    struct State {
        inner: Option<crate::http::ByteStream>,
        encoder: Option<flate2::write::GzEncoder<Vec<u8>>>,
    }
    let state = State {
        inner: Some(stream),
        encoder: Some(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(1))),
    };
    let stream = futures::stream::unfold(state, |mut state| async move {
        if let Some(inner) = state.inner.as_mut() {
            match inner.next().await {
                Some(Err(error)) => {
                    state.inner = None;
                    state.encoder = None;
                    return Some((Err(error), state));
                }
                Some(Ok(chunk)) => {
                    let encoder = state.encoder.as_mut()?;
                    let _ = encoder.write_all(&chunk);
                    let _ = encoder.flush();
                    let out = std::mem::take(encoder.get_mut());
                    return Some((Ok(bytes::Bytes::from(out)), state));
                }
                None => {
                    state.inner = None;
                }
            }
        }
        let encoder = state.encoder.take()?;
        let tail = encoder.finish().ok()?;
        if tail.is_empty() { None } else { Some((Ok(bytes::Bytes::from(tail)), state)) }
    });
    Box::pin(stream)
}

/// Starlette's `GZipMiddleware(compresslevel=1)`: `minimum_size=500`, excluded media types passed
/// through, `vary: Accept-Encoding` added for responses that are candidates.
fn gzip_wrap(accepts_gzip: bool, mut response: HttpResponse) -> HttpResponse {
    let content_encoding_set = response.get_header("content-encoding").is_some();
    let partial = response.status == 206;
    let content_type = response.get_header("content-type").unwrap_or("").to_owned();
    if content_encoding_set || partial || excluded_content_type(&content_type) {
        return response;
    }
    match &response.body {
        Body::Bytes(bytes) => {
            if bytes.len() < GZIP_MINIMUM_SIZE {
                return response;
            }
            add_vary(&mut response.headers);
            if accepts_gzip {
                let compressed = gzip_bytes(bytes);
                let len = compressed.len().to_string();
                response.body = Body::Bytes(compressed);
                response.set_header("content-encoding", "gzip");
                response.set_header("content-length", len);
            }
        }
        Body::Stream(_) => {
            add_vary(&mut response.headers);
            if accepts_gzip {
                let body = std::mem::replace(&mut response.body, Body::Bytes(Vec::new()));
                if let Body::Stream(stream) = body {
                    response.body = Body::Stream(gzip_stream(stream));
                }
                response.remove_header("content-length");
                response.set_header("content-encoding", "gzip");
            }
        }
    }
    response
}

/// Publish a durable event (`runtime.bus.publish`).
pub async fn publish(runtime: &Runtime, kind: &str, data: Value) -> Result<Value, CoreError> {
    runtime.bus.publish(kind, data, Publish::default())
}

/// Decode a JSON response body with `nx_base::json::dumps` bytes (already encoded).
pub fn json_bytes(value: &Value) -> Vec<u8> {
    json::dumps(value)
}

/// Encode with `py_dumps` compact Unicode (used where Python's stdlib encoder wrote the bytes).
pub fn py_compact(value: &Value) -> String {
    json::py_dumps(value, &PyOptions::compact().unicode())
}

pub fn path_only_for_test(target: &str) -> &str {
    path_only(target)
}

#[allow(dead_code)]
fn _stream_is_send(_: &dyn Fn() -> Pin<Box<dyn Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send>>) {}
