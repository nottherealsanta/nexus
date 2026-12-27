//! User terminals (`terminal_api.py`) over `nx-workers`: resources, attachments, input and the output
//! stream. `nx-workers` owns the shells, the access guard and the request checks.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nx_types::CoreError;
use nx_workers::access_denial;
use nx_workers::{TerminalError, TerminalService, TerminalStream, resolve_workspace};
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, stream_response};

use super::fs::join;
use super::{project, session};

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

const KEEPALIVE: Duration = Duration::from_secs(15);

/// The terminal service on the Core database. A database it cannot open leaves terminals in memory.
pub fn service(database: &Path) -> Result<TerminalService, TerminalError> {
    let extra_env = Arc::new(|workspace: &str| {
        nx_files::cargo_env::extra_env(Path::new(workspace), || {
            let read = nx_config::ConfigFile::user().and_then(|file| file.read());
            read.is_ok_and(|data| data["values"]["builds"]["shared_cargo"] != Value::Bool(false))
        })
    });
    let opened = rusqlite::Connection::open(database)
        .map_err(TerminalError::from)
        .and_then(|db| TerminalService::new(Some(db), extra_env.clone()));
    opened.or_else(|error| {
        tracing::warn!("terminals are not kept across restarts: {error}");
        TerminalService::new(None, extra_env)
    })
}

fn failed(error: TerminalError) -> CoreError {
    match error {
        TerminalError::Conflict(message) => CoreError::conflict(message),
        TerminalError::NotFound(message) => CoreError::NotFound(message),
        TerminalError::Invalid(message) => CoreError::Invalid(message),
        TerminalError::Io(message) => CoreError::Internal(message),
    }
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

/// The reason this request may not reach a terminal, as a 403. Without a token the guard runs before the
/// idempotency journal (which replays a known mutation before the handler), with one inside the handler.
pub(crate) fn refusal(app: &App, ctx: &Ctx) -> Option<HttpResponse> {
    let headers: Vec<(&str, &str)> = ctx.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
    let peer = ctx.peer.map(|peer| peer.to_string());
    access_denial(&headers, peer.as_deref(), !app.token.is_empty(), &app.url)
        .map(|reason| HttpResponse::error(403, reason))
}

fn answer(status: u16, value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json_with(status, value, vec![("cache-control", "no-store".into())]))
}

async fn body(ctx: &mut Ctx) -> Result<Map<String, Value>, CoreError> {
    let raw = ctx.raw_body(nx_workers::MAX_BODY, "terminal request too large").await?;
    nx_workers::parse_body(raw).map_err(failed)
}

fn text<'a>(data: &'a Map<String, Value>, name: &str, limit: usize) -> Result<&'a str, CoreError> {
    nx_workers::request_text(data, name, limit).map_err(failed)
}

pub fn collection(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = refusal(&app, &ctx) {
            return Ok(refused);
        }
        if ctx.method == "GET" {
            let project_id = ctx.query_param("project_id").to_owned();
            project(&app, &project_id)?;
            let service = app.terminals.clone();
            let rows =
                tokio::task::spawn_blocking(move || service.list(&project_id)).await.map_err(join)?.map_err(failed)?;
            return answer(200, &Value::Array(rows));
        }
        let data = body(&mut ctx).await?;
        let project_id = text(&data, "project_id", 512)?;
        let project = project(&app, project_id)?;
        let session_id = match data.get("session_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => Some(id.as_str()),
            Some(_) => return Err(invalid("invalid session_id")),
        };
        let base = match session_id {
            None => PathBuf::from(&project.path),
            Some(id) => {
                let session = session(&app, id)?;
                if session.project_id != project_id {
                    return Err(invalid("workspace does not match session"));
                }
                PathBuf::from(session.directory)
            }
        };
        let raw = text(&data, "workspace", 512)?.to_owned();
        let for_session = session_id.is_some();
        let workspace = tokio::task::spawn_blocking(move || resolve_workspace(&raw, &base, for_session))
            .await
            .map_err(join)?
            .map_err(failed)?;
        let rows = data.get("rows").cloned().unwrap_or_else(|| 24.into());
        let cols = data.get("cols").cloned().unwrap_or_else(|| 80.into());
        let terminal = app
            .terminals
            .create(project_id, &workspace.to_string_lossy(), text(&data, "client_id", 512)?, session_id, &rows, &cols)
            .map_err(failed)?;
        answer(201, &terminal.metadata())
    })
}

