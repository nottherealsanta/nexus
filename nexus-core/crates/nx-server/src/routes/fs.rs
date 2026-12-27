//! Host-scoped file routes and recent files (`fs_api.py`). `nx-files` owns the blocking work and the
//! trusted-local helper bodies; this module is the HTTP shape.

use std::path::PathBuf;
use std::sync::Arc;

use nx_files::FileError;
use nx_files::fs_api::{self, RecentError};
use nx_files::{files, recent_files};
use nx_types::{CoreError, EventSink, Publish};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, response, stream_response};
use crate::local;

pub(super) fn join(error: tokio::task::JoinError) -> CoreError {
    CoreError::Internal(error.to_string())
}

/// `fs_api._fs_error` / `_not_text` for a handler that catches `FsError`.
pub(super) fn file_error(error: FileError) -> Result<HttpResponse, CoreError> {
    match error {
        FileError::Value(message) => Err(CoreError::Invalid(message)),
        FileError::Stale { message, revision } => Err(CoreError::Conflict {
            message,
            code: Some("stale_file".into()),
            payload: json!({"current_revision": revision}).as_object().cloned(),
        }),
        other => Ok(HttpResponse::json(other.status(), &other.body())),
    }
}

async fn projects_snapshot(app: &App) -> Result<Vec<(String, PathBuf)>, CoreError> {
    let store = app.runtime.store.clone();
    let projects = store.r(|db| db.projects(false)).await.map_err(CoreError::from)?;
    Ok(projects.into_iter().map(|project| (project.id, PathBuf::from(project.path))).collect())
}

/// `fs_api._project_for`: the deepest known project root or worktree containing `resolved`.
async fn project_for(app: &App, resolved: &str) -> Result<Option<Value>, CoreError> {
    let roots = projects_snapshot(app).await?;
    let resolved = resolved.to_owned();
    tokio::task::spawn_blocking(move || fs_api::project_for(&roots, &resolved)).await.map_err(join)
}

async fn publish_files_changed(app: &App, event: Value) -> Result<(), CoreError> {
    app.runtime.bus.publish("files.changed", event, Publish::default())?;
    Ok(())
}

pub fn fs_stat(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        if !ctx.is_local(&app.url) {
            return Ok(local::forbidden());
        }
        let path = ctx.query_param("path").to_owned();
        let started = tokio::task::spawn_blocking(move || files::stat_any(&path)).await.map_err(join)?;
        let mut data = match started {
            Ok(data) => data,
            Err(error) => return file_error(error),
        };
        let resolved = data.get("path").and_then(Value::as_str).unwrap_or("").to_owned();
        let project = project_for(&app, &resolved).await?;
        if let Some(map) = data.as_object_mut() {
            map.insert("project".into(), project.unwrap_or(Value::Null));
        }
        Ok(HttpResponse::json(200, &data))
    })
}

pub fn fs_list(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        if !ctx.is_local(&app.url) {
            return Ok(local::forbidden());
        }
        let path = ctx.query_param("path").to_owned();
        let started = tokio::task::spawn_blocking(move || files::list_any(&path)).await.map_err(join)?;
        match started {
            Ok(data) => Ok(HttpResponse::json(200, &data)),
            Err(error) => file_error(error),
        }
    })
}

