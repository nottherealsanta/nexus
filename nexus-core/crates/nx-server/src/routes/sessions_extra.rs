//! Session routes backed by the runtime and store: model, agent, directory, fork, tree, context, diagnostics,
//! inspector, subagent usage, btw, handoff, artifacts and drafts (`server.py`).

use std::collections::HashMap;
use std::sync::Arc;

use nx_store::inspector_data;
use nx_types::CoreError;
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, response};
use crate::idempotency::expected_revision;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

fn ok(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json(200, value))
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

fn no_content() -> Result<HttpResponse, CoreError> {
    Ok(response(204, Vec::new(), None, Vec::new()))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, CoreError> + Send + 'static) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(f).await.map_err(super::fs::join)?
}

// -- model, agent, workspace tools, seen, switch cost ------------------------------------------

pub fn model(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let model = match body.get("model") {
            None => return Err(invalid("'model'")),
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Null) => None,
            Some(_) => return Err(invalid("model must be a string")),
        };
        let current = app.runtime.session(&sid)?;
        let mut fields = nx_store::SessionUpdate { model: model.clone(), ..Default::default() };
        if let Some(model) = model.as_deref().filter(|value| !value.is_empty())
            && current.parent_id.is_none()
            && let Some(remembered) = app.runtime.model_effort(model)?
            && !remembered.is_empty()
        {
            fields.effort = Some(remembered);
        }
        fields.expected_revision =
            expected_revision(ctx.header("if-match"), body.get("expected_revision")).map_err(CoreError::Invalid)?;
        let session = app.runtime.update_session(&sid, fields)?;
        if session.parent_id.is_none()
            && let Some(model) = model.as_deref().filter(|value| !value.is_empty())
        {
            app.runtime.remember_model(&session.agent, model)?;
        }
        ok(&app.runtime.session_json(&session)?)
    })
}

pub fn agent(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let agent = match body.get("agent") {
            None => return Err(invalid("'agent'")),
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Null) => None,
            Some(_) => return Err(invalid("agent must be a string")),
        };
        let expected =
            expected_revision(ctx.header("if-match"), body.get("expected_revision")).map_err(CoreError::Invalid)?;
        let fields = nx_store::SessionUpdate { agent, expected_revision: expected, ..Default::default() };
        let session = app.runtime.update_session(&sid, fields)?;
        if session.parent_id.is_none() {
            app.runtime.remember_agent(&session.agent)?;
        }
        ok(&app.runtime.session_json(&session)?)
    })
}

pub fn workspace_tools(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.activate_workspace_tools(&sid, "api")?;
        let session = app.runtime.session(&sid)?;
        ok(&app.runtime.session_json(&session)?)
    })
}

pub fn seen(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.mark_seen(&sid)?;
        if let Some(server) = crate::services::of(&app.runtime) {
            server.attention.settle().await;
        }
        no_content()
    })
}

pub fn switch_cost(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let model = ctx.query.get("model");
        let agent = ctx.query.get("agent");
        ok(&app.runtime.switch_cost(&sid, model, agent)?)
    })
}

// -- directory, shell, fork, children, tree ------------------------------------------------------

pub fn directory(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let target = body.get("directory").cloned().unwrap_or(Value::Null);
        let result = app.runtime.change_directory(&sid, &target, "api").await?;
        let status = if result["status"] == "pending" { 202 } else { 200 };
        let session = app.runtime.session(&sid)?;
        let mut payload = app.runtime.session_json(&session)?;
        if let Some(map) = payload.as_object_mut() {
            map.insert("change".into(), result);
        }
        Ok(HttpResponse::json(status, &payload))
    })
}

pub fn shell(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let command = match body.get("command") {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => return Err(invalid("command must be a string")),
        };
        ok(&app.runtime.shell(&sid, &command, 600.0).await?)
    })
}

pub fn fork(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.header("idempotency-key").is_none_or(str::is_empty) {
            return Err(invalid("Idempotency-Key is required for a message fork"));
        }
        let sid = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let message_id = body
            .get("message_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| invalid("message_id must be a non-empty string"))?;
        Ok(HttpResponse::json(201, &app.runtime.fork_message(&sid, message_id)?))
    })
}