pub fn resource(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = refusal(&app, &ctx) {
            return Ok(refused);
        }
        let id = ctx.param("id").to_owned();
        if ctx.method == "PATCH" {
            let data = body(&mut ctx).await?;
            let Some(name) = data.get("name").filter(|_| data.len() == 1) else {
                return Err(invalid("expected name"));
            };
            return answer(200, &app.terminals.rename(&id, name).map_err(failed)?);
        }
        if ctx.method == "DELETE" {
            return answer(200, &app.terminals.dismiss(&id).await.map_err(failed)?);
        }
        answer(200, &app.terminals.resource(&id).map_err(failed)?)
    })
}

pub fn attach(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = refusal(&app, &ctx) {
            return Ok(refused);
        }
        let terminal = app.terminals.get(ctx.param("id")).map_err(failed)?;
        let data = body(&mut ctx).await?;
        let attachment = terminal.attach(text(&data, "client_id", 512)?).map_err(failed)?;
        answer(200, &json!({"attachment_id": attachment}))
    })
}

pub fn action(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = refusal(&app, &ctx) {
            return Ok(refused);
        }
        let terminal = app.terminals.get(ctx.param("id")).map_err(failed)?;
        let data = body(&mut ctx).await?;
        let attachment = text(&data, "attachment_id", 512)?;
        let result = match ctx.param("action") {
            "control" => {
                terminal.control(attachment, text(&data, "action", 512)?).map_err(failed)?;
                terminal.metadata()
            }
            "detach" => {
                terminal.check_attachment(attachment).map_err(failed)?;
                terminal.detach(attachment);
                json!({"detached": true})
            }
            "input" => {
                let (sequence, bytes) = nx_workers::input_request(&data).map_err(failed)?;
                terminal.input(attachment, sequence, &bytes).map_err(failed)?;
                json!({"input_seq": sequence})
            }
            "resize" => {
                let value = |name: &str| data.get(name).cloned().unwrap_or(Value::Null);
                terminal.resize(attachment, &value("rows"), &value("cols")).map_err(failed)?;
                terminal.metadata()
            }
            "signal" => {
                let name = text(&data, "signal", 512)?;
                terminal.signal(attachment, name).map_err(failed)?;
                json!({"signal": name})
            }
            _ => return Ok(HttpResponse::error(404, "unknown action")),
        };
        answer(200, &result)
    })
}

fn frame(value: &Value) -> String {
    let kind = value["type"].as_str().unwrap_or("");
    format!("id: {}\nevent: {kind}\ndata: {}\n\n", value["seq"], nx_base::json::py_dumps(value, &Default::default()))
}

struct Live {
    app: Arc<App>,
    stream: TerminalStream,
    pending: std::collections::VecDeque<String>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.app.open_streams.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn stream(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if let Some(refused) = refusal(&app, &ctx) {
            return Ok(refused);
        }
        let terminal = app.terminals.get(ctx.param("id")).map_err(failed)?;
        let attachment = ctx.query_param("attachment_id");
        terminal.check_attachment(attachment).map_err(failed)?;
        let after = match ctx.query.get("after") {
            None => None,
            Some(raw) => Some(nx_base::compat::py_strip(raw).parse::<i64>().map_err(|_| {
                invalid(format!("invalid literal for int() with base 10: {}", nx_base::compat::py_repr(raw)))
            })?),
        };
        let stream = terminal.open_stream(attachment, after).map_err(failed)?;
        let mut pending = std::collections::VecDeque::new();
        if let Some(gap) = &stream.gap {
            pending.push_back(format!("event: gap\ndata: {}\n\n", nx_base::json::py_dumps(gap, &Default::default())));
        }
        pending.extend(stream.replay.iter().map(frame));
        app.open_streams.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let live = Live { app, stream, pending };
        let body = futures::stream::unfold(live, |mut live| async move {
            let text = match live.pending.pop_front() {
                Some(text) => text,
                None => {
                    let shutdown = live.app.shutdown.clone();
                    tokio::select! {
                        () = shutdown.cancelled() => return None,
                        next = tokio::time::timeout(KEEPALIVE, live.stream.next()) => match next {
                            Ok(Some(value)) => frame(&value),
                            Ok(None) => return None,
                            Err(_) => ": keepalive\n\n".to_owned(),
                        },
                    }
                }
            };
            Some((Ok(bytes::Bytes::from(text)), live))
        });
        Ok(stream_response(
            200,
            Box::pin(body),
            Some("text/event-stream"),
            vec![("cache-control", "no-store".into()), ("x-accel-buffering", "no".into())],
        ))
    })
}