pub fn fs_file(app: Arc<App>, mut ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        if !ctx.is_local(&app.url) {
            return Ok(local::forbidden());
        }
        if ctx.method == "PUT" {
            let data = ctx.body().await?;
            let path = data.get("path").and_then(Value::as_str).map(str::to_owned);
            let content = data.get("content").and_then(Value::as_str).map(str::to_owned);
            let revision = data.get("revision").and_then(Value::as_str).filter(|r| !r.is_empty()).map(str::to_owned);
            let (Some(path), Some(content), Some(revision)) = (path, content, revision) else {
                return Err(CoreError::Invalid(
                    "path, content and revision (a read's revision, or \"new\") are required".into(),
                ));
            };
            let guard = app.runtime.file_lock.lock().await;
            let path_for_write = path.clone();
            let written = tokio::task::spawn_blocking(move || files::write_any(&path_for_write, &content, &revision))
                .await
                .map_err(join)?;
            drop(guard);
            let done = match written {
                Ok(done) => done,
                Err(FileError::Stale { message, revision }) => {
                    let resolved = files::requested_path(&path)
                        .map(|(_, resolved)| resolved.to_string_lossy().into_owned())
                        .unwrap_or_else(|_| path.clone());
                    let mut payload = Map::new();
                    payload.insert("path".into(), json!(resolved));
                    payload.insert("current_revision".into(), json!(revision));
                    return Err(CoreError::Conflict {
                        message,
                        code: Some("stale_file".into()),
                        payload: Some(payload),
                    });
                }
                Err(error) => return file_error(error),
            };
            let projects = projects_snapshot(&app).await?;
            let done_for_events = done.clone();
            // `_project_for` then invalidate_index and publish `saved_event`.
            let (done, event) = tokio::task::spawn_blocking(move || {
                let event = fs_api::saved_event(&projects, &done_for_events);
                (done_for_events, event)
            })
            .await
            .map_err(join)?;
            if let Some(event) = event {
                publish_files_changed(&app, event).await?;
            }
            return Ok(HttpResponse::json(200, &done));
        }
        let path = ctx.query_param("path").to_owned();
        let started = tokio::task::spawn_blocking(move || files::read_any(&path)).await.map_err(join)?;
        match started {
            Ok(data) => Ok(HttpResponse::json(200, &data)),
            Err(error) => file_error(error),
        }
    })
}

pub fn fs_raw(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        if !ctx.is_local(&app.url) {
            return Ok(local::forbidden());
        }
        let path = ctx.query_param("path").to_owned();
        let opened = tokio::task::spawn_blocking(move || files::open_any_raw(&path)).await.map_err(join)?;
        let (file, size, mtime, resolved, _requested) = match opened {
            Ok(opened) => opened,
            Err(error) => return file_error(error),
        };
        let range = ctx.header("range").unwrap_or("").to_owned();
        let plan = fs_api::raw_plan(&resolved, size, mtime, &range);
        if plan.status == 416 {
            return Ok(response(416, Vec::new(), None, plan.headers));
        }
        send_file(file, plan).await
    })
}

/// Stream the planned byte range of an open file.
pub(super) async fn send_file(file: std::fs::File, plan: fs_api::RawPlan) -> Result<HttpResponse, CoreError> {
    if plan.length == 0 {
        return Ok(response(plan.status, Vec::new(), Some(&plan.content_type), plan.headers));
    }
    let mut file = tokio::fs::File::from_std(file);
    file.seek(std::io::SeekFrom::Start(plan.start)).await.map_err(|error| CoreError::Internal(error.to_string()))?;
    let stream = futures::stream::unfold((file, plan.length), |(mut file, remaining)| async move {
        if remaining == 0 {
            return None;
        }
        let mut buffer = vec![0u8; (65536u64).min(remaining) as usize];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                let left = remaining.saturating_sub(read as u64);
                Some((Ok(bytes::Bytes::from(buffer)), (file, left)))
            }
            Err(error) => Some((Err(error), (file, 0))),
        }
    });
    Ok(stream_response(plan.status, Box::pin(stream), Some(&plan.content_type), plan.headers))
}

