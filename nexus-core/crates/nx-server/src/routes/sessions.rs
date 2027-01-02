//! Sessions, their turns, inputs, approvals, questions, messages and snapshots (`server.py`).

use std::collections::HashSet;
use std::sync::Arc;

use nx_runtime::prompt::Prompt;
use nx_types::{CoreError, EventSink, Publish, ReplyOptions};
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, py_int, stream_response};

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn ok(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json(200, value))
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

fn py_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Bool(false)) => "False".into(),
        Some(other) => other.to_string(),
    }
}

/// `int(text)` with Python's error text.
pub(super) fn int_text(text: &str) -> Result<i64, CoreError> {
    py_int(&Value::String(text.to_owned()))
        .ok_or_else(|| invalid(format!("invalid literal for int() with base 10: {}", nx_base::compat::py_repr(text))))
}

fn archive_filter(ctx: &Ctx) -> Result<&str, CoreError> {
    let mode = ctx.query.get("archived").filter(|value| !value.is_empty()).unwrap_or("exclude");
    if matches!(mode, "exclude" | "only" | "include") {
        Ok(mode)
    } else {
        Err(invalid("archived must be 'exclude', 'only' or 'include'"))
    }
}

fn body_string(body: &Map<String, Value>, key: &str) -> Result<Option<String>, CoreError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(format!("{key} must be a string"))),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn publish(app: &App, kind: &str, data: Value, session_id: &str) -> Result<(), CoreError> {
    app.runtime.bus.publish(kind, data, Publish::session(session_id))?;
    Ok(())
}

// -- projects ----------------------------------------------------------------------------------

pub fn projects(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "POST" {
            let body = ctx.body().await?;
            let path = body_string(&body, "path")?.ok_or_else(|| invalid("'path'"))?;
            let name = body_string(&body, "name")?;
            let found = app.runtime.open_project(&path, name.as_deref(), true)?;
            return ok(&super::projects::project_json(&found));
        }
        let projects = app.runtime.store.r(|db| db.projects(false)).await.map_err(CoreError::from)?;
        ok(&Value::Array(projects.iter().map(super::projects::project_json).collect()))
    })
}

// -- sessions ----------------------------------------------------------------------------------

