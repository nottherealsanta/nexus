//! The Manager's HTTP routes (`server.py` `/api/manager`).

use std::sync::Arc;

use nx_manager::service::{ChoiceError, Conflict, ManagerService, SayError, StartError};
use nx_types::CoreError;
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, response};

use super::config::{config_error, config_file};
use super::sessions::int_text;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn no_store() -> Vec<(&'static str, String)> {
    vec![("cache-control", "no-store".into())]
}

fn ok(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json(200, value))
}

fn ok_no_store(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json_with(200, value, no_store()))
}

fn no_content() -> Result<HttpResponse, CoreError> {
    Ok(response(204, Vec::new(), None, Vec::new()))
}

/// `_view_text`: a short opaque id, or `None` for an empty optional field.
pub(crate) fn view_text<'a>(
    body: &'a Map<String, Value>,
    name: &str,
    required: bool,
) -> Result<Option<&'a str>, CoreError> {
    match body.get(name) {
        Some(Value::String(value)) if !value.is_empty() => {
            if value.len() <= 128 && value.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
                Ok(Some(value))
            } else {
                Err(CoreError::Invalid(format!("{name} must be 1-128 printable ASCII characters without spaces")))
            }
        }
        None | Some(Value::Null | Value::String(_)) if required => {
            Err(CoreError::Invalid(format!("{name} is required")))
        }
        None | Some(Value::Null | Value::String(_)) => Ok(None),
        Some(_) => Err(CoreError::Invalid(format!("{name} must be a string or null"))),
    }
}

pub(crate) fn manager(app: &App) -> Result<Arc<ManagerService>, CoreError> {
    crate::manager::attach(&app.runtime, &app.client_views);
    crate::manager::service(&app.runtime)
}

/// Knuth's service gets the user's direct WhatsApp messages; every other `/api/manager/*` route means Nex.
fn knuth(app: &App) -> Result<Arc<ManagerService>, CoreError> {
    crate::manager::attach(&app.runtime, &app.client_views);
    let registry = crate::manager::registry(&app.runtime)?;
    registry.service("knuth").ok_or_else(|| CoreError::Internal("agent \"knuth\" is not available".into()))
}

fn conflict(error: Conflict) -> CoreError {
    let mut payload = Map::new();
    if let Some((key, value)) = error.extra {
        payload.insert(key.to_owned(), value);
    }
    CoreError::Conflict {
        message: error.message,
        code: Some(error.code),
        payload: (!payload.is_empty()).then_some(payload),
    }
}

fn start_error(error: StartError) -> CoreError {
    match error {
        StartError::Conflict(error) => conflict(error),
        StartError::Forbidden(error) => CoreError::Forbidden(error.0),
        StartError::Store(message) => CoreError::Internal(message),
    }
}

pub(crate) fn say_error(error: SayError) -> CoreError {
    match error {
        SayError::Forbidden(error) => CoreError::Forbidden(error.0),
        SayError::Conflict(error) => conflict(error),
        SayError::Value(message) => CoreError::Invalid(message),
    }
}

fn choice_error(error: ChoiceError) -> CoreError {
    match error {
        ChoiceError::Conflict(error) => conflict(error),
        ChoiceError::Value(message) => CoreError::Invalid(message),
    }
}

pub fn status(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { ok_no_store(&manager(&app)?.status()) })
}

pub fn episodes(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let rows: Vec<Value> = manager(&app)?
            .episodes()
            .into_iter()
            .map(|session| {
                json!({"id": session.id, "created": session.created, "updated": session.updated,
                       "continued_from": session.continued_from, "model": session.model})
            })
            .collect();
        ok(&Value::Array(rows))
    })
}

pub fn context(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { ok_no_store(&manager(&app)?.context_view()) })
}

pub fn audit(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let raw = ctx.query.get("limit").unwrap_or("100");
        let limit = int_text(raw).map_err(|_| CoreError::Invalid("limit must be an integer".into()))?;
        let limit = limit.clamp(1, 500) as usize;
        let tool = ctx.query.get("tool").filter(|tool| !tool.is_empty()).map(str::to_owned);
        let rows = app.runtime.store.r(move |db| db.audit(limit, tool.as_deref())).await.map_err(CoreError::from)?;
        ok(&Value::Array(rows.into_iter().map(Value::Object).collect()))
    })
}

