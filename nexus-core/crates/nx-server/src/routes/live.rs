//! Client views, the wake listener and playback state (`wake.py`), presence and Web Push (`server.py`).

use std::sync::Arc;

use nx_services::CoreError;
use nx_services::wake::{MAX_WAKE_JSON, parse_body, text_field};
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, response};

use super::{project, session};

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn no_store() -> Vec<(&'static str, String)> {
    vec![("cache-control", "no-store".into())]
}

fn answer(status: u16, value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json_with(status, value, no_store()))
}

fn no_content() -> Result<HttpResponse, CoreError> {
    Ok(response(204, Vec::new(), None, Vec::new()))
}

/// `_view_text`: a short opaque id, or `None` for an empty optional field.
fn view_text<'a>(body: &'a Map<String, Value>, name: &str, required: bool) -> Result<Option<&'a str>, CoreError> {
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

pub fn client_view(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let stream_id = view_text(&body, "stream_id", true)?.unwrap_or_default();
        let client_id = view_text(&body, "client_id", true)?.unwrap_or_default();
        let project_id = view_text(&body, "project", false)?;
        let session_id = view_text(&body, "session", false)?;
        let panel = view_text(&body, "panel", false)?;
        let found = project_id.map(|id| project(&app, id)).transpose()?;
        let mut owner = project_id.map(str::to_owned);
        if let Some(id) = session_id {
            let session = session(&app, id)?;
            if found.as_ref().is_some_and(|project| session.project_id != project.id) {
                return Err(CoreError::Invalid("session does not belong to project".into()));
            }
            owner = Some(session.project_id);
        }
        let mut view = app.client_views.report(stream_id, client_id, owner.as_deref(), session_id, panel)?;
        // Do not echo the capability that authorized this report.
        if let Some(view) = view.as_object_mut() {
            view.shift_remove("stream_id");
        }
        answer(200, &view)
    })
}

async fn wake_body(ctx: &mut Ctx) -> Result<Map<String, Value>, CoreError> {
    parse_body(ctx.raw_body(MAX_WAKE_JSON, "request body too large").await?)
}

fn field<'a>(body: &'a Map<String, Value>, name: &str) -> &'a Value {
    body.get(name).unwrap_or(&Value::Null)
}

pub fn listener(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "GET" {
            return answer(200, &app.wake.listener_state());
        }
        let body = wake_body(&mut ctx).await?;
        answer(200, &app.wake.acquire(text_field(&body, "client_id")?, text_field(&body, "stream_id")?)?)
    })
}

pub fn heartbeat(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = wake_body(&mut ctx).await?;
        answer(200, &app.wake.heartbeat(field(&body, "token"))?)
    })
}

pub fn release(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = wake_body(&mut ctx).await?;
        app.wake.release(field(&body, "token"))?;
        no_content()
    })
}

pub fn detect(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = wake_body(&mut ctx).await?;
        app.wake.detect(field(&body, "token"), field(&body, "phrase"), field(&body, "score"), field(&body, "at"))?;
        answer(202, &json!({"accepted": true}))
    })
}

pub fn acknowledge(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = wake_body(&mut ctx).await?;
        if let Some(token) = body.get("token") {
            app.wake.require_holder(token)?;
        }
        super::voice::acknowledge(&app).await
    })
}

pub fn playback(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "GET" {
            return answer(200, &app.wake.playback_state());
        }
        let body = wake_body(&mut ctx).await?;
        let Some(playing) = body.get("playing").and_then(Value::as_bool) else {
            return Err(CoreError::Invalid("playing must be a boolean".into()));
        };
        let client_id = text_field(&body, "client_id")?;
        answer(200, &app.wake.set_playback(client_id, text_field(&body, "stream_id")?, playing)?)
    })
}

pub fn presence(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let client = view_text(&body, "client", true)?.unwrap_or_default();
        if body.get("active") != Some(&Value::Bool(true)) {
            return Err(CoreError::Invalid("active must be true".into()));
        }
        app.push.record_presence(client);
        no_content()
    })
}

async fn blocking<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(job).await.map_err(super::fs::join)
}

pub fn push_vapid(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let push = app.push.clone();
        let key = blocking(move || push.public_key()).await??;
        answer(200, &json!({"publicKey": key}))
    })
}

pub fn push_subscriptions(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = Value::Object(ctx.body().await?);
        let push = app.push.clone();
        let adding = ctx.method == "POST";
        blocking(move || if adding { push.subscribe(&body) } else { push.unsubscribe(&body) })
            .await?
            .map_err(CoreError::Invalid)?;
        no_content()
    })
}

pub fn push_test(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { Ok(HttpResponse::json(200, &app.push.send_test().await?)) })
}