pub fn sessions(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "POST" {
            let body = ctx.body().await?;
            let parent = match body.get("parent") {
                Some(Value::String(id)) if !id.is_empty() => Some(app.runtime.session(id)?),
                Some(Value::String(_)) | None | Some(Value::Null) => None,
                Some(_) => return Err(invalid("parent must be a session id")),
            };
            let target = if let Some(parent) = &parent {
                app.runtime.project(&parent.project_id)?
            } else if let Some(Value::String(id)) = body.get("project").filter(|v| truthy(Some(v))) {
                app.runtime.project(id)?
            } else {
                let directory = body_string(&body, "directory")?.ok_or_else(|| invalid("'directory'"))?;
                app.runtime.open_project(&directory, None, false)?
            };
            let worktree = match body.get("worktree") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(value)) => *value,
                Some(_) => return Err(invalid("worktree must be true or false")),
            };
            let disabled_tools = match body.get("disabled_tools") {
                None | Some(Value::Null) => None,
                Some(Value::Array(items)) => Some(
                    items
                        .iter()
                        .map(|item| {
                            item.as_str()
                                .map(str::to_owned)
                                .ok_or_else(|| invalid("disabled_tools must be a list of names"))
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                Some(_) => return Err(invalid("disabled_tools must be a list of names")),
            };
            let fields = nx_types::NewSession {
                title: body_string(&body, "title")?,
                model: body_string(&body, "model")?,
                permission: body_string(&body, "permission")?,
                effort: body_string(&body, "effort")?,
                agent: body_string(&body, "agent")?,
                parent: parent.clone(),
                parent_call_id: None,
                launched_by: None,
                disabled_tools,
                directory: None,
                continued_from: None,
                worktree,
            };
            let created = app.runtime.create_session_ready(&target, fields, None, false).await?;
            if parent.is_none() {
                if truthy(body.get("agent")) {
                    app.runtime.remember_agent(&created.agent)?;
                }
                if truthy(body.get("model"))
                    && let Some(model) = body.get("model").and_then(Value::as_str)
                {
                    app.runtime.remember_model(&created.agent, model)?;
                }
                if let Some(Value::String(effort)) = body.get("effort") {
                    let model = app.runtime.session_json(&created)?["model"].as_str().unwrap_or_default().to_owned();
                    app.runtime.remember_effort(&created.agent, effort, Some(&model))?;
                }
            }
            return ok(&app.runtime.session_json(&created)?);
        }
        let archived = archive_filter(&ctx)?;
        if let Some(parent_id) = ctx.query.get("parent").filter(|value| !value.is_empty()) {
            app.runtime.session(parent_id)?;
            let parent_id = parent_id.to_owned();
            let archived = archived.to_owned();
            let children =
                app.runtime.store.r(move |db| db.children(&parent_id, &archived)).await.map_err(CoreError::from)?;
            let body = app.runtime.sessions_json_body(&children)?;
            return Ok(HttpResponse::response(200, body, Some("application/json"), Vec::new()));
        }
        let project_id = ctx.query.get("project").unwrap_or("").to_owned();
        let kind = ctx.query.get("kind").unwrap_or("user");
        if !matches!(kind, "user" | "manager" | "chat") {
            return Err(invalid("kind must be 'user', 'manager' or 'chat'"));
        }
        let directory = ctx.query.get("directory").unwrap_or("");
        if matches!(kind, "manager" | "chat") && (!project_id.is_empty() || !directory.is_empty()) {
            return Err(invalid("this session kind does not belong to a project"));
        }
        let project_id = if !directory.is_empty() {
            Some(app.runtime.open_project(directory, None, false)?.id)
        } else if project_id.is_empty() {
            None
        } else {
            Some(project_id)
        };
        let archived = archived.to_owned();
        let kind = kind.to_owned();
        let listed = app
            .runtime
            .store
            .r(move |db| db.sessions(project_id.as_deref(), &archived, Some(&kind)))
            .await
            .map_err(CoreError::from)?;
        let body = app.runtime.sessions_json_body(&listed)?;
        Ok(HttpResponse::response(200, body, Some("application/json"), Vec::new()))
    })
}

pub fn session(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        if ctx.method == "PATCH" {
            let body = ctx.body().await?;
            let expected = crate::idempotency::expected_revision(ctx.header("if-match"), body.get("expected_revision"))
                .map_err(CoreError::Invalid)?;
            let mut fields = nx_store::SessionUpdate {
                agent: body_string(&body, "agent")?,
                title: body_string(&body, "title")?,
                model: body_string(&body, "model")?,
                permission: body_string(&body, "permission")?,
                effort: body_string(&body, "effort")?,
                expected_revision: expected,
                ..Default::default()
            };
            match body.get("disabled_tools") {
                None | Some(Value::Null) => {}
                Some(Value::Array(items)) => {
                    fields.disabled_tools = Some(
                        items
                            .iter()
                            .map(|item| {
                                item.as_str()
                                    .map(str::to_owned)
                                    .ok_or_else(|| invalid("disabled_tools must be a list of names"))
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    );
                }
                Some(_) => return Err(invalid("disabled_tools must be a list of names")),
            }
            if truthy(body.get("model"))
                && !body.contains_key("effort")
                && app.runtime.session(&sid)?.parent_id.is_none()
                && let Some(Value::String(model)) = body.get("model")
            {
                let remembered = app.runtime.model_effort(model)?.filter(|effort| !effort.is_empty());
                if remembered.is_some() {
                    fields.effort = remembered;
                }
            }
            let updated = app.runtime.update_session(&sid, fields)?;
            if updated.parent_id.is_none() {
                if truthy(body.get("agent")) {
                    app.runtime.remember_agent(&updated.agent)?;
                }
                if truthy(body.get("model"))
                    && let Some(model) = body.get("model").and_then(Value::as_str)
                {
                    app.runtime.remember_model(&updated.agent, model)?;
                }
                if let Some(Value::String(effort)) = body.get("effort") {
                    let model = app.runtime.session_json(&updated)?["model"].as_str().unwrap_or_default().to_owned();
                    app.runtime.remember_effort(&updated.agent, effort, Some(&model))?;
                }
            }
            return ok(&app.runtime.session_json(&updated)?);
        }
        if ctx.method == "DELETE" {
            let body = ctx.body().await?;
            let drop_inputs = body.get("drop_inputs") == Some(&Value::Bool(true));
            app.runtime.delete_session(&sid, drop_inputs).await?;
            return Ok(HttpResponse::empty(204));
        }
        let found = app.runtime.session(&sid)?;
        ok(&app.runtime.session_json(&found)?)
    })
}

