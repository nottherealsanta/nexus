//! General agents: listing, conversations, and each agent's memory and character.

use std::sync::Arc;

use nx_manager::files::{memory, soul};
use nx_manager::general;
use nx_types::CoreError;
use serde_json::{Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn no_store() -> Vec<(&'static str, String)> {
    vec![("cache-control", "no-store".into())]
}

fn registry(app: &App) -> Result<Arc<nx_manager::registry::Registry>, CoreError> {
    crate::manager::attach(&app.runtime, &app.client_views);
    crate::manager::registry(&app.runtime)
}

fn unavailable(reason: String) -> CoreError {
    CoreError::Conflict { message: reason, code: Some("agent_unavailable".into()), payload: None }
}

fn conflict(reason: String, code: &str) -> CoreError {
    CoreError::Conflict { message: reason, code: Some(code.into()), payload: None }
}

pub fn agents(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let registry = registry(&app)?;
        let set = registry.refresh_async().await.map_err(CoreError::Internal)?;
        let agents: Vec<Value> = set
            .agents
            .iter()
            .map(|agent| {
                let mut value = agent.to_json(false);
                let service = registry.service(&agent.id);
                let running = service.as_ref().is_some_and(|service| service.is_working());
                let session_id =
                    service.as_ref().and_then(|service| service.current_episode()).map(|session| json!(session.id));
                value["running"] = json!(running);
                value["session_id"] = session_id.unwrap_or(Value::Null);
                value
            })
            .collect();
        let problems: Vec<Value> = set.problems.iter().map(|p| p.to_json()).collect();
        Ok(HttpResponse::json(
            200,
            &json!({"agents": agents, "problems": problems, "toolboxes": general::toolboxes_json()}),
        ))
    })
}

/// `POST /api/general/agents`: create a new agent with no toolboxes by default.
pub fn create_agent(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let allowed = ["id", "name", "description", "character"];
        if let Some(key) = body.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(CoreError::Invalid(format!("unknown field {key:?}")));
        }
        let required = |key: &str| -> Result<String, CoreError> {
            body
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| CoreError::Invalid(format!("{key} must be a string")))
        };
        let id = required("id")?;
        let name = required("name")?;
        let description = required("description")?;
        let character = required("character")?;
        let registry = registry(&app)?;
        let home = registry.home().to_path_buf();
        let created = tokio::task::spawn_blocking(move || {
            general::create_agent(&home, &id, &name, &description, &character)
        })
        .await
        .map_err(|error| CoreError::Internal(format!("agent creation failed: {error}")))?;
        let agent = match created {
            Ok(agent) => agent,
            Err(general::CreateAgentError::Invalid(error)) => return Err(CoreError::Invalid(error)),
            Err(general::CreateAgentError::Exists) => {
                return Err(conflict("an agent with that id already exists".into(), "agent_exists"));
            }
            Err(general::CreateAgentError::Io(error)) => return Err(CoreError::Internal(error)),
        };
        registry.refresh_async().await.map_err(CoreError::Internal)?;
        Ok(HttpResponse::json_with(201, &agent.to_json(true), no_store()))
    })
}

pub fn agent(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let id = ctx.param("id").to_owned();
        let registry = registry(&app)?;
        let set = registry.refresh_async().await.map_err(CoreError::Internal)?;
        match set.find(&id) {
            Some(agent) => Ok(HttpResponse::json(200, &agent.to_json(true))),
            None => Err(CoreError::NotFound(format!("unknown general agent {id:?}"))),
        }
    })
}

/// `POST /api/general/agents/{id}/session`: `{new: false}` returns (creating when needed) the agent's current
/// conversation; `{new: true}` starts a fresh one, refused with 409 while a turn runs.
pub fn session(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let id = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let new = match body.get("new") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(CoreError::Invalid("new must be a boolean".into())),
        };
        let registry = registry(&app)?;
        let set = registry.refresh_async().await.map_err(CoreError::Internal)?;
        if set.find(&id).is_none() {
            if let Some(reason) = registry.problem_for(&id) {
                return Err(unavailable(reason));
            }
            return Err(CoreError::NotFound(format!("unknown general agent {id:?}")));
        }
        let Some(service) = registry.service(&id) else {
            return Err(unavailable(format!("agent {id:?} is not available")));
        };
        if let Err(reason) = service.require_available() {
            return Err(unavailable(reason));
        }
        let result = if new {
            if service.is_working()
                || service.queue_len() > 0
                || service.current_call().is_some_and(|call| call.active)
            {
                return Err(conflict("a turn is running for this agent".into(), "agent_busy"));
            }
            service.new_conversation().await
        } else {
            service.ensure_conversation().await
        };
        let session = result.map_err(|error| match error {
            nx_manager::service::StoreError::Message(message) => conflict(message, "agent_busy"),
            other => CoreError::Internal(other.to_string()),
        })?;
        Ok(HttpResponse::json_with(200, &service.session_json(&session), no_store()))
    })
}

