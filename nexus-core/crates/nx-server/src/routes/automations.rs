//! Attention, automations and scheduled sends (`server.py`), over `nx-services`.

use std::sync::Arc;

use nx_types::{CoreError, EventSink, Publish};
use serde_json::{Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;
use crate::services::ServerServices;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn services(app: &App) -> Result<Arc<ServerServices>, CoreError> {
    crate::services::of(&app.runtime).ok_or_else(|| CoreError::Internal("the services are not attached".into()))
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

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, CoreError> + Send + 'static) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(f).await.map_err(super::fs::join)?
}

// -- attention ---------------------------------------------------------------------------------

pub fn attention_list(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let rows = server.attention.listing().await?;
        Ok(HttpResponse::json(200, &Value::Array(rows)))
    })
}

pub fn attention_seen(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let body = ctx.body().await?;
        let ids: Option<Vec<String>> = match body.get("ids") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| CoreError::Invalid("ids must be a list of session ids".into()))
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            Some(_) => return Err(CoreError::Invalid("ids must be a list of session ids".into())),
        };
        let marked = server.attention.unseen_ids(ids.as_deref());
        server.attention.seen(&marked);
        for sid in &marked {
            app.runtime
                .bus
                .publish(
                    "session.seen",
                    json!({"session": sid, "root": sid}),
                    Publish::session(sid.clone()).live(),
                )?;
        }
        server.attention.settle().await;
        Ok(HttpResponse::json(200, &json!({"seen": marked})))
    })
}

// -- automations -------------------------------------------------------------------------------

pub fn automations(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        if ctx.method == "GET" {
            let project_id = ctx.query_param("project").to_owned();
            if !project_id.is_empty() {
                app.runtime.project(&project_id)?;
            }
            let service = server.automations.clone();
            let wanted = (!project_id.is_empty()).then_some(project_id);
            let rows = blocking(move || service.listing(wanted.as_deref())).await?;
            return Ok(HttpResponse::json(200, &json!({"automations": rows})));
        }
        let body = ctx.body().await?;
        let scope = body
            .get("scope")
            .filter(|value| truthy(Some(value)))
            .and_then(Value::as_str)
            .unwrap_or("project")
            .to_owned();
        let name = body.get("name").cloned().unwrap_or(Value::Null);
        let content = body.get("content").cloned().unwrap_or(Value::Null);
        let project = if scope == "project" { body.get("project").and_then(Value::as_str).map(str::to_owned) } else { None };
        let service = server.automations.clone();
        let detail =
            blocking(move || service.write(&scope, &name, &content, project.as_deref(), true)).await?;
        Ok(HttpResponse::json(201, &detail))
    })
}

pub fn automation_one(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        if ctx.method == "GET" {
            let service = server.automations.clone();
            let ident = id.clone();
            let detail = blocking(move || service.detail(&ident)).await?;
            return Ok(HttpResponse::json(200, &detail));
        }
        if ctx.method == "DELETE" {
            let service = server.automations.clone();
            let ident = id.clone();
            blocking(move || service.delete(&ident)).await?;
            return Ok(HttpResponse::json(200, &json!({"deleted": id})));
        }
        let body = ctx.body().await?;
        let service = server.automations.clone();
        let ident = id.clone();
        let current = blocking(move || service.detail(&ident)).await?;
        let scope = current.get("scope").and_then(Value::as_str).unwrap_or("project").to_owned();
        let name = current.get("name").cloned().unwrap_or(Value::Null);
        let project_id = current.get("project_id").and_then(Value::as_str).map(str::to_owned);
        let content = body.get("content").cloned().unwrap_or(Value::Null);
        let service = server.automations.clone();
        let detail = blocking(move || {
            service.write(&scope, &name, &content, project_id.as_deref(), false)
        })
        .await?;
        Ok(HttpResponse::json(200, &detail))
    })
}

pub fn automation_action(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let action = ctx.path.rsplit('/').next().unwrap_or("").to_owned();
        if action == "run" {
            let firing = server.automations.run_now(&id).await?;
            return Ok(HttpResponse::json(200, &firing));
        }
        let paused = action == "pause";
        let service = server.automations.clone();
        let ident = id.clone();
        let detail = blocking(move || service.set_paused(&ident, paused)).await?;
        Ok(HttpResponse::json(200, &detail))
    })
}

// -- scheduled sends ---------------------------------------------------------------------------

fn include_finished(ctx: &Ctx) -> bool {
    matches!(ctx.query_param("all"), "1" | "true" | "yes")
}

pub fn scheduled_sends(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        if ctx.method == "GET" {
            let include = include_finished(&ctx);
            let service = server.scheduled_sends.clone();
            let rows = blocking(move || service.listing(include)).await?;
            return Ok(HttpResponse::json(200, &json!({"scheduled_sends": rows})));
        }
        let body = ctx.body().await?;
        let value = Value::Object(body);
        let service = server.scheduled_sends.clone();
        let record = blocking(move || service.create(&value)).await?;
        Ok(HttpResponse::json(201, &json!({"scheduled_send": record})))
    })
}

pub fn scheduled_send_one(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let service = server.scheduled_sends.clone();
        let record = blocking(move || service.cancel(&id)).await?;
        Ok(HttpResponse::json(200, &json!({"scheduled_send": record})))
    })
}

pub fn scheduled_send_now(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let record = server.scheduled_sends.send_now(&id).await?;
        Ok(HttpResponse::json(200, &json!({"scheduled_send": record})))
    })
}