pub fn open_session(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let raw = ctx.query.get("limit").filter(|value| !value.is_empty());
        let limit = match raw {
            None => 200,
            Some(text) => int_text(text).map_err(|_| invalid("limit must be an integer"))?,
        };
        let limit = limit.clamp(1, 500) as usize;
        let bundle = app.runtime.open_session(ctx.param("id"), limit).await?;
        Ok(HttpResponse::json_with(200, &bundle, vec![("cache-control", "no-store".to_owned())]))
    })
}

pub fn stored_events(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let limit = (match ctx.query.get("limit").filter(|value| !value.is_empty()) {
            None => 1000,
            Some(text) => int_text(text)?,
        })
        .clamp(0, 5000) as usize;
        let after = match ctx.query.get("after").filter(|value| !value.is_empty()) {
            None => 0,
            Some(text) => int_text(text)?,
        };
        let types: Vec<String> =
            ctx.query_param("type").split(',').filter(|kind| !kind.is_empty()).map(str::to_owned).collect();
        let store = app.runtime.store.clone();
        let key = sid.clone();
        let data = store
            .r(move |db| {
                if db.session(&key)?.is_none() {
                    return Ok(None);
                }
                let borrowed: Vec<&str> = types.iter().map(String::as_str).collect();
                let rows = db.events(&key, after, limit, Some(borrowed.as_slice()).filter(|t| !t.is_empty()))?;
                let more = rows.len() == limit;
                let floor = db.log_floor()?;
                let compaction = db.compaction(&key)?.map_or(Value::Null, Value::Object);
                let mut data = Map::new();
                data.insert("events".into(), Value::Array(rows));
                data.insert("counts".into(), Value::Object(db.event_counts(&key)?));
                data.insert("more".into(), more.into());
                data.insert("floor".into(), floor.into());
                data.insert("head".into(), db.log_head()?.into());
                data.insert("generation".into(), db.log_generation().to_owned().into());
                data.insert("history_truncated".into(), (floor > 0).into());
                data.insert("compaction".into(), compaction);
                Ok(Some(Value::Object(data)))
            })
            .await
            .map_err(CoreError::from)?;
        let Some(data) = data else {
            return Err(CoreError::NotFound(format!("no session {sid}")));
        };
        ok(&data)
    })
}

pub fn search(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let limit = match ctx.query.get("limit") {
            None => 30,
            Some(text) => int_text(text).map_err(|_| invalid("limit must be an integer"))?,
        }
        .clamp(1, 100) as usize;
        let project_id = ctx.query.get("project").filter(|value| !value.is_empty()).map(str::to_owned);
        if let Some(project_id) = &project_id {
            app.runtime.project(project_id)?;
        }
        let archived = archive_filter(&ctx)?.to_owned();
        let q = ctx.query_param("q").to_owned();
        let query = q.clone();
        let project = project_id.clone();
        let hits = app
            .runtime
            .store
            .w(move |db| db.search(&query, project.as_deref(), &archived, limit, "user"))
            .await
            .map_err(CoreError::from)?;
        let mut out = Vec::new();
        for hit in hits {
            let Some(session_id) = hit.get("session_id").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            let session = app.runtime.store.r(move |db| db.session(&session_id)).await.map_err(CoreError::from)?;
            if let Some(session) = session {
                let mut hit = hit;
                hit.insert("session".into(), app.runtime.session_json(&session)?);
                out.push(Value::Object(hit));
            }
        }
        ok(&json!({"query": q, "hits": out}))
    })
}

pub fn checks(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move { ok(&app.runtime.checks().latest(ctx.param("id")).await?) })
}

