//! Channel chat routes: `POST/GET /api/channel/message` and `GET /api/channel/chats`.

use std::sync::Arc;

use nx_types::CoreError;
use serde_json::Value;

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn ok_no_store(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json_with(200, value, vec![("cache-control", "no-store".to_owned())]))
}

fn channel(app: &App) -> Result<Arc<nx_manager::channel::ChannelService>, CoreError> {
    crate::services::of(&app.runtime)
        .map(|services| services.channel.clone())
        .ok_or_else(|| CoreError::Internal("the channel service is not available".into()))
}

pub fn message(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "POST" {
            let body = ctx.body().await?;
            let result = channel(&app)?.send_message(&Value::Object(body)).await?;
            return Ok(HttpResponse::json(202, &result));
        }
        let origin = ctx.query_param("origin");
        if origin != "whatsapp" {
            return Err(CoreError::Invalid("origin must be 'whatsapp'".into()));
        }
        let chat_id = ctx.query_param("chat_id");
        let chat_len = chat_id.chars().count();
        if !(1..=200).contains(&chat_len) {
            return Err(CoreError::Invalid("chat_id must be a string of 1-200 characters".into()));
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
        let Some(result) = channel(&app)?.message_status(chat_id, message_id, wait).await else {
            return Err(CoreError::NotFound("no message with that id".into()));
        };
        ok_no_store(&result)
    })
}

pub fn chats(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.query_param("origin") != "whatsapp" {
            return Err(CoreError::Invalid("origin must be 'whatsapp'".into()));
        }
        ok_no_store(&channel(&app)?.chats())
    })
}

fn outbox_service(app: &App) -> Result<Arc<nx_manager::outbox::OutboxService>, CoreError> {
    crate::services::of(&app.runtime)
        .map(|services| services.outbox.clone())
        .ok_or_else(|| CoreError::Internal("the outbox service is not available".into()))
}

/// `GET /api/channel/outbox`: waiting messages for the bridge, oldest first (at most 20), optionally waiting
/// up to `wait` seconds for one to appear.
pub fn outbox(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.query_param("origin") != "whatsapp" {
            return Err(CoreError::Invalid("origin must be 'whatsapp'".into()));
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
        let messages = outbox_service(&app)?.wait_messages("whatsapp", wait).await?;
        let items: Vec<Value> = messages.iter().map(|message| message.api_json()).collect();
        ok_no_store(&serde_json::json!({"messages": items}))
    })
}

/// `POST /api/channel/outbox/{id}`: the bridge reports one message sent or failed. Idempotent.
pub fn outbox_report(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let id = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let message = outbox_service(&app)?.report(&id, &Value::Object(body))?;
        Ok(HttpResponse::json(200, &message.report_json()))
    })
}