pub fn children(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.session(&sid)?;
        let key = sid.clone();
        let rows = app
            .runtime
            .store
            .r(move |db| {
                if db.session(&key)?.is_none() {
                    return Err(nx_store::Error::NotFound(format!("no session {key}")));
                }
                db.children(&key, "include")
            })
            .await
            .map_err(CoreError::from)?;
        ok(&Value::Array(app.runtime.sessions_json(&rows)?))
    })
}

pub fn tree(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        ok(&app.runtime.tree(&sid)?)
    })
}

// -- context, tokens and subagent usage ---------------------------------------------------------

async fn session_totals(ledger: &Value) -> Result<Value, CoreError> {
    let catalog_data = match nx_llm::catalog::load(false).await {
        Ok((data, _)) => (*data).clone(),
        Err(_) => Value::Object(Map::new()),
    };
    let models = ledger.get("models").and_then(Value::as_object).cloned().unwrap_or_default();
    Ok(nx_llm::catalog::ledger_totals(&catalog_data, &models))
}

pub fn context(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let summary = matches!(ctx.query_param("summary"), "1" | "true");
        let breakdown = matches!(ctx.query_param("breakdown"), "1" | "true");
        let mut data = app.runtime.context_usage(&sid, summary, breakdown).await?;
        if summary {
            let mut keys: Vec<&str> = vec!["used", "window", "exact", "context_complete"];
            if breakdown {
                keys.extend(["parts", "parts_exact", "stats"]);
            }
            let source = data.as_object().cloned().unwrap_or_default();
            let mut picked = Map::new();
            for key in keys {
                if let Some(value) = source.get(key) {
                    picked.insert(key.to_owned(), value.clone());
                }
            }
            data = Value::Object(picked);
        }
        if summary || breakdown {
            let key = sid.clone();
            let ledger = app
                .runtime
                .store
                .r(move |db| db.session_usage(&key))
                .await
                .map_err(CoreError::from)?;
            let totals = session_totals(&ledger).await?;
            if let Some(map) = data.as_object_mut() {
                if summary {
                    map.insert("totals".into(), totals.clone());
                }
                if breakdown {
                    let cost = if totals["cost"].is_null() { Value::Null } else { totals["cost"]["total"].clone() };
                    let stats = map.entry("stats").or_insert_with(|| Value::Object(Map::new()));
                    if let Some(stats) = stats.as_object_mut() {
                        stats.insert("cost".into(), cost);
                    }
                }
            }
        }
        ok(&data)
    })
}

pub fn subagent_usage(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.session(&sid)?;
        let runtime = app.runtime.clone();
        let key = sid.clone();
        let rows: Vec<(String, String, Option<i64>, i64, Value)> = blocking(move || {
            let descendants = runtime.store.peek(|db| db.descendants(&key)).map_err(CoreError::from)?;
            let mut out = Vec::new();
            for child in descendants {
                let model = runtime
                    .session_json(&child)?
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let measured = if matches!(model.split('/').next(), Some("claude-code" | "agy")) {
                    None
                } else {
                    runtime.measured_input(&child.id, &model)?
                };
                let id = child.id.clone();
                let counts = runtime.store.peek(|db| db.session_counts(&id)).map_err(CoreError::from)?;
                let ledger = runtime.store.peek(|db| db.session_usage(&id)).map_err(CoreError::from)?;
                let calls = counts["tool_calls"].as_i64().unwrap_or(0);
                let models = ledger.get("models").cloned().unwrap_or_else(|| Value::Object(Map::new()));
                out.push((child.id, model, measured, calls, models));
            }
            Ok(out)
        })
        .await?;
        if rows.is_empty() {
            return ok(&json!({}));
        }
        let catalog_data = match nx_llm::catalog::load(false).await {
            Ok((data, _)) => (*data).clone(),
            Err(_) => Value::Object(Map::new()),
        };
        let mut windows: HashMap<String, Value> = HashMap::new();
        let mut result = Map::new();
        for (child_id, model, used, calls, ledger) in rows {
            if used.is_some() && !windows.contains_key(&model) {
                let (provider, model_id) = match model.split_once('/') {
                    Some((provider, id)) => (provider, id),
                    None => (model.as_str(), ""),
                };
                let window = nx_llm::catalog::models_for(&catalog_data, provider)
                    .into_iter()
                    .find(|info| info.id == model_id)
                    .and_then(|info| info.context)
                    .map(Value::from)
                    .unwrap_or(Value::Null);
                windows.insert(model.clone(), window);
            }
            let cost = match ledger.as_object() {
                Some(models) if !models.is_empty() => {
                    let totals = nx_llm::catalog::ledger_totals(&catalog_data, models);
                    if totals["cost"].is_null() { Value::Null } else { totals["cost"]["total"].clone() }
                }
                _ => Value::Null,
            };
            let mut row = Map::new();
            row.insert("used".into(), json!(used));
            row.insert(
                "window".into(),
                if used.is_some() {
                    windows.get(&model).cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                },
            );
            row.insert("tool_calls".into(), json!(calls));
            row.insert("cost".into(), cost);
            result.insert(child_id, Value::Object(row));
        }
        Ok(HttpResponse::json_with(200, &Value::Object(result), vec![("cache-control", "no-store".into())]))
    })
}

