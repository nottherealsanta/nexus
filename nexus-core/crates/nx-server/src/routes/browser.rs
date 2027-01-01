//! The browsers' routes and the extension's channel (`server.py` 1430-1786).

use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::response::IntoResponse;
use bytes::Bytes;
use nx_browser::ext::Frame;
use nx_browser::install::{Dirs, InstallError};
use nx_browser::page::PageError;
use nx_browser::tools::BrowserError;
use nx_types::{CoreError, EventSink, Publish, WindowTranscriber};
use nx_voice::audio::{MAX_WAV_BYTES, parse_wav};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use super::config::config_values;
use super::manager::view_text;
use super::session;
use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, percent_decode, stream_response};

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

fn is_local(ctx: &Ctx) -> bool {
    ctx.peer.is_some_and(|peer| crate::local::is_loopback(&peer.to_string())) && !crate::local::proxied(&ctx.headers)
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

/// The statuses the tab routes share; `None` is an error no route names (500).
fn browser_error(error: &BrowserError) -> Option<HttpResponse> {
    let status = match error {
        BrowserError::TabNotFound(_) => 404,
        BrowserError::TabClosed(_) => 410,
        BrowserError::TabHidden(_) => 409,
        BrowserError::NotRunning(_) | BrowserError::TabUnavailable(_) => 503,
        _ => return None,
    };
    Some(HttpResponse::error(status, &error.to_string()))
}

fn answered<T>(result: Result<T, BrowserError>, ok: impl FnOnce(T) -> HttpResponse) -> Result<HttpResponse, CoreError> {
    match result {
        Ok(value) => Ok(ok(value)),
        Err(BrowserError::Invalid(message)) => Err(CoreError::Invalid(message)),
        Err(error) => browser_error(&error).ok_or_else(|| CoreError::Internal(error.to_string())),
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(work).await.map_err(|error| CoreError::Internal(error.to_string()))
}

// -- status and the session's browsers -------------------------------------------------------------

pub fn status(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let always_allow = config_values()?["browser"]["always_allow_user"] == true;
        let dirs = Dirs::new(nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?);
        let profile = dirs.profile_dir().to_string_lossy().into_owned();
        let mut body = blocking(move || {
            let settings = nx_runtime::surfaces::browser_settings();
            let mut body = nx_browser::discovery::requirements(&dirs, &settings, always_allow);
            body["engine"] = nx_browser::launcher::engine_status(&dirs, &settings.engine);
            body
        })
        .await?;
        let browser = app.runtime.browser();
        body["install"] = app.installer().status();
        body["profile"] = profile.into();
        body["window"] = browser.window().into();
        body["extension"] = browser.extension().into();
        body["extension_connected"] = browser.ext.connected().into();
        Ok(HttpResponse::json(200, &body))
    })
}

pub fn session_browser(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let id = session(&app, ctx.param("id"))?.id;
        Ok(HttpResponse::json(200, &app.runtime.browser_state(&id)))
    })
}

pub fn session_revoke(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        app.runtime.revoke_chrome(ctx.param("id"))?;
        Ok(HttpResponse::empty(204))
    })
}

/// `os.path.normpath`: lexical, so a symlink's `..` is not followed.
fn normpath(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) => {}
                _ => out.push(".."),
            },
            part => out.push(part),
        }
    }
    if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
}

/// Python's `^[A-Za-z][A-Za-z0-9+.\-]+:`; one letter and a colon is not a scheme.
fn has_scheme(text: &str) -> bool {
    text.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() >= 2
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
    })
}

fn mentions(node: &Value, src: &str) -> bool {
    match node {
        Value::String(text) => text.contains(src),
        Value::Array(items) => items.iter().any(|item| mentions(item, src)),
        Value::Object(map) => map.values().any(|item| mentions(item, src)),
        _ => false,
    }
}

fn image_type(target: &Path) -> Option<&'static str> {
    let name = target.file_name()?.to_string_lossy().to_lowercase();
    let dot = name.rfind('.').filter(|at| *at > 0)?;
    match &name[dot..] {
        ".png" => Some("image/png"),
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".gif" => Some("image/gif"),
        ".webp" => Some("image/webp"),
        _ => None,
    }
}