pub fn session_usage(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let key = sid.clone();
        let data = app
            .runtime
            .store
            .r(move |db| {
                if db.session(&key)?.is_none() {
                    return Ok(None);
                }
                Ok(Some(db.session_usage(&key)?))
            })
            .await
            .map_err(CoreError::from)?;
        let Some(data) = data else {
            return Err(CoreError::NotFound(format!("no session {sid}")));
        };
        ok(&data)
    })
}

pub fn turns(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let after = ctx.query.get("after").filter(|value| !value.is_empty()).map(str::to_owned);
        let before = ctx.query.get("before").filter(|value| !value.is_empty()).map(str::to_owned);
        let raw = match ctx.query.get("limit").filter(|value| !value.is_empty()) {
            None => nx_store::TURN_PAGE as i64,
            Some(text) => int_text(text)?,
        };
        let limit = raw.min(nx_store::TURN_PAGE_MAX as i64);
        if !(1..=nx_store::TURN_PAGE_MAX as i64).contains(&limit) {
            return Err(invalid(format!("limit must be 1..{}", nx_store::TURN_PAGE_MAX)));
        }
        app.runtime.session(&sid)?;
        let page = app.runtime.turn_summaries(&sid, after.as_deref(), before.as_deref(), limit as usize).await?;
        ok(&page)
    })
}

pub fn archive_session(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let drop_inputs = body.get("drop_inputs") == Some(&Value::Bool(true));
        let archived = app.runtime.archive_session(&sid, true, drop_inputs)?;
        ok(&app.runtime.session_json(&archived)?)
    })
}

pub fn unarchive_session(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let archived = app.runtime.archive_session(&sid, false, false)?;
        ok(&app.runtime.session_json(&archived)?)
    })
}

pub fn export_session(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.session(&sid)?;
        let format = ctx.query.get("format");
        let scope_arg = ctx.query.get("scope");
        let (format, scope) = nx_store::export::check_options(format, scope_arg).map_err(CoreError::from)?;
        let all = app.runtime.store.r(|db| db.sessions(None, "include", None)).await.map_err(CoreError::from)?;
        let running: HashSet<String> =
            all.iter().filter(|session| app.runtime.has_turn(&session.id)).map(|session| session.id.clone()).collect();
        let view =
            nx_store::export::ExportView::open(app.runtime.store.path(), &sid, scope, &running).map_err(|error| {
                match error {
                    nx_store::Error::Key(message) => CoreError::NotFound(message),
                    other => CoreError::from(other),
                }
            })?;
        let filename = nx_store::export::filename(&sid, scope, format, view.boundary.generated);
        let boundary = format!("event:{};seq:{}", view.boundary.event_id, view.boundary.seq);
        let generation = view.boundary.generation.clone();
        let floor = view.boundary.floor.to_string();
        let (sender, receiver) = tokio::sync::mpsc::channel::<String>(8);
        tokio::task::spawn_blocking(move || {
            let mut view = view;
            let mut sink = |chunk: &str| {
                sender
                    .blocking_send(chunk.to_owned())
                    .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the export client left"))
            };
            if let Err(error) = view.stream(format, &mut sink) {
                tracing::warn!("export of {sid} failed: {error}");
            }
        });
        let body: crate::http::ByteStream = Box::pin(futures::stream::unfold(receiver, |mut rx| async move {
            rx.recv().await.map(|chunk| (Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from(chunk)), rx))
        }));
        let headers = vec![
            ("content-disposition", format!("attachment; filename=\"{filename}\"")),
            ("cache-control", "no-store".to_owned()),
            ("x-nexus-export-format-version", nx_store::export::FORMAT_VERSION.to_string()),
            ("x-nexus-export-boundary", boundary),
            ("x-nexus-log-generation", generation),
            ("x-nexus-log-floor", floor),
        ];
        Ok(stream_response(200, body, Some(nx_store::export::media_type(format)), headers))
    })
}

