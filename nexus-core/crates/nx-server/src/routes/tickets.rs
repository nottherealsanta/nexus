//! Ticket routes over `nx-services` (plans/102-tickets.md, docs/tickets.md).

use std::sync::Arc;

use nx_types::CoreError;
use serde_json::{Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn services(app: &App) -> Result<Arc<crate::services::ServerServices>, CoreError> {
    crate::services::of(&app.runtime).ok_or_else(|| CoreError::Internal("the services are not attached".into()))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, CoreError> + Send + 'static,
) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(f).await.map_err(super::fs::join)?
}

pub fn tickets(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        if ctx.method == "GET" {
            let raw = ctx.query_param("project").to_owned();
            let wanted = match raw.as_str() {
                "" => None,
                "global" => Some("global".to_owned()),
                id => {
                    app.runtime.project(id)?;
                    Some(id.to_owned())
                }
            };
            let service = server.tickets.clone();
            let rows = blocking(move || service.listing(wanted.as_deref())).await?;
            return Ok(HttpResponse::json(200, &json!({"tickets": rows})));
        }
        let body = ctx.body().await?;
        let service = server.tickets.clone();
        let detail = blocking(move || service.create(&Value::Object(body))).await?;
        Ok(HttpResponse::json(201, &detail))
    })
}

pub fn ticket_one(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        if ctx.method == "GET" {
            let service = server.tickets.clone();
            let ident = id.clone();
            let detail = blocking(move || service.detail(&ident)).await?;
            return Ok(HttpResponse::json(200, &detail));
        }
        if ctx.method == "DELETE" {
            let service = server.tickets.clone();
            let ident = id.clone();
            blocking(move || service.delete(&ident)).await?;
            return Ok(HttpResponse::json(200, &json!({"deleted": id})));
        }
        let body = ctx.body().await?;
        let value = Value::Object(body);
        let service = server.tickets.clone();
        let detail = blocking(move || service.patch(&id, &value)).await?;
        Ok(HttpResponse::json(200, &detail))
    })
}

pub fn ticket_comment(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let text = body
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Invalid("text is required".into()))?
            .to_owned();
        let service = server.tickets.clone();
        let detail = blocking(move || service.comment(&id, &text)).await?;
        Ok(HttpResponse::json(200, &detail))
    })
}

pub fn ticket_start(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let value = Value::Object(body);
        let outcome = server.tickets.start_ticket(&id, &value).await?;
        Ok(HttpResponse::json(200, &outcome))
    })
}

pub fn ticket_answer(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let value = Value::Object(body);
        let outcome = server.tickets.answer_ticket(&id, &value).await?;
        Ok(HttpResponse::json(200, &outcome))
    })
}

pub fn ticket_undo(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let revision = body
            .get("revision")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Invalid("revision is required".into()))?
            .to_owned();
        let service = server.tickets.clone();
        let detail = blocking(move || service.undo(&id, &revision)).await?;
        Ok(HttpResponse::json(200, &detail))
    })
}

pub fn ticket_file(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let server = services(&app)?;
        let id = ctx.param("id").to_owned();
        let name = ctx.param("name").to_owned();
        let service = server.tickets.clone();
        let (bytes, mime) = blocking(move || service.picture(&id, &name)).await?;
        let headers = vec![
            ("x-content-type-options", "nosniff".to_owned()),
            ("cache-control", "private, max-age=60".to_owned()),
            ("content-security-policy", "sandbox".to_owned()),
        ];
        Ok(HttpResponse::response(200, bytes, Some(mime), headers))
    })
}
