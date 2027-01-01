//! General agents on disk (`GET /api/general/agents` and `GET /api/general/agents/{id}`). Read only for now.

use std::sync::Arc;

use nx_manager::general;
use nx_types::CoreError;

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

pub fn agents(_app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let home = nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?;
        let set = tokio::task::spawn_blocking(move || general::load(&home))
            .await
            .map_err(|error| CoreError::Internal(format!("general agents loader failed: {error}")))?;
        let agents: Vec<serde_json::Value> = set.agents.iter().map(|agent| agent.to_json(false)).collect();
        let problems: Vec<serde_json::Value> = set.problems.iter().map(|p| p.to_json()).collect();
        Ok(HttpResponse::json(
            200,
            &serde_json::json!({"agents": agents, "problems": problems, "toolboxes": general::toolboxes_json()}),
        ))
    })
}

pub fn agent(_app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let id = ctx.param("id").to_owned();
        let home = nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?;
        let wanted = id.clone();
        let set = tokio::task::spawn_blocking(move || general::load(&home))
            .await
            .map_err(|error| CoreError::Internal(format!("general agents loader failed: {error}")))?;
        match set.find(&wanted) {
            Some(agent) => Ok(HttpResponse::json(200, &agent.to_json(true))),
            None => Err(CoreError::NotFound(format!("unknown general agent {wanted:?}"))),
        }
    })
}