/// `manager_soul` and `manager_memory`: GET or PUT one of the Manager's files, with an optimistic revision.
fn manager_file(_app: Arc<App>, mut ctx: Ctx, kind: &'static str) -> Reply {
    Box::pin(async move {
        use nx_manager::files::{memory, soul};
        let (limit, applies) = match kind {
            "soul" => (soul::MAX_SOUL_CHARS, "next_voice_call"),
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
        let home = nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?;
        let lock = static_lock();
        let _guard = lock.lock().await;
        let result = tokio::task::spawn_blocking(move || -> Result<Value, CoreError> {
            Ok(match kind {
                "soul" => {
                    let path = soul::soul_path(&home);
                    let current = soul::soul_revision(&path, None);
                    if put {
                        let text = text.unwrap_or_default();
                        if revision.as_ref().is_some_and(|revision| *revision != current) {
                            return Ok(json!({"error": "conflict", "text": soul::read_soul(&path, false),
                                             "revision": current}));
                        }
                        let written = soul::write_soul(&text, &path).map_err(CoreError::Invalid)?;
                        let revision = soul::soul_revision(&path, None);
                        return Ok(json!({"text": written, "revision": revision, "limit": limit, "applies": applies}));
                    }
                    let text = soul::read_soul(&path, false);
                    let revision = soul::soul_revision(&path, None);
                    json!({"text": text, "revision": revision, "limit": limit, "applies": applies})
                }
                _ => {
                    let path = memory::memory_path(&home);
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
        ok_no_store(&result)
    })
}

fn static_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &LOCK
}

pub fn soul(app: Arc<App>, ctx: Ctx) -> Reply {
    manager_file(app, ctx, "soul")
}

pub fn memory(app: Arc<App>, ctx: Ctx) -> Reply {
    manager_file(app, ctx, "memory")
}

pub fn consent(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let accept = match body.get("accept") {
            Some(Value::Bool(accept)) => *accept,
            _ => return Err(CoreError::Invalid("accept must be a boolean".into())),
        };
        if accept && body.get("version").and_then(Value::as_f64) != Some(nx_manager::consent::NOTICE_VERSION as f64) {
            return Err(CoreError::Invalid(format!(
                "version must be the notice version being acknowledged ({})",
                nx_manager::consent::NOTICE_VERSION
            )));
        }
        let service = manager(&app)?;
        let settings = service.settings();
        let primary = nx_manager::consent::provider_of(&settings.model).to_owned();
        let fallback = (!settings.fallback_model.is_empty())
            .then(|| nx_manager::consent::provider_of(&settings.fallback_model).to_owned());
        let reference = match body.get("provider") {
            None | Some(Value::Null) => settings.model.clone(),
            Some(Value::String(provider))
                if provider == &primary || fallback.as_deref() == Some(provider.as_str()) || provider == "codex" =>
            {
                format!("{provider}/x")
            }
            _ => {
                return Err(CoreError::Invalid(
                    "provider must be omitted (the Manager's model), the Manager's fallback provider, or \
                     \"codex\" (GPT-Live)"
                        .into(),
                ));
            }
        };
        let result = service.consent.set(&reference, accept).map_err(CoreError::Invalid)?;
        ok(&result)
    })
}

pub fn session(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let service = manager(&app)?;
        if ctx.method == "POST" {
            return ok_no_store(&service.debug_session().await);
        }
        let value = service.current_episode().map(|session| service.session_json(&session)).unwrap_or(Value::Null);
        ok_no_store(&value)
    })
}

pub fn live_stop(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let call_id = view_text(&body, "call_id", false)?.map(str::to_owned);
        let ignored = manager(&app)?
            .live_stop(stream_id, call_id.as_deref())
            .await
            .map_err(|error| CoreError::Forbidden(error.0))?;
        if ignored {
            return ok(&json!({"ok": true, "ignored": true}));
        }
        no_content()
    })
}

pub fn start(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let client_id = view_text(&body, "client_id", true)?.unwrap_or_default();
        let audio = match body.get("audio") {
            None => true,
            Some(Value::Bool(audio)) => *audio,
            Some(_) => return Err(CoreError::Invalid("audio must be a boolean".into())),
        };
        let result = manager(&app)?.start(stream_id, client_id, audio).await.map_err(start_error)?;
        ok_no_store(&result)
    })
}

pub fn wake(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let client_id = view_text(&body, "client_id", true)?.unwrap_or_default();
        let enabled_now;
        {
            let _guard = app.config_lock.lock().await;
            let file = config_file()?;
            let current = file.read().map_err(config_error)?;
            enabled_now = !current["values"]["manager"]["enabled"].as_bool().unwrap_or(false);
            if enabled_now {
                let revision = current["revision"].as_str().unwrap_or_default().to_owned();
                let set: Map<String, Value> = [("manager.enabled".into(), Value::Bool(true))].into_iter().collect();
                match file.patch(&revision, &set, &[]) {
                    Ok(result) => {
                        app.note_config_revision(&result["revision"]);
                        super::publish(&app, "config.changed", json!({"revision": result["revision"]}))?;
                    }
                    Err(nx_config::ConfigError::Conflict) => {
                        let mut payload = Map::new();
                        payload.insert("error".into(), nx_config::ConfigError::Conflict.to_string().into());
                        payload.insert("code".into(), "revision_conflict".into());
                        return Ok(HttpResponse::json_with(409, &Value::Object(payload), Vec::new()));
                    }
                    Err(error) => return Err(config_error(error)),
                }
            }
        }
        let result = manager(&app)?.start(stream_id, client_id, true).await.map_err(start_error)?;
        let mut result = result;
        if let Some(map) = result.as_object_mut() {
            map.insert("enabled_now".into(), enabled_now.into());
        }
        ok_no_store(&result)
    })
}