pub fn messages(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        if ctx.query.has("limit") || ctx.query.has("before") {
            let number = |text: &str| int_text(text).map_err(|_| invalid("limit and before must be integers"));
            let limit = match ctx.query.get("limit").filter(|value| !value.is_empty()) {
                None => 100,
                Some(text) => number(text)?,
            };
            let limit = limit.clamp(1, 500) as usize;
            let before = match ctx.query.get("before").filter(|value| !value.is_empty()) {
                None => None,
                Some(text) => Some(number(text)?),
            };
            if matches!(ctx.query.get("turns"), Some("1" | "true")) {
                let before = before.ok_or_else(|| invalid("turns needs before"))?;
                let bundle = app.runtime.older_history(&sid, before, limit).await?;
                return Ok(HttpResponse::json(200, &bundle));
            }
            app.runtime.session(&sid)?;
            let page = app
                .runtime
                .store
                .r({
                    let sid = sid.clone();
                    move |db| db.messages_page(&sid, before, limit)
                })
                .await
                .map_err(CoreError::from)?;
            return ok(&page);
        }
        app.runtime.session(&sid)?;
        let body = app.runtime.store.r(move |db| db.messages_json_body(&sid)).await.map_err(CoreError::from)?;
        Ok(HttpResponse::response(200, body, Some("application/json"), Vec::new()))
    })
}

pub fn snapshot(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.query.get("session").filter(|value| !value.is_empty()).map(str::to_owned);
        let raw = ctx.query.get("message_limit").filter(|value| !value.is_empty());
        let limit = match raw {
            None => 200,
            Some(text) => int_text(text)?,
        };
        let limit = limit.clamp(1, 1000) as usize;
        if let Some(sid) = &sid {
            app.runtime.session(sid)?;
        }
        let state = {
            let sid = sid.clone();
            app.runtime.store.r(move |db| db.state_snapshot(sid.as_deref(), limit)).await.map_err(CoreError::from)?
        };
        let running = app.runtime.store.r(|db| db.running_turns()).await.map_err(CoreError::from)?;
        let running_ids: HashSet<String> = running
            .iter()
            .filter_map(|turn| turn["session_id"].as_str())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        let held = app.runtime.store.r(|db| db.held_sessions()).await.map_err(CoreError::from)?;
        let inputs = app.runtime.inputs.list(None, None).map_err(CoreError::from)?;
        let approvals: Vec<Value> = app.runtime.all_approvals().into_iter().map(|approval| approval.request).collect();
        let questions = app.runtime.pending_questions(None);
        let mut data = match state {
            Value::Object(map) => map,
            other => return Ok(HttpResponse::json(200, &other)),
        };
        let mut busy: HashSet<String> = running_ids.clone();
        if let Some(sessions) = data.get_mut("sessions").and_then(Value::as_array_mut) {
            for session in sessions {
                let Some(map) = session.as_object_mut() else { continue };
                let id = map.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                let parent = map.get("parent_id").and_then(Value::as_str).map(str::to_owned);
                if running_ids.contains(&id)
                    && let Some(parent) = parent.filter(|parent| !parent.is_empty())
                {
                    busy.insert(parent);
                }
                map.insert("status".into(), if busy.contains(&id) { "busy" } else { "idle" }.into());
            }
        }
        if let Some(sessions) = data.get_mut("sessions").and_then(Value::as_array_mut) {
            let services = crate::services::of(&app.runtime);
            for session in sessions {
                if let Some(map) = session.as_object_mut() {
                    let id = map.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                    let attention = services.as_ref().and_then(|server| server.attention.peek(&id));
                    map.insert("attention".into(), attention.unwrap_or(Value::Null));
                }
            }
        }
        data.insert("running".into(), Value::Array(running));
        data.insert("held_sessions".into(), Value::Array(held.into_iter().map(Value::from).collect()));
        data.insert("inputs".into(), Value::Array(inputs));
        data.insert("approvals".into(), Value::Array(approvals));
        data.insert("questions".into(), Value::Array(questions));
        let generation =
            data.get("watermark").and_then(|watermark| watermark["generation"].as_str()).unwrap_or_default().to_owned();
        let body = Value::Object(data);
        Ok(HttpResponse::json_with(
            200,
            &body,
            vec![("x-nexus-log-generation", generation), ("cache-control", "no-store".to_owned())],
        ))
    })
}