// -- diagnostics and the inspector --------------------------------------------------------------

pub fn diagnostics(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        if ctx.method == "POST" {
            app.runtime.session(&sid)?;
            let body = ctx.body().await?;
            let keep = match body.get("keep") {
                Some(Value::Bool(keep)) => *keep,
                _ => return Err(invalid("keep must be a boolean")),
            };
            let key = sid.clone();
            app.runtime
                .store
                .w(move |db| db.keep_diagnostics(&key, keep))
                .await
                .map_err(CoreError::from)?;
        }
        app.runtime.session(&sid)?;
        let key = sid.clone();
        let value = blocking(move || {
            let store = app.runtime.store.clone();
            let db = store.db();
            let compaction = db.compaction(&key).map_err(CoreError::from)?;
            let waits = db.wait_lifecycle(&key, None).map_err(CoreError::from)?;
            let path = db.path().to_path_buf();
            drop(db);
            let conn =
                rusqlite::Connection::open(path).map_err(|error| CoreError::Internal(error.to_string()))?;
            let keep: Option<i64> = conn
                .query_row("select keep from session_diagnostics where session_id = ?", [&key], |row| row.get(0))
                .optional()
                .map_err(|error| CoreError::Internal(error.to_string()))?;
            let mut out = Map::new();
            out.insert("keep".into(), Value::Bool(keep.is_some_and(|keep| keep != 0)));
            out.insert(
                "compaction".into(),
                compaction.map(Value::Object).unwrap_or(Value::Null),
            );
            out.insert("waits".into(), waits);
            Ok(Value::Object(out))
        })
        .await?;
        ok(&value)
    })
}

fn inspector_target(app: &App, ctx: &Ctx) -> Result<(String, Option<String>), CoreError> {
    let sid = ctx.param("id").to_owned();
    app.runtime.session(&sid)?;
    let session = ctx.query.get("session").filter(|value| !value.is_empty()).map(str::to_owned);
    if let Some(session) = &session {
        app.runtime.session(session)?;
    }
    Ok((sid, session))
}

fn pretty(value: &Value) -> String {
    nx_base::json::py_dumps(value, &nx_base::json::PyOptions::default().indented(2))
}