/// A local image a session's own messages reference by markdown `src` (outside the root-confined file API).
pub fn session_image(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let session = session(&app, ctx.param("id"))?;
        let src = ctx.query_param("src").to_owned();
        if src.is_empty() {
            return Err(invalid("src is required"));
        }
        let local = match src.get(..7) {
            Some(head) if head.eq_ignore_ascii_case("file://") => &src[7..],
            _ => src.as_str(),
        };
        let text = percent_decode(local, false);
        if has_scheme(&text) {
            return Err(invalid("only local image paths are served"));
        }
        if text.contains('\0') {
            return Err(invalid("invalid src"));
        }
        let base = match &session.directory {
            directory if !directory.is_empty() => directory.clone(),
            _ => super::project(&app, &session.project_id)?.path,
        };
        let target = normpath(&if text.starts_with('~') {
            nx_base::paths::expand_user(&text)
        } else {
            Path::new(&base).join(&text)
        });
        let id = session.id.clone();
        // A client draws a reply while it streams. Read the live parts first: they go once the message is stored.
        let live = app.runtime.live_parts(&id);
        let messages = app.runtime.store.r(move |db| db.messages(&id)).await.map_err(CoreError::from)?;
        let referenced = blocking(move || {
            live.iter().any(|part| mentions(part, &src))
                || messages.iter().any(|stored| mentions(&stored.message.to_json()["parts"], &src))
        })
        .await?;
        if !referenced {
            return Ok(HttpResponse::error(403, "src is not referenced by this session's messages"));
        }
        let Some(media_type) = image_type(&target) else {
            return Ok(HttpResponse::error(415, "only png, jpg, jpeg, gif and webp images are served"));
        };
        // A FIFO must not hang the open.
        let opened = blocking(move || {
            let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(target)?;
            let info = file.metadata()?;
            Ok::<_, std::io::Error>((file, info))
        })
        .await?;
        let (file, info) = opened.map_err(|error| match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTDIR) => CoreError::NotFound("image not found".into()),
            code => invalid(format!("cannot open image: {}", strerror(code.unwrap_or(0)))),
        })?;
        if !info.is_file() {
            return Err(invalid("not a regular file"));
        }
        if info.len() > MAX_IMAGE_BYTES {
            return Ok(HttpResponse::error(413, "image exceeds 64 MiB"));
        }
        let body = futures::stream::unfold(tokio::fs::File::from_std(file), |mut file| async move {
            let mut chunk = vec![0; 65536];
            match file.read(&mut chunk).await {
                Ok(0) => None,
                Ok(read) => {
                    chunk.truncate(read);
                    Some((Ok(Bytes::from(chunk)), file))
                }
                Err(error) => Some((Err(error), file)),
            }
        });
        let headers = vec![
            ("content-length", info.len().to_string()),
            ("x-content-type-options", "nosniff".into()),
            ("cache-control", "private, max-age=60".into()),
            ("content-security-policy", "sandbox".into()),
        ];
        Ok(stream_response(200, Box::pin(body), Some(media_type), headers))
    })
}

fn strerror(code: i32) -> String {
    // SAFETY: strerror returns a valid C string for any code.
    unsafe { std::ffi::CStr::from_ptr(libc::strerror(code)) }.to_string_lossy().into_owned()
}

// -- the Nexus browser -----------------------------------------------------------------------------

pub fn install(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let bus = app.runtime.bus.clone();
        let progress = Arc::new(move |data: Value| {
            if let Err(error) = bus.publish("browser.install", data, Publish::default()) {
                tracing::warn!("publishing browser.install failed: {error}");
            }
        });
        match app.installer().start(Some(progress)) {
            Ok(result) => Ok(HttpResponse::json(202, &result)),
            Err(InstallError::Busy(message)) => Ok(HttpResponse::error(409, &message)),
            Err(error) => Err(CoreError::Internal(error.to_string())),
        }
    })
}

pub fn clear(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        match app.runtime.browser().clear_profile().await {
            Err(BrowserError::Busy(message)) => Ok(HttpResponse::error(409, &message)),
            result => answered(result, |()| HttpResponse::empty(204)),
        }
    })
}