pub fn prompt(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let sid = ctx.param("id").to_owned();
        let mutation = ctx.mutation.take();
        let key = mutation.as_ref().map(|mutation| mutation.key.clone());
        let found = app.runtime.session(&sid)?;
        if found.kind == "chat" {
            return Err(CoreError::Conflict {
                message: "WhatsApp chat sessions can only be prompted by the channel bridge".into(),
                code: Some("chat_read_only".into()),
                payload: None,
            });
        }
        if found.kind == "manager" {
            let wrong_mode = match body.get("mode") {
                None => false,
                Some(Value::String(mode)) => mode != "send",
                Some(_) => true,
            };
            if truthy(body.get("pastes")) || wrong_mode {
                return Err(invalid("Manager session prompts accept text and images in send mode only"));
            }
            let registry = crate::manager::registry(&app.runtime)?;
            let service = registry.service_for_session(&found).map_err(|reason| CoreError::Conflict {
                message: reason,
                code: Some("agent_unavailable".into()),
                payload: None,
            })?;
            let mut result = service
                .typed_session(
                    &sid,
                    body.get("text").unwrap_or(&Value::Null),
                    body.get("images").unwrap_or(&Value::Null),
                )
                .await
                .map_err(super::manager::say_error)?;
            if let Some(key) = mutation.as_ref().map(|mutation| mutation.key.clone()) {
                result["idempotency_key"] = key.into();
            }
            return Ok(HttpResponse::json(202, &result));
        }
        let text = match body.get("text") {
            None => String::new(),
            Some(value) => py_text(Some(value)),
        };
        let images = body.get("images").cloned().unwrap_or(Value::Null);
        let pastes = body.get("pastes").cloned().unwrap_or(Value::Null);
        let mut result = if body.get("mode") == Some(&Value::String("interrupt".into())) {
            app.runtime
                .interrupt_prompt(
                    &sid,
                    Prompt { text, images, pastes, mutation, typed: true, ..Default::default() },
                    false,
                )
                .await?
        } else {
            let mode = match body.get("mode") {
                None => Some("send".to_owned()),
                Some(Value::String(mode)) => Some(mode.clone()),
                Some(_) => Some(String::new()),
            };
            app.runtime
                .prompt(&sid, Prompt { text, images, pastes, mutation, mode, typed: true, ..Default::default() })?
        };
        if let Some(key) = key {
            result["idempotency_key"] = key.into();
        }
        Ok(HttpResponse::json(202, &result))
    })
}

pub fn continue_session(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let mutation = ctx.mutation.take();
        let key = mutation.as_ref().map(|mutation| mutation.key.clone());
        let mut result = app.runtime.continue_session(&sid, mutation)?;
        if let Some(key) = key {
            result["idempotency_key"] = key.into();
        }
        Ok(HttpResponse::json(202, &result))
    })
}

// -- pending inputs ----------------------------------------------------------------------------

pub fn session_inputs(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.session(&sid)?;
        let inputs = app.runtime.inputs.list(Some(&sid), None).map_err(CoreError::from)?;
        let held = app.runtime.inputs.held(&sid).map_err(CoreError::from)?;
        ok(&json!({"inputs": inputs, "held": held}))
    })
}

pub fn session_input(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (sid, iid) = (ctx.param("id").to_owned(), ctx.param("iid").to_owned());
        app.runtime.session(&sid)?;
        if ctx.method == "DELETE" {
            let held = app.runtime.inputs.held(&sid).map_err(CoreError::from)?;
            let item = app.runtime.inputs.remove(&sid, &iid).map_err(CoreError::from)?;
            publish(&app, "input.removed", item.clone(), &sid)?;
            if held && !app.runtime.inputs.held(&sid).map_err(CoreError::from)? {
                publish(&app, "input.held", json!({"session_id": sid, "held": false}), &sid)?;
            }
            return ok(&item);
        }
        let body = ctx.body().await?;
        let item = app.runtime.inputs.get(&sid, &iid).map_err(CoreError::from)?;
        let mut parts: Option<Value> = None;
        if let Some(value) = body.get("text") {
            let Value::String(text) = value else {
                return Err(invalid("text must be a string"));
            };
            let existing = item["parts"].as_array().cloned().unwrap_or_default();
            let mut kept: Vec<Value> = existing
                .into_iter()
                .filter(|part| {
                    if part.get("type").and_then(Value::as_str) != Some("text") {
                        return true;
                    }
                    if truthy(part.get("collapsed")) {
                        return true;
                    }
                    part.get("text").and_then(Value::as_str).is_some_and(|text| text.starts_with("[Image "))
                })
                .collect();
            if !text.is_empty() {
                let mut part = Map::new();
                part.insert("type".into(), "text".into());
                part.insert("text".into(), text.clone().into());
                kept.insert(0, Value::Object(part));
            }
            if kept.is_empty() {
                return Err(invalid("input cannot be empty"));
            }
            parts = Some(Value::Array(kept));
        }
        if body.get("mode") == Some(&Value::String("interrupt".into())) {
            let result = app.runtime.interrupt_input(&sid, &iid, parts).await?;
            return ok(&result);
        }
        let mode = match body.get("mode") {
            None | Some(Value::Null) => None,
            Some(Value::String(mode)) => Some(mode.clone()),
            Some(_) => None,
        };
        let updated =
            app.runtime.inputs.update(&sid, &iid, mode.as_deref(), parts.as_ref()).map_err(CoreError::from)?;
        publish(&app, "input.updated", updated.clone(), &sid)?;
        ok(&updated)
    })
}