pub fn inspect(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (sid, session) = inspector_target(&app, &ctx)?;
        let query = &ctx.query;
        if query.get("page").is_some_and(|page| !matches!(page, "" | "0")) {
            return Err(invalid("page was removed in inspector v2; use before=<next_before>"));
        }
        let raw_limit = query.get("limit").filter(|value| !value.is_empty());
        let limit = match raw_limit {
            None => inspector_data::PAGE as i64,
            Some(text) => super::sessions::int_text(text).map_err(|_| invalid("limit must be an integer"))?,
        };
        let view = query.get("view").unwrap_or("Timing").to_owned();
        if !inspector_data::VIEWS.contains(&view.as_str()) {
            return Err(invalid("unknown inspector view"));
        }
        if !(1..=inspector_data::PAGE_MAX as i64).contains(&limit) {
            return Err(invalid(format!("limit must be between 1 and {}", inspector_data::PAGE_MAX)));
        }
        let types: Vec<String> =
            query.get("type").unwrap_or("").split(',').filter(|t| !t.is_empty()).map(str::to_owned).collect();
        let request = inspector_data::Query {
            view,
            before: query.get("before").filter(|value| !value.is_empty()).map(str::to_owned),
            limit: limit as usize,
            session: session.clone(),
            q: query.get("q").filter(|value| !value.is_empty()).map(str::to_owned),
            kind: query.get("kind").filter(|value| !value.is_empty()).map(str::to_owned),
            status: query.get("status").filter(|value| !value.is_empty()).map(str::to_owned),
            types,
            ..inspector_data::Query::default()
        };
        let sid2 = sid.clone();
        let mut data = app
            .runtime
            .store
            .r(move |db| inspector_data::inspect(db, &sid2, request))
            .await
            .map_err(CoreError::from)?;
        if !truthy(data.get("before"))
            && data["session"].as_str() == Some(sid.as_str())
            && matches!(data["view"].as_str(), Some("Requests" | "Raw"))
        {
            let (parts, label) = if data["view"].as_str() == Some("Requests") {
                let snapshot = pretty(&app.runtime.snapshot_json(&sid)?);
                let next = pretty(&app.runtime.context_usage(&sid, false, false).await?);
                (vec![("Snapshot", snapshot), ("Next request", next)], "Retained requests")
            } else {
                let session = app.runtime.session(&sid)?;
                let record = pretty(&app.runtime.session_json(&session)?);
                let key = sid.clone();
                let counts = app
                    .runtime
                    .store
                    .r(move |db| db.event_counts(&key))
                    .await
                    .map_err(CoreError::from)?;
                let counts = pretty(&Value::Object(counts));
                (vec![("Session record", record), ("Retained event counts", counts)], "Retained events")
            };
            let mut head = String::new();
            let mut omitted = data["omitted"].as_array().cloned().unwrap_or_default();
            for (name, body) in parts {
                let (body, lost) = inspector_data::clip(&body, inspector_data::EXTRA_MAX);
                head.push_str(&format!("{name}\n{body}\n\n"));
                if lost > 0 {
                    omitted.push(json!({"kind": "section", "bytes": lost,
                                        "reason": format!("{name} clipped to {} bytes", inspector_data::EXTRA_MAX)}));
                }
            }
            let old = data["text"].as_str().unwrap_or_default().to_owned();
            if let Some(map) = data.as_object_mut() {
                map.insert("omitted".into(), Value::Array(omitted));
                map.insert("text".into(), format!("{head}{label}\n{old}").into());
            }
        }
        Ok(HttpResponse::json_with(200, &data, vec![("cache-control", "no-store".into())]))
    })
}

pub fn inspect_head(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (sid, session) = inspector_target(&app, &ctx)?;
        let sid2 = sid.clone();
        let data = app
            .runtime
            .store
            .r(move |db| inspector_data::head(db, &sid2, session.as_deref()))
            .await
            .map_err(CoreError::from)?;
        Ok(HttpResponse::json_with(200, &data, vec![("cache-control", "no-store".into())]))
    })
}

pub fn inspect_record(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.session(&sid)?;
        let kind = ctx.query.get("kind").filter(|value| !value.is_empty()).map(str::to_owned);
        let ident = ctx.query.get("id").filter(|value| !value.is_empty()).map(str::to_owned);
        let (Some(kind), Some(ident)) = (kind, ident) else {
            return Err(invalid("kind and id are required"));
        };
        let sid2 = sid.clone();
        let kind2 = kind.clone();
        let ident2 = ident.clone();
        let found = app
            .runtime
            .store
            .r(move |db| inspector_data::record(db, &sid2, &kind2, &ident2))
            .await
            .map_err(CoreError::from)?;
        let Some(found) = found else {
            return Err(CoreError::NotFound(format!("no {kind} record {ident} in this session tree")));
        };
        Ok(HttpResponse::json_with(200, &found, vec![("cache-control", "no-store".into())]))
    })
}