pub fn viewer(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if !is_local(&ctx) {
            return Ok(HttpResponse::error(404, "browser viewer is only available locally"));
        }
        Ok(match app.runtime.browser().viewer() {
            Some(info) => HttpResponse::json(200, &info),
            None => HttpResponse::error(404, "no live browser viewer is available"),
        })
    })
}

/// A local Rune app says it can show browser tabs on its event stream (plan 67 §4.2).
pub fn client(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if !is_local(&ctx) {
            return Ok(HttpResponse::error(404, "browser clients are only available locally"));
        }
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        if !app.client_views.has_stream(stream_id) {
            return Ok(HttpResponse::error(409, "the event stream is not connected"));
        }
        app.runtime.browser().register_viewer_client(stream_id).await;
        Ok(HttpResponse::empty(204))
    })
}

pub fn show(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let tab = match body.get("tab") {
            None | Some(Value::Null) => None,
            Some(Value::String(tab)) => Some(tab.as_str()),
            Some(_) => return Err(invalid("tab must be a CDP target id")),
        };
        answered(app.runtime.browser().show(tab).await, |_| HttpResponse::empty(204))
    })
}

pub fn hide(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { answered(app.runtime.browser().hide().await, |_| HttpResponse::empty(204)) })
}

// -- tabs --------------------------------------------------------------------------------------------

fn web_url(url: &str) -> bool {
    !url.chars().any(char::is_whitespace)
        && crate::local::parse_url(url).is_some_and(|parsed| {
            matches!(parsed.scheme.as_str(), "http" | "https")
                && crate::local::split_authority(&parsed.authority).is_some_and(|(_, host, _, _)| !host.is_empty())
        })
}

pub fn tabs(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let browser = app.runtime.browser();
        if ctx.method != "POST" {
            return Ok(HttpResponse::json(200, &json!({"tabs": browser.tabs().await})));
        }
        let body = ctx.body().await?;
        let sid = view_text(&body, "session_id", true)?.unwrap_or_default();
        let url = view_text(&body, "url", true)?.unwrap_or_default();
        if !web_url(url) {
            return Err(invalid("url must be an HTTP or HTTPS URL"));
        }
        session(&app, sid)?;
        match browser.open_user_tab(sid, url).await {
            Ok(tab) => Ok(HttpResponse::json(200, &json!({"tab_id": tab}))),
            Err(error @ (BrowserError::Unavailable(_) | BrowserError::TabUnavailable(_))) => {
                Ok(HttpResponse::error(503, &format!("the Nexus browser could not open the link: {error}")))
            }
            Err(error) => Err(CoreError::Internal(error.to_string())),
        }
    })
}

pub fn tab(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(
        async move { answered(app.runtime.browser().close_tab(ctx.param("id")).await, |()| HttpResponse::empty(204)) },
    )
}

pub fn tab_front(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move { answered(app.runtime.browser().front(ctx.param("id")).await, |()| HttpResponse::empty(204)) })
}

pub fn tab_screenshot(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        answered(app.runtime.browser().screenshot(ctx.param("id")).await, |(data, kind)| {
            HttpResponse::response(200, data, Some(kind), vec![("cache-control", "no-store".into())])
        })
    })
}

fn refused() -> HttpResponse {
    HttpResponse::error(404, "not found")
}

fn unowned() -> HttpResponse {
    HttpResponse::error(404, "no session owns that tab")
}

/// The user's real input in an owned tab: the agent pauses for it.
pub fn tab_input(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if !is_local(&ctx) {
            return Ok(refused());
        }
        let (browser, target) = (app.runtime.browser(), ctx.param("id"));
        if browser.owner_of_target(target).is_none() {
            return Ok(unowned());
        }
        browser.note_input(target);
        Ok(HttpResponse::json(200, &json!({"target": target, "input": browser.last_input_wall(target)})))
    })
}

pub fn tab_comment(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if !is_local(&ctx) {
            return Ok(refused());
        }
        let pins = ctx.body().await?.remove("pins").unwrap_or(Value::Null);
        let body = match app.runtime.browser().comment_body(ctx.param("id"), pins).await {
            Ok(body) => body,
            Err(error) => return answered(Err(error), |()| refused()),
        };
        Ok(HttpResponse::json(202, &app.runtime.browser_comment(&body)?))
    })
}