/// `GET` or `PUT` one file of a General agent: `memory` (`memory.md`) or `character` (`agent.md` body).
fn agent_file(app: Arc<App>, mut ctx: Ctx, kind: &'static str) -> Reply {
    Box::pin(async move {
        let id = ctx.param("id").to_owned();
        let (limit, applies) = match kind {
            "character" => (
                general::MAX_BODY_CHARS,
                if id == "nex" { "next_voice_call" } else { "next_conversation" },
            ),
            _ => (memory::MAX_MEMORY_CHARS, "next_episode"),
        };
        let put = ctx.method == "PUT";
        let body = if put { Some(ctx.body().await?) } else { None };
        let text = match body.as_ref().and_then(|body| body.get("text")) {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        };
        let revision = match body.as_ref().and_then(|body| body.get("revision")) {
            None | Some(Value::Null) => None,
            Some(Value::String(revision)) => Some(revision.clone()),
            Some(_) => return Err(CoreError::Invalid("revision must be a string".into())),
        };
        if put && text.is_none() {
            return Err(CoreError::Invalid("text must be a string".into()));
        }
        let registry = registry(&app)?;
        let set = registry.refresh_async().await.map_err(CoreError::Internal)?;
        if set.find(&id).is_none() {
            if let Some(reason) = registry.problem_for(&id) {
                return Err(unavailable(reason));
            }
            return Err(CoreError::NotFound(format!("unknown general agent {id:?}")));
        }
        let home = nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?;
        let lock = static_lock();
        let _guard = lock.lock().await;
        let result = tokio::task::spawn_blocking(move || -> Result<Value, CoreError> {
            Ok(match kind {
                "character" => {
                    let path = general::agent_path(&home, &id);
                    let current_text = soul::read_soul_for(&path, &id, false);
                    let current = soul::soul_revision_for(&path, &id, Some(&current_text));
                    if put {
                        let text = text.unwrap_or_default();
                        if revision.as_ref().is_some_and(|revision| *revision != current) {
                            return Ok(json!({"error": "conflict", "text": current_text, "revision": current}));
                        }
                        let written = soul::write_soul_for(&text, &path, &id).map_err(CoreError::Invalid)?;
                        let revision = soul::soul_revision_for(&path, &id, Some(&written));
                        return Ok(json!({"text": written, "revision": revision, "limit": limit, "applies": applies}));
                    }
                    json!({"text": current_text, "revision": current, "limit": limit, "applies": applies})
                }
                _ => {
                    let path = general::memory_path(&home, &id);
                    let current = memory::memory_revision(&path);
                    if put {
                        let text = text.unwrap_or_default();
                        if revision.as_ref().is_some_and(|revision| *revision != current) {
                            return Ok(json!({"error": "conflict", "text": memory::read_memory(&path),
                                             "revision": current}));
                        }
                        let written = memory::write_memory(&text, &path).map_err(CoreError::Invalid)?;
                        let revision = memory::memory_revision(&path);
                        return Ok(json!({"text": written, "revision": revision, "limit": limit, "applies": applies}));
                    }
                    let text = memory::read_memory(&path);
                    let revision = memory::memory_revision(&path);
                    json!({"text": text, "revision": revision, "limit": limit, "applies": applies})
                }
            })
        })
        .await
        .map_err(super::fs::join)??;
        if result.get("error").is_some() {
            return Ok(HttpResponse::json_with(409, &result, no_store()));
        }
        Ok(HttpResponse::json_with(200, &result, no_store()))
    })
}

fn static_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &LOCK
}

pub fn memory(app: Arc<App>, ctx: Ctx) -> Reply {
    agent_file(app, ctx, "memory")
}

pub fn character(app: Arc<App>, ctx: Ctx) -> Reply {
    agent_file(app, ctx, "character")
}