pub fn fs_open(app: Arc<App>, mut ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        if !ctx.is_local(&app.url) {
            return Ok(local::forbidden());
        }
        let data = ctx.body().await?;
        let path = data.get("path").and_then(Value::as_str).map(str::to_owned);
        let action = data.get("action").and_then(Value::as_str).map(str::to_owned);
        let (Some(path), Some(action)) = (path, action.filter(|a| a == "open" || a == "reveal")) else {
            return Err(CoreError::Invalid("path and action (\"open\" or \"reveal\") are required".into()));
        };
        let key = if action == "reveal" { "revealed" } else { "opened" };
        let opened = tokio::task::spawn_blocking(move || files::system_open_any(&path, &action)).await.map_err(join)?;
        let (resolved, requested) = match opened {
            Ok(opened) => opened,
            Err(error) => return file_error(error),
        };
        let mut out = Map::new();
        out.insert(key.into(), json!(resolved));
        out.insert("path".into(), json!(resolved));
        out.insert("requested".into(), json!(requested));
        Ok(HttpResponse::json(200, &Value::Object(out)))
    })
}

pub fn fs_mutate(app: Arc<App>, mut ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        if !ctx.is_local(&app.url) {
            return Ok(local::forbidden());
        }
        let data = ctx.body().await?;
        let action = data.get("action").and_then(Value::as_str).map(str::to_owned);
        let path = data.get("path").and_then(Value::as_str).map(str::to_owned);
        let (Some(action), Some(path)) = (action, path) else {
            return Err(CoreError::Invalid("action and path must be strings".into()));
        };
        let destination = match data.get("to") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => return Err(CoreError::Invalid("to must be a string".into())),
        };
        let projects = projects_snapshot(&app).await?;
        let protected = fs_api::protected_roots(&projects);
        let guard = app.runtime.file_lock.lock().await;
        let (action_for_call, path_for_call) = (action.clone(), path.clone());
        let outcome = tokio::task::spawn_blocking(move || -> Result<(Value, Vec<Value>), FileError> {
            let done = files::mutate_any(&action_for_call, &path_for_call, destination.as_deref(), &protected)?;
            let events = fs_api::mutation_events(&projects, &action_for_call, &done);
            Ok((done, events))
        })
        .await
        .map_err(join)?;
        drop(guard);
        let (done, events) = match outcome {
            Ok(outcome) => outcome,
            Err(error) => return file_error(error),
        };
        for event in events {
            publish_files_changed(&app, event).await?;
        }
        Ok(HttpResponse::json(200, &done))
    })
}

pub fn recent_get(app: Arc<App>, ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let include_absolute = ctx.is_local(&app.url);
        let entries =
            tokio::task::spawn_blocking(move || recent_files::list_entries(include_absolute)).await.map_err(join)?;
        match entries {
            Ok(entries) => Ok(HttpResponse::json(200, &json!({"files": entries}))),
            Err(error) => file_error(error),
        }
    })
}

pub fn recent_post(app: Arc<App>, mut ctx: Ctx) -> BoxFuture<Result<HttpResponse, CoreError>> {
    Box::pin(async move {
        let data = Value::Object(ctx.body().await?);
        let trusted = ctx.is_local(&app.url);
        let store = app.runtime.store.clone();
        tokio::task::spawn_blocking(move || -> Result<HttpResponse, CoreError> {
            let mut missing: Option<String> = None;
            let entry = fs_api::recent_entry(&data, trusted, |id| match store.peek(|db| db.project(id)) {
                Ok(Some(project)) => Ok((project.id, PathBuf::from(project.path))),
                Ok(None) => {
                    missing = Some(id.to_owned());
                    Err(FileError::value("no project"))
                }
                Err(error) => Err(FileError::value(error.to_string())),
            });
            let entry = match entry {
                Ok(entry) => entry,
                Err(RecentError::Forbidden) => return Ok(local::forbidden()),
                Err(RecentError::File(error)) => {
                    if let Some(id) = missing {
                        return Err(CoreError::NotFound(format!("no project {id}")));
                    }
                    return file_error(error);
                }
            };
            let entries = match recent_files::add(entry) {
                Ok(entries) => entries,
                Err(error) => return file_error(error),
            };
            Ok(HttpResponse::json(200, &json!({"files": entries})))
        })
        .await
        .map_err(join)?
    })
}