pub fn tab_inspect(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if !is_local(&ctx) {
            return Ok(refused());
        }
        let (browser, target) = (app.runtime.browser(), ctx.param("id"));
        if browser.owner_of_target(target).is_none() {
            return Ok(unowned());
        }
        browser.inspect_target(target).await;
        Ok(HttpResponse::empty(204))
    })
}

fn coordinate(body: &Map<String, Value>, key: &str, positive: bool) -> Result<f64, CoreError> {
    body.get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && value.abs() <= 1e6 && !(positive && *value <= 0.0))
        .ok_or_else(|| {
            let article = if positive { "a positive" } else { "a" };
            invalid(format!("{key} must be {article} number of viewport CSS pixels"))
        })
}

async fn hit_test(app: &App, ctx: &Ctx, command: Value) -> Result<HttpResponse, CoreError> {
    if !is_local(ctx) {
        return Ok(refused());
    }
    match app.runtime.browser().hit_test(ctx.param("id"), &command).await {
        Ok(Ok(found)) => Ok(HttpResponse::json(200, &found)),
        Ok(Err(PageError::Cdp(error))) => {
            Ok(HttpResponse::error(503, &format!("the page did not answer the hit test: {error}")))
        }
        Ok(Err(PageError::Value(message) | PageError::Type(message))) => Err(CoreError::Invalid(message)),
        Err(error) => answered(Err(error), |()| refused()),
    }
}

pub fn tab_hit_point(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let (x, y) = (coordinate(&body, "x", false)?, coordinate(&body, "y", false)?);
        hit_test(&app, &ctx, json!({"action": "point", "x": x, "y": y})).await
    })
}

pub fn tab_hit_rect(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let (x, y) = (coordinate(&body, "x", false)?, coordinate(&body, "y", false)?);
        let (w, h) = (coordinate(&body, "w", true)?, coordinate(&body, "h", true)?);
        hit_test(&app, &ctx, json!({"action": "rect", "x": x, "y": y, "w": w, "h": h})).await
    })
}

pub fn tab_selection(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let given = |key: &str| body.get(key).filter(|value| !value.is_null());
        let mut command = json!({"action": "selection"});
        if given("start").is_some() || given("end").is_some() {
            let points = (given("start").and_then(Value::as_object), given("end").and_then(Value::as_object));
            let (Some(start), Some(end)) = points else {
                return Err(invalid("start and end must both be {x, y} points"));
            };
            for (name, point) in [("start", start), ("end", end)] {
                command[name] = json!({"x": coordinate(point, "x", false)?, "y": coordinate(point, "y", false)?});
            }
        }
        hit_test(&app, &ctx, command).await
    })
}

pub fn tab_animations(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let action = body.get("action").map_or(Some("state"), Value::as_str);
        let Some(action @ ("pause" | "resume" | "state")) = action else {
            return Err(invalid("action must be pause, resume or state"));
        };
        hit_test(&app, &ctx, json!({"action": "animations", "animations": action})).await
    })
}

// -- the extension -----------------------------------------------------------------------------------
// These take the per-launch extension token and nothing else: not the main token, and only from loopback. They are
// not wrapped, since the wrapper's check is the main token's.

fn ext_refusal(app: &App, ctx: &Ctx) -> Option<HttpResponse> {
    if !nx_browser::ext::is_loopback(ctx.peer.map(|peer| peer.to_string()).as_deref()) {
        return Some(HttpResponse::error(403, "the extension channel is loopback only"));
    }
    let given = ctx.header("authorization").unwrap_or("");
    let given = given.strip_prefix("Bearer ").unwrap_or(given);
    (!app.runtime.browser().ext.authorized(Some(given)))
        .then(|| HttpResponse::error(401, "missing or wrong extension token"))
}

pub fn ext_state(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = ext_refusal(&app, &ctx) {
            return Ok(refused);
        }
        Ok(HttpResponse::json(200, &app.runtime.browser().ext.snapshot()))
    })
}