pub fn stop(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let call_id = view_text(&body, "call_id", false)?.map(str::to_owned);
        let ignored =
            manager(&app)?.stop(stream_id, call_id.as_deref()).await.map_err(|error| CoreError::Forbidden(error.0))?;
        if ignored {
            return ok(&json!({"ok": true, "ignored": true}));
        }
        no_content()
    })
}

pub fn live_start(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let result = manager(&app)?.live_start(stream_id).await.map_err(start_error)?;
        ok_no_store(&result)
    })
}

pub fn say(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let result = manager(&app)?
            .say(stream_id, body.get("text").unwrap_or(&Value::Null), body.get("source").unwrap_or(&Value::Null))
            .map_err(say_error)?;
        Ok(HttpResponse::json(202, &result))
    })
}

pub fn message(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "POST" {
            let body = ctx.body().await?;
            let nex = manager(&app)?;
            let old = body
                .get("origin")
                .and_then(Value::as_str)
                .zip(body.get("message_id").and_then(Value::as_str))
                .is_some_and(|(origin, id)| nex.message_exists(origin, id));
            let service = if old { nex } else { knuth(&app)? };
            let result = service.send_message(&Value::Object(body)).await.map_err(say_error)?;
            return Ok(HttpResponse::json(202, &result));
        }
        let origin = ctx.query_param("origin");
        if origin != "whatsapp" {
            return Err(CoreError::Invalid("origin must be 'whatsapp'".into()));
        }
        let message_id = ctx.query_param("message_id");
        let id_len = message_id.chars().count();
        if !(1..=200).contains(&id_len) {
            return Err(CoreError::Invalid("message_id must be a string of 1-200 characters".into()));
        }
        let wait = match ctx.query.get("wait") {
            None => 0.0,
            Some(raw) => {
                let wait: f64 =
                    raw.parse().map_err(|_| CoreError::Invalid("wait must be a number from 0 to 30".into()))?;
                if !wait.is_finite() || !(0.0..=30.0).contains(&wait) {
                    return Err(CoreError::Invalid("wait must be a number from 0 to 30".into()));
                }
                wait
            }
        };
        let knuth_service = knuth(&app)?;
        let result = if knuth_service.message_exists(origin, message_id) {
            knuth_service.message_status(origin, message_id, wait).await
        } else {
            manager(&app)?.message_status(origin, message_id, wait).await
        };
        let Some(result) = result else {
            return Err(CoreError::NotFound("no message with that id".into()));
        };
        ok_no_store(&result)
    })
}

pub fn cancel(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let mut result = manager(&app)?.cancel(stream_id).await.map_err(|error| CoreError::Forbidden(error.0))?;
        let stopped = app.speech().stop().await;
        if let Some(map) = result.as_object_mut() {
            map.insert("speech_stopped".into(), stopped.into());
        }
        ok(&result)
    })
}

pub fn activity(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let (Some(listening), Some(speaking)) =
            (body.get("listening").and_then(Value::as_bool), body.get("speaking").and_then(Value::as_bool))
        else {
            return Err(CoreError::Invalid("listening and speaking must be booleans".into()));
        };
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        manager(&app)?.activity(stream_id, listening, speaking).map_err(|error| CoreError::Forbidden(error.0))?;
        no_content()
    })
}

pub fn card_dismiss(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let card_id = view_text(&body, "card_id", true)?.unwrap_or_default();
        let stream_id = view_text(&body, "stream_id", false)?.map(str::to_owned);
        manager(&app)?.dismiss_card(stream_id.as_deref(), card_id).map_err(|error| CoreError::Forbidden(error.0))?;
        no_content()
    })
}

pub fn card_choose(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let card_id = view_text(&body, "card_id", true)?.unwrap_or_default();
        let option = view_text(&body, "option", true)?.unwrap_or_default();
        let result = manager(&app)?.choose_card(card_id, &Value::String(option.to_owned())).map_err(choice_error)?;
        Ok(HttpResponse::json(202, &result))
    })
}

pub fn navigate_result(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let ok = match body.get("ok") {
            Some(Value::Bool(ok)) => *ok,
            _ => return Err(CoreError::Invalid("ok must be a boolean and reason a string".into())),
        };
        let reason = match body.get("reason") {
            None | Some(Value::Null) => None,
            Some(Value::String(reason)) => Some(reason.clone()),
            Some(_) => return Err(CoreError::Invalid("ok must be a boolean and reason a string".into())),
        };
        let reason = reason
            .filter(|reason| !reason.is_empty())
            .map(|reason| if reason.chars().count() > 300 { reason.chars().take(300).collect() } else { reason });
        let request_id = view_text(&body, "request_id", true)?.unwrap_or_default();
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        manager(&app)?
            .navigate_result(stream_id, request_id, ok, reason)
            .map_err(|error| CoreError::Forbidden(error.0))?;
        no_content()
    })
}
