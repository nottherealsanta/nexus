//! Background bash jobs and kernels (`server.py`: `/api/bash`, `/api/kernel`). The running state lives
//! in `nx-tools`; these routes list, read and stop it.

use std::sync::Arc;

use nx_types::{CoreError, EventSink, Publish};
use serde_json::{Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

pub fn bash_jobs(app: Arc<App>, _ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let jobs: Vec<Value> = app.runtime.jobs.list(None).iter().map(|job| job.json(false)).collect();
        Ok(HttpResponse::json(200, &Value::Array(jobs)))
    })
}

pub fn bash_job(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let job_id = ctx.param("id").to_owned();
        if !app.runtime.jobs.list(None).iter().any(|job| job.id == job_id) {
            return Err(CoreError::NotFound(format!("no bash job {job_id}")));
        }
        if ctx.method == "DELETE" {
            app.runtime.jobs.kill(&job_id, None, true).await.map_err(CoreError::from)?;
            return Ok(HttpResponse::empty(204));
        }
        let job = app.runtime.jobs.get(&job_id, None).map_err(CoreError::from)?;
        Ok(HttpResponse::json(200, &job.json(true)))
    })
}

pub fn kernels(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let summary = matches!(ctx.query_param("summary").to_ascii_lowercase().as_str(), "1" | "true" | "yes");
        let items: Vec<Value> = app.runtime.kernels.list().iter().map(|kernel| kernel.json(summary)).collect();
        Ok(HttpResponse::json(200, &Value::Array(items)))
    })
}

pub fn kernel(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let kernel_id = ctx.param("id").to_owned();
        if !app.runtime.kernels.list().iter().any(|kernel| kernel.id == kernel_id) {
            return Err(CoreError::NotFound(format!("no kernel {kernel_id}")));
        }
        if ctx.method == "DELETE" {
            app.runtime.kernels.delete(&kernel_id).await.map_err(|error| CoreError::Busy(error.to_string()))?;
            app.runtime.bus.publish("kernel.deleted", json!({"id": kernel_id}), Publish::default())?;
            return Ok(HttpResponse::empty(204));
        }
        let kernel = app.runtime.kernels.get(&kernel_id).map_err(CoreError::from)?;
        Ok(HttpResponse::json(200, &kernel.json(false)))
    })
}