pub fn ext_comment(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = ext_refusal(&app, &ctx) {
            return Ok(refused);
        }
        let body = Value::Object(ctx.body().await?);
        Ok(HttpResponse::json(202, &app.runtime.browser_comment(&body)?))
    })
}

/// No internal errors or audio in the extension's answer.
pub fn ext_transcribe(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = ext_refusal(&app, &ctx) {
            return Ok(refused);
        }
        const TOO_LONG: &str = "audio exceeds the 60 minute limit";
        let Ok(raw) = ctx.raw_body(MAX_WAV_BYTES, TOO_LONG).await.map(<[u8]>::to_vec) else {
            return Ok(HttpResponse::error(400, TOO_LONG));
        };
        let partial = match ctx.query.get("partial") {
            None | Some("0") => false,
            Some("1") => true,
            Some(_) => return Ok(HttpResponse::error(400, "partial must be 0 or 1")),
        };
        if let Err(error) = parse_wav(&raw, 3600.0) {
            return Ok(HttpResponse::error(400, &error.to_string()));
        }
        let failed = || HttpResponse::json(500, &json!({"code": "failed"}));
        let no_model = || {
            let message = "Voice needs the speech model: Settings > Voice";
            HttpResponse::json(503, &json!({"code": "no_model", "error": message}))
        };
        let mut ready = app.voice().readiness().await;
        if ready.as_deref() == Some("voice_dependency_missing") {
            match blocking(|| nx_voice::store::ModelStore::new(None).verified_paths(None)).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) if error.code == "not_cached" => ready = Some("voice_model_not_cached".into()),
                Ok(Err(_)) | Err(_) => return Ok(failed()),
            }
        }
        match ready.as_deref() {
            None => {}
            Some("voice_model_not_cached") => return Ok(no_model()),
            Some(_) => return Ok(failed()),
        }
        Ok(match app.voice().transcribe(raw, partial).await {
            Ok(result) => HttpResponse::json(200, &json!({"text": result.text})),
            Err(error) => match error.code.as_str() {
                "voice_busy" => HttpResponse::json(409, &json!({"code": "busy"})),
                "voice_model_not_cached" => no_model(),
                _ => failed(),
            },
        })
    })
}

/// `WS /api/browser/ext/connect`; anything but an upgrade is Starlette's 404.
pub async fn ext_connect(State(app): State<Arc<App>>, request: axum::extract::Request) -> axum::response::Response {
    let (mut parts, _) = request.into_parts();
    let host = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|ConnectInfo(address)| address.ip().to_string());
    match WebSocketUpgrade::from_request_parts(&mut parts, &app).await {
        // uvicorn answers a close before the upgrade with 403.
        Ok(_) if !nx_browser::ext::is_loopback(host.as_deref()) => HttpResponse::empty(403).into_axum(),
        Ok(upgrade) => upgrade.on_upgrade(move |socket| ext_connection(app, socket, host)).into_response(),
        Err(_) => HttpResponse::plain(404, "Not Found").into_axum(),
    }
}

async fn ext_connection(app: Arc<App>, mut socket: WebSocket, host: Option<String>) {
    let hub = app.runtime.browser().ext.clone();
    let (to_hub, incoming) = mpsc::channel::<String>(64);
    let (outgoing, mut from_hub) = mpsc::unbounded_channel::<Frame>();
    // `serve` ends when the peer leaves (`to_hub` is dropped); its last frames are still sent below.
    let mut serve = tokio::spawn(async move { hub.serve(host.as_deref(), incoming, outgoing).await });
    loop {
        tokio::select! {
            frame = from_hub.recv() => match frame {
                Some(Frame::Accept) => {}
                Some(Frame::Text(text)) => {
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Some(Frame::Close(code)) => {
                    let frame = CloseFrame { code, reason: Utf8Bytes::default() };
                    let _ = socket.send(Message::Close(Some(frame))).await;
                    break;
                }
                None => break,
            },
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    if to_hub.send(text.to_string()).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                // The channel is text only.
                _ => break,
            },
            () = app.shutdown.cancelled() => break,
        }
    }
    drop(to_hub);
    if tokio::time::timeout(std::time::Duration::from_secs(1), &mut serve).await.is_err() {
        serve.abort();
    }
}