pub fn move_input(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (sid, iid) = (ctx.param("id").to_owned(), ctx.param("iid").to_owned());
        app.runtime.session(&sid)?;
        let body = ctx.body().await?;
        let Some(Value::String(before)) = body.get("before") else {
            return Err(invalid("before must be an input id"));
        };
        let item = app.runtime.inputs.move_before(&sid, &iid, before).map_err(CoreError::from)?;
        publish(&app, "input.updated", item.clone(), &sid)?;
        let inputs = app.runtime.inputs.list(Some(&sid), None).map_err(CoreError::from)?;
        ok(&json!({"input": item, "inputs": inputs}))
    })
}

pub fn next_input(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let result = app.runtime.release_input(ctx.param("id"))?;
        Ok(HttpResponse::json(202, &result))
    })
}

// -- approvals and questions -------------------------------------------------------------------

pub fn interrupt(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id");
        app.runtime.session(sid)?;
        app.runtime.interrupt(sid, None).await?;
        Ok(HttpResponse::empty(204))
    })
}

pub fn permissions(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id");
        app.runtime.session(sid)?;
        ok(&Value::Array(app.runtime.pending_approvals(sid)))
    })
}

pub fn permission_reply(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (sid, pid) = (ctx.param("id").to_owned(), ctx.param("pid").to_owned());
        let body = ctx.body().await?;
        let allow = match body.get("reply") {
            Some(Value::String(reply)) if reply == "allow" => true,
            Some(Value::String(reply)) if reply == "deny" => false,
            _ => return Err(invalid("reply must be 'allow' or 'deny'")),
        };
        let scope = match body.get("scope") {
            None => "once".to_owned(),
            Some(Value::String(scope)) => scope.clone(),
            Some(_) => return Err(invalid("scope and note must be strings")),
        };
        let note = match body.get("note") {
            None => String::new(),
            Some(Value::String(note)) => note.clone(),
            Some(_) => return Err(invalid("scope and note must be strings")),
        };
        app.runtime.reply(&sid, &pid, allow, ReplyOptions { scope, note, ..Default::default() })?;
        Ok(HttpResponse::empty(204))
    })
}

pub fn grants(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id");
        app.runtime.session(sid)?;
        if ctx.method == "DELETE" {
            app.runtime.clear_grants(sid);
            return Ok(HttpResponse::empty(204));
        }
        ok(&json!({"grants": app.runtime.session_grants(sid)}))
    })
}

pub fn questions(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id");
        app.runtime.session(sid)?;
        ok(&Value::Array(app.runtime.pending_questions(Some(sid))))
    })
}

pub fn all_questions(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { ok(&Value::Array(app.runtime.pending_questions(None))) })
}

pub fn question_reply(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (sid, qid) = (ctx.param("id").to_owned(), ctx.param("qid").to_owned());
        app.runtime.session(&sid)?;
        let body = ctx.body().await?;
        let answers = body.get("answers").cloned().unwrap_or(Value::Null);
        app.runtime.reply_question(&sid, &qid, &answers, None, None)?;
        Ok(HttpResponse::empty(204))
    })
}