// -- btw, handoff ------------------------------------------------------------------------------

pub fn btw(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        if ctx.method == "GET" {
            return ok(&app.runtime.btw_state(&sid)?);
        }
        let body = ctx.body().await?;
        let question = match body.get("question") {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => return Err(invalid("question must be a string")),
        };
        let request_id = body.get("request_id").and_then(Value::as_str);
        ok(&app.runtime.btw(&sid, &question, request_id).await?)
    })
}

pub fn handoff(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        Ok(HttpResponse::json(201, &app.runtime.handoff(&sid, "user").await?))
    })
}

pub fn handoff_stop(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let hid = ctx.param("hid").to_owned();
        ok(&app.runtime.stop_handoff(&sid, &hid).await?)
    })
}

pub fn handoff_remove(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        let hid = ctx.param("hid").to_owned();
        ok(&app.runtime.remove_handoff(&sid, &hid)?)
    })
}

// -- artifacts and drafts ----------------------------------------------------------------------

pub fn artifact_list(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        app.runtime.session(&sid)?;
        let key = sid.clone();
        let rows = app
            .runtime
            .store
            .r(move |db| {
                if db.session(&key)?.is_none() {
                    return Err(nx_store::Error::NotFound(format!("no session {key}")));
                }
                db.artifacts(&key)
            })
            .await
            .map_err(CoreError::from)?;
        let list: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                let mut out = Map::new();
                for key in ["id", "mime", "name", "bytes", "source", "created"] {
                    out.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
                }
                Value::Object(out)
            })
            .collect();
        ok(&Value::Array(list))
    })
}

pub fn artifact_one(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let aid = ctx.param("id").to_owned();
        let key = aid.clone();
        let record = app
            .runtime
            .store
            .r(move |db| db.artifact(&key))
            .await
            .map_err(CoreError::from)?
            .ok_or_else(|| CoreError::NotFound(format!("no artifact {aid}")))?;
        let sha = record.get("sha").and_then(Value::as_str).unwrap_or_default().to_owned();
        let mime = record
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream")
            .to_owned();
        let raw = blocking(move || {
            nx_store::artifacts::read_blob(&sha)
                .map_err(|_| CoreError::NotFound("the artifact's bytes are gone".into()))
        })
        .await?;
        Ok(response(
            200,
            raw,
            Some(&mime),
            vec![
                ("content-disposition", "attachment".into()),
                ("x-content-type-options", "nosniff".into()),
                ("content-security-policy", "sandbox".into()),
                ("cache-control", "private, max-age=31536000, immutable".into()),
            ],
        ))
    })
}

fn string_list(body: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, CoreError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid(format!("{key} must be a list of strings")))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(invalid(format!("{key} must be a list of strings"))),
    }
}

pub fn draft_context(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let target = if let Some(project) = body.get("project").filter(|value| truthy(Some(value))) {
            let id = project.as_str().ok_or_else(|| invalid("project must be a string"))?;
            app.runtime.project(id)?
        } else {
            let directory = body
                .get("directory")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("'directory'"))?;
            app.runtime.open_project(directory, None, false)?
        };
        let model = body.get("model").and_then(Value::as_str);
        let effort = body.get("effort").and_then(Value::as_str);
        let agent = body.get("agent").and_then(Value::as_str);
        let disabled = string_list(&body, "disabled_tools")?;
        let worktree = match body.get("worktree") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid("worktree must be true or false")),
        };
        let data =
            app.runtime.draft_context(&target, model, effort, agent, disabled.as_deref(), None, worktree).await?;
        ok(&data)
    })
}

pub fn draft_agent(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let path = super::config::project_path(&app, &ctx)?;
        let agent = app.runtime.remembered_agent(path.as_deref())?;
        ok(&json!({"agent": agent}))
    })
}

pub fn session_snapshot_json(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        ok(&app.runtime.snapshot_json(&sid)?)
    })
}
