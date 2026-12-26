//! `/api/info` and `/inspector` (`server.py`).

use std::sync::Arc;

use nx_types::CoreError;
use serde_json::{Map, Value, json};

use crate::app::{API_VERSION_MAJOR, API_VERSION_MINOR, App, BoxFuture, Ctx, VERSION};
use crate::http::HttpResponse;
use crate::idempotency::IDEMPOTENCY_MAX;
use nx_store::eventlog::format_cursor;

pub const INSPECTOR_HTML: &str = include_str!("../../../../nexus/inspector/index.html");
pub const INSPECTOR_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:";

/// `Route("/inspector", inspector)`: the static page, no token needed, no route wrapper.
pub fn inspector(_app: Arc<App>, _ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        Ok(HttpResponse::html(
            INSPECTOR_HTML.to_owned(),
            vec![
                ("content-security-policy", INSPECTOR_CSP.to_owned()),
                ("cache-control", "no-store".to_owned()),
                ("referrer-policy", "no-referrer".to_owned()),
            ],
        ))
    })
}

pub fn info(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let generation = app.runtime.store.log_generation().to_owned();
        let code = app.code.clone();
        let disk_fn = app.code_on_disk.clone();
        let disk = tokio::task::spawn_blocking(move || disk_fn())
            .await
            .map_err(|error| CoreError::Internal(error.to_string()))?;
        let store = app.runtime.store.clone();
        let (head, floor) = store.r(|db| Ok((db.log_head()?, db.log_floor()?))).await.map_err(CoreError::from)?;
        let retention = app.runtime.retention.clone();
        let retention_status = tokio::task::spawn_blocking(move || retention.metrics())
            .await
            .map_err(|error| CoreError::Internal(error.to_string()))?
            .map_err(CoreError::from)?;
        let folders = matches!(ctx.query_param("disk_folders").to_ascii_lowercase().as_str(), "1" | "true" | "yes");
        let home = nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?;
        let disk_status = nx_files::diskspace::status(folders).await;
        let policy = app.runtime.retry_policy;
        let mut out = Map::new();
        out.insert("name".into(), json!("nexus"));
        out.insert("version".into(), json!(VERSION));
        out.insert("api_version".into(), json!({"major": API_VERSION_MAJOR, "minor": API_VERSION_MINOR}));
        out.insert("code".into(), json!(code));
        out.insert("code_disk".into(), json!(disk));
        out.insert("stale".into(), json!(disk != code));
        out.insert("pid".into(), json!(std::process::id()));
        out.insert("home".into(), json!(home.to_string_lossy()));
        out.insert("url".into(), json!(app.url));
        out.insert("disk".into(), disk_status);
        let mut log = Map::new();
        log.insert("generation".into(), json!(generation));
        log.insert("head".into(), json!(head));
        log.insert("head_cursor".into(), json!(format_cursor(&generation, head)));
        log.insert("floor".into(), json!(floor));
        log.insert("floor_cursor".into(), json!(format_cursor(&generation, floor)));
        out.insert("log".into(), Value::Object(log));
        out.insert("retention".into(), retention_json(app.runtime.retention.settings.to_json()));
        out.insert("retention_status".into(), retention_status);
        out.insert(
            "retry".into(),
            json!({
                "max_attempts": policy.max_attempts,
                "base_delay": policy.base_delay,
                "max_wait": policy.max_wait,
                "max_elapsed": policy.max_elapsed,
            }),
        );
        out.insert(
            "idempotency".into(),
            json!({"header": "Idempotency-Key", "max_length": IDEMPOTENCY_MAX,
                   "lifetime_seconds": app.runtime.mutation_lifetime}),
        );
        Ok(HttpResponse::json(200, &Value::Object(out)))
    })
}

/// `Settings.from_env` yields floats, except that a value clamped to its floor of 0 stays the integer
/// `0` (`wire_debug_seconds` by default).
fn retention_json(mut settings: Value) -> Value {
    for value in settings.as_object_mut().into_iter().flat_map(|map| map.values_mut()) {
        if value.as_f64() == Some(0.0) {
            *value = 0.into();
        }
    }
    settings
}
