//! The language servers' routes (`server.py` 1788-1822).

use std::sync::Arc;

use nx_types::CoreError;
use serde_json::{Map, Value, json};

use super::config::{config_error, config_file};
use super::publish;
use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

async fn payload(app: &App) -> Map<String, Value> {
    let manager = app.runtime.lsp();
    // `status` reports a settings error in its row.
    let enabled = manager.table().await.is_ok_and(|table| table.enabled);
    let mut out = Map::new();
    out.insert("enabled".into(), enabled.into());
    out.insert("servers".into(), manager.status().await.into());
    out
}

async fn known_language(ctx: &Ctx) -> Result<String, CoreError> {
    let language = ctx.param("language").to_owned();
    let file = config_file()?;
    let table = tokio::task::spawn_blocking(move || nx_lsp::load_table(&file))
        .await
        .map_err(|error| CoreError::Internal(error.to_string()))?
        .map_err(CoreError::Invalid)?;
    match table.spec(&language) {
        Some(_) => Ok(language),
        None => Err(CoreError::NotFound(format!("no language server {language}"))),
    }
}

pub fn status(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { Ok(HttpResponse::json(200, &Value::Object(payload(&app).await))) })
}

pub fn set(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let language = known_language(&ctx).await?;
        let Some(enabled) = ctx.body().await?.get("enabled").and_then(Value::as_bool) else {
            return Err(CoreError::Invalid("enabled must be a boolean".into()));
        };
        {
            let _guard = app.config_lock.lock().await;
            let result = config_file()?.set_lsp_server_enabled(&language, enabled).map_err(config_error)?;
            app.note_config_revision(&result["revision"]);
            publish(&app, "config.changed", json!({"revision": result["revision"]}))?;
            app.pwa.apply(crate::pwa_enabled()).await;
        }
        app.runtime.reconcile_lsp().await;
        Ok(HttpResponse::json(200, &Value::Object(payload(&app).await)))
    })
}

pub fn stop(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let language = known_language(&ctx).await?;
        let mut out = Map::new();
        out.insert("stopped".into(), app.runtime.lsp().stop(Some(&language), None).await.into());
        out.extend(payload(&app).await);
        Ok(HttpResponse::json(200, &Value::Object(out)))
    })
}
