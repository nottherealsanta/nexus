//! Local services (`server.py`): the search service, the service list and request timings (`perf.py`).

use std::sync::Arc;

use nx_types::CoreError;
use serde_json::{Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn start_failed(message: &str) -> HttpResponse {
    HttpResponse::json(422, &json!({"error": message, "code": "search_start_failed"}))
}

pub fn search_status(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let url = crate::search_url();
        Ok(HttpResponse::json(200, &app.search.status(&url).await))
    })
}

pub fn search_start(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        match app.search.start().await {
            Ok(found) => Ok(HttpResponse::json(200, &found)),
            Err(message) => Ok(start_failed(&message)),
        }
    })
}

pub fn services(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let mut found = app.search.services().await;
        let mut ripgrep = json!({"id": "ripgrep", "label": "ripgrep"});
        let status =
            tokio::task::spawn_blocking(nx_base::executables::ripgrep_status).await.map_err(super::fs::join)?;
        if let (Some(row), Value::Object(status)) = (ripgrep.as_object_mut(), status) {
            row.extend(status);
        }
        if let Some(rows) = found["services"].as_array_mut() {
            rows.push(app.pwa.service_row());
            rows.push(ripgrep);
        }
        Ok(HttpResponse::json(200, &found))
    })
}

pub fn service_start(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let id = ctx.param("id");
        if id != "search" {
            return Err(CoreError::NotFound(format!("no service {id}")));
        }
        let mut found = match app.search.start_async().await {
            Ok(found) => found,
            Err(message) => return Ok(start_failed(&message)),
        };
        let row = app.search.service_row(Some(found.clone())).await;
        if let (Some(found), Value::Object(row)) = (found.as_object_mut(), row) {
            found.extend(row);
        }
        Ok(HttpResponse::json(202, &found))
    })
}

pub fn perf(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { Ok(HttpResponse::json(200, &app.perf_report())) })
}
