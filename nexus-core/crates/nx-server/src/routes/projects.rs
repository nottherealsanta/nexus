//! Projects and their checkouts (`server.py`: `/api/project*` and a session's Git and worktrees).
//! `nx-files` owns the work; here are the lookups, request checks, locks and events.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nx_files::content_search::{self, Options};
use nx_files::{
    FileError, files, folder_picker, fs_api, git_history, git_ops, git_patch, search, worktree_merge, worktrees,
};
use nx_store::retention::RetentionHost;
use nx_types::{CoreError, EventSink, Project, Publish, Session, resolve_path};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::app::{App, BoxFuture, Ctx};
use crate::http::{HttpResponse, response};
use crate::local;

use super::fs::{file_error, join, send_file};

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn ok(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json(200, value))
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

pub(crate) fn project(app: &App, id: &str) -> Result<Project, CoreError> {
    app.runtime
        .store
        .peek(|db| db.project(id))
        .map_err(CoreError::from)?
        .ok_or_else(|| CoreError::NotFound(format!("no project {id}")))
}

pub(crate) fn session(app: &App, id: &str) -> Result<Session, CoreError> {
    app.runtime
        .store
        .peek(|db| db.session(id))
        .map_err(CoreError::from)?
        .ok_or_else(|| CoreError::NotFound(format!("no session {id}")))
}

/// The checkout a file route works in: the project's own, or one of its sessions' directories.
fn file_root(app: &App, ctx: &Ctx, session_id: Option<&str>) -> Result<PathBuf, CoreError> {
    let project = project(app, ctx.param("id"))?;
    let session_id = session_id.unwrap_or_else(|| ctx.query_param("session"));
    if session_id.is_empty() {
        return Ok(PathBuf::from(project.path));
    }
    let session = session(app, session_id)?;
    if session.project_id != project.id {
        return Err(invalid("session does not belong to project"));
    }
    Ok(PathBuf::from(session.directory))
}

/// `except ValueError: raise (_missing(exc) or exc)`: a path that does not exist is a 404.
fn path_error(error: FileError) -> CoreError {
    match error {
        FileError::Value(message) | FileError::Fs { message, .. } => {
            if message.starts_with("[Errno 2]") {
                CoreError::NotFound(message)
            } else {
                CoreError::Invalid(message)
            }
        }
        other => other.into(),
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(f).await.map_err(join)
}

/// `int(text)`.
fn py_int(text: &str) -> Option<i64> {
    let text = nx_base::compat::py_strip(text);
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    text.replace('_', "").parse().ok()
}

pub(crate) fn publish(app: &App, kind: &str, data: Value) -> Result<(), CoreError> {
    worktrees::invalidate_event(kind, &data);
    app.runtime.bus.publish(kind, data, Publish::default())?;
    Ok(())
}

// -- projects ----------------------------------------------------------------------------------

pub(crate) fn project_json(p: &Project) -> Value {
    json!({"id": p.id, "path": p.path, "name": p.name, "created": p.created, "updated": p.updated,
           "revision": p.revision, "position": p.position, "status": p.status})
}

pub fn projects(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move {
        let projects = app.runtime.store.r(|db| db.projects(false)).await.map_err(CoreError::from)?;
        ok(&Value::Array(projects.iter().map(project_json).collect()))
    })
}

pub fn project_one(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let pid = ctx.param("id").to_owned();
        if ctx.method == "PATCH" {
            let body = ctx.body().await?;
            let field = |key: &str| match body.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(invalid(format!("{key} must be a string"))),
            };
            let name = field("name")?;
            let status = field("status")?;
            if name.is_none() && status.is_none() {
                return Err(invalid("PATCH needs a name or a status"));
            }
            let expected = crate::idempotency::expected_revision(ctx.header("if-match"), body.get("expected_revision"))
                .map_err(CoreError::Invalid)?;
            let updated = app.runtime.update_project(&pid, name.as_deref(), status.as_deref(), expected)?;
            return ok(&project_json(&updated));
        }
        if ctx.method == "DELETE" {
            app.runtime.delete_project(&pid).await?;
            return Ok(HttpResponse::empty(204));
        }
        ok(&project_json(&project(&app, &pid)?))
    })
}

pub fn project_move(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let pid = ctx.param("id").to_owned();
        let body = ctx.body().await?;
        let has_before = body.contains_key("before");
        let has_after = body.contains_key("after");
        if has_before == has_after {
            return Err(invalid("give exactly one of before or after (null means an end)"));
        }
        let neighbour = |key: &str| -> Result<Option<String>, CoreError> {
            match body.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(invalid("before and after must be project ids or null")),
            }
        };
        let before = neighbour("before")?;
        let after = neighbour("after")?;
        let projects = app.runtime.move_project(&pid, before.as_deref(), after.as_deref(), has_before)?;
        ok(&json!({"projects": projects.iter().map(project_json).collect::<Vec<_>>() }))
    })
}

pub fn project_remove(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let pid = ctx.param("id").to_owned();
        let sessions = app.runtime.remove_project(&pid)?;
        ok(&json!({"id": pid, "removed": true, "sessions_kept": sessions.len()}))
    })
}

pub fn project_integrate(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.header("idempotency-key").is_none() {
            return Err(invalid("Idempotency-Key is required to integrate a worktree"));
        }
        let body = ctx.body().await?;
        let project = project(&app, ctx.param("id"))?;
        let required = |key: &str| -> Result<String, CoreError> {
            match body.get(key) {
                Some(Value::String(text)) => Ok(text.clone()),
                _ => Err(invalid(format!("{key} must be a string"))),
            }
        };
        let worktree = required("worktree")?;
        let expected_head = required("expected_head")?;
        let mode = required("mode")?;
        let optional = |key: &str| -> Result<Option<String>, CoreError> {
            match body.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(invalid(format!("{key} must be a string"))),
            }
        };
        let base = optional("base")?;
        let message = optional("message")?;
        let confirmed = match body.get("confirmed_live") {
            None => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("confirmed_live must be an array of session IDs"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(invalid("confirmed_live must be an array of session IDs")),
        };
        let remove = match body.get("remove") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid("remove must be true or false")),
        };
        let result = app
            .runtime
            .integrate_worktree(
                &project.id,
                &worktree,
                &expected_head,
                &mode,
                base.as_deref(),
                message.as_deref(),
                remove,
                &confirmed,
            )
            .await?;
        ok(&result)
    })
}

pub fn pick(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let directory = match body.get("directory") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => return Err(invalid("directory must be a string")),
        };
        let Ok(_open) = app.picker_lock.try_lock() else {
            return Ok(HttpResponse::error(409, "A folder picker is already open"));
        };
        match folder_picker::pick(directory.as_deref()).await {
            Ok(path) => ok(&json!({"path": path})),
            Err(error) => Ok(HttpResponse::error(501, &error.to_string())),
        }
    })
}

// -- Git ----------------------------------------------------------------------------------------

/// The project and `?worktree=`, or the project's default checkout.
async fn checkout(app: &App, ctx: &Ctx) -> Result<(PathBuf, PathBuf), CoreError> {
    let root = PathBuf::from(project(app, ctx.param("id"))?.path);
    let target = match ctx.query_param("worktree") {
        "" => git_ops::default_worktree(&root).await?,
        given => PathBuf::from(given),
    };
    Ok((root, target))
}

fn query_value(ctx: &Ctx, name: &str) -> Value {
    ctx.query.get(name).map_or(Value::Null, Value::from)
}

pub fn git_status(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        ok(&git_ops::status(&project, &target).await?)
    })
}

pub fn git_diff(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        ok(&git_ops::diff(&project, &target, &ctx.query_param("path").into()).await?)
    })
}

pub fn git_file(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        let reference: Value = ctx.query.get("ref").unwrap_or("HEAD").into();
        ok(&git_ops::file(&project, &target, &ctx.query_param("path").into(), &reference).await?)
    })
}

/// `runtime.git_live_sessions`: the sessions in a checkout, split into working and idle. A turn covers
/// its approvals, so `busy_sessions` (turns and open questions) and live jobs are all the work.
async fn live_sessions(app: &App, root: &Path) -> Result<Value, CoreError> {
    let sessions =
        app.runtime.store.r(|db| db.sessions(None, "exclude", Some("user"))).await.map_err(CoreError::from)?;
    let inside = {
        let root = root.to_path_buf();
        let directories: Vec<(String, String)> = sessions.iter().map(|s| (s.id.clone(), s.directory.clone())).collect();
        let jobs: Vec<(String, String)> = app
            .runtime
            .jobs
            .list(None)
            .iter()
            .filter(|job| job.finished().is_none())
            .map(|job| (job.session_id.clone(), job.directory.clone()))
            .collect();
        blocking(move || {
            let under = |directory: &str| resolve_path(Path::new(directory)).starts_with(&root);
            let included: HashSet<String> =
                directories.iter().filter(|(_, d)| under(d)).map(|(id, _)| id.clone()).collect();
            let job_sessions: Vec<(String, bool)> = jobs.into_iter().map(|(id, d)| (id, under(&d))).collect();
            (included, job_sessions)
        })
        .await?
    };
    let (mut included, jobs) = inside;
    loop {
        let before = included.len();
        for session in &sessions {
            if session.parent_id.as_ref().is_some_and(|parent| included.contains(parent)) {
                included.insert(session.id.clone());
            }
        }
        if included.len() == before {
            break;
        }
    }
    let mut working = app.runtime.busy_sessions();
    let known: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    included.extend(jobs.iter().filter(|(id, under)| *under && known.contains(id.as_str())).map(|(id, _)| id.clone()));
    working.extend(jobs.into_iter().map(|(id, _)| id).filter(|id| included.contains(id)));
    let info = |wanted: bool| -> Vec<Value> {
        let ids: BTreeSet<&String> = included.iter().filter(|id| working.contains(*id) == wanted).collect();
        ids.into_iter()
            .filter_map(|id| sessions.iter().find(|s| s.id == *id))
            .map(|s| json!({"id": s.id, "title": s.title, "directory": s.directory}))
            .collect()
    };
    Ok(json!({"worktree": root.to_string_lossy(), "working": info(true), "idle": info(false)}))
}

pub fn git_live(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        let _guard = app.runtime.worktree_lock.lock().await;
        let root = git_ops::registered(&project, &target).await?;
        ok(&live_sessions(&app, &root).await?)
    })
}

pub fn git_log(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        let reference = match ctx.query_param("ref") {
            "" => "HEAD",
            given => given,
        };
        let skip = ctx.query.get("skip").map(Value::from);
        let limit = ctx.query.get("limit").map(Value::from);
        let path = ctx.query.get("path");
        ok(&git_history::log(&project, &target, path, reference, skip.as_ref(), limit.as_ref()).await?)
    })
}

pub fn git_commit(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        ok(&git_history::commit(&project, &target, &query_value(&ctx, "sha")).await?)
    })
}

pub fn git_commit_diff(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        let path: Value = ctx.query_param("path").into();
        ok(&git_history::commit_diff(&project, &target, &query_value(&ctx, "sha"), &path).await?)
    })
}

pub fn git_blame(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        ok(&git_history::blame(&project, &target, &ctx.query_param("path").into()).await?)
    })
}

pub fn git_stash(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        ok(&git_history::stash(&project, &target).await?)
    })
}

pub fn git_output(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, target) = checkout(&app, &ctx).await?;
        ok(&git_ops::output(&project, &target).await?)
    })
}

fn string_list(value: Option<&Value>) -> Option<Vec<&str>> {
    value?.as_array()?.iter().map(Value::as_str).collect()
}

pub fn git_action(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        match ctx.header("idempotency-key") {
            None => return Err(invalid("Idempotency-Key is required for Git actions")),
            Some(key) => crate::idempotency::check_key(key).map_err(CoreError::Invalid)?,
        }
        let body = ctx.body().await?;
        let project = project(&app, ctx.param("id"))?;
        let path = PathBuf::from(&project.path);
        let target = match body.get("worktree") {
            None | Some(Value::Null) => git_ops::default_worktree(&path).await?,
            Some(Value::String(text)) => PathBuf::from(text),
            Some(_) => return Err(invalid("worktree must be a path")),
        };
        let Some(action) = body.get("action").and_then(Value::as_str).map(str::to_owned) else {
            return Err(invalid("action must be a string"));
        };
        let _guard = app.runtime.worktree_lock.lock().await;
        let root = git_ops::registered(&path, &target).await?;
        let op = body.get("op").and_then(Value::as_str);
        let staging = matches!(op, Some("stage" | "unstage"));
        let harmless = matches!(action.as_str(), "stage" | "unstage" | "stage_all" | "unstage_all" | "resolve");
        if !harmless && !(action == "patch" && staging) {
            let Some(confirmed) = string_list(body.get("confirmed_live")) else {
                return Err(invalid("confirmed_live must be an array of session IDs"));
            };
            let live = live_sessions(&app, &root).await?;
            let unseen = live["working"]
                .as_array()
                .is_some_and(|items| items.iter().any(|i| !confirmed.contains(&i["id"].as_str().unwrap_or(""))));
            if unseen {
                return Err(CoreError::Conflict {
                    message: "worktree has newly working sessions".into(),
                    code: Some("worktree_live".into()),
                    payload: live.as_object().cloned(),
                });
            }
            if action == "branch_delete_force" && body.get("force_confirmed") != Some(&Value::Bool(true)) {
                return Err(invalid("force_confirmed must be true for force deletion"));
            }
        }
        let paths = body.get("paths").cloned().unwrap_or(Value::Null);
        let fields = Value::Object(body.clone());
        let result = match action.as_str() {
            "stage" | "unstage" => git_ops::index(&path, &root, &action, &paths).await?,
            "patch" => git_patch::patch(&path, &root, &fields).await?,
            "discard" => git_ops::discard(&path, &root, &paths).await?,
            _ => {
                let value = body.get("value").and_then(Value::as_str).unwrap_or("");
                git_ops::action(&path, &root, &action, value, &fields).await?
            }
        };
        let shown = root.to_string_lossy();
        publish(
            &app,
            "git.changed",
            json!({"project_id": project.id, "worktree": shown, "workspace": shown, "source": "git", "action": action}),
        )?;
        let files_changed = matches!(
            action.as_str(),
            "switch"
                | "pull"
                | "discard"
                | "sync"
                | "stash_push"
                | "stash_apply"
                | "stash_pop"
                | "checkout_remote"
                | "resolve"
        ) || (action == "patch" && op == Some("discard"));
        if files_changed {
            publish(
                &app,
                "files.changed",
                json!({"project_id": project.id, "worktree": shown, "workspace": shown, "source": "git", "all": true}),
            )?;
        }
        ok(&result)
    })
}

// -- worktrees ----------------------------------------------------------------------------------

/// Tell clients to read the listing again after a background status refresh changed it.
fn notify(app: &App, project_id: &str) -> worktrees::Notify {
    let runtime = Arc::downgrade(&app.runtime);
    let id = project_id.to_owned();
    let announce = Arc::new(move || {
        let Some(runtime) = runtime.upgrade() else { return };
        let Ok(Some(project)) = runtime.store.peek(|db| db.project(&id)) else { return };
        let data = json!({"project_id": id, "worktree": project.path, "workspace": project.path,
                          "source": worktrees::STATUS_SOURCE});
        if let Err(error) = runtime.bus.publish("git.changed", data, Publish::default()) {
            tracing::warn!("publishing git.changed failed: {}", error.message());
        }
    });
    (project_id.to_owned(), announce)
}

fn tool_error(error: nx_files::GitError) -> CoreError {
    CoreError::Tool(error.message)
}

async fn listed(app: &App, project: &Project, directory: &str) -> Result<Value, nx_files::GitError> {
    worktrees::listing(Path::new(directory), Some(&notify(app, &project.id)), false).await
}

pub fn project_worktrees(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move { ok(&app.runtime.list_project_worktrees(ctx.param("id")).await?) })
}

pub fn worktree_review(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let project = project(&app, ctx.param("id"))?;
        let worktree = ctx.query_param("worktree");
        if worktree.is_empty() {
            return Err(invalid("worktree is required"));
        }
        let base = Some(ctx.query_param("base")).filter(|base| !base.is_empty());
        let _guard = app.runtime.worktree_lock.lock().await;
        let mut data =
            worktree_merge::review(Path::new(&project.path), Path::new(worktree), base).await.map_err(tool_error)?;
        let root = PathBuf::from(data["worktree"].as_str().unwrap_or(""));
        let base_root = PathBuf::from(data["base_worktree"].as_str().unwrap_or(""));
        let live = json!({"worktree": live_sessions(&app, &root).await?,
                          "base": live_sessions(&app, &base_root).await?});
        if let Some(map) = data.as_object_mut() {
            map.insert("live".into(), live);
        }
        ok(&data)
    })
}

// -- a session's checkout -------------------------------------------------------------------------

pub fn session_worktrees(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let sid = ctx.param("id").to_owned();
        if ctx.method == "GET" {
            return ok(&app.runtime.list_worktrees(&sid, false).await?);
        }
        let body = ctx.body().await?;
        let value = |key: &str| body.get(key).cloned().unwrap_or(Value::Null);
        match body.get("action").and_then(Value::as_str) {
            Some("list") => ok(&app.runtime.list_worktrees(&sid, false).await?),
            Some("create") => {
                ok(&app.runtime.create_worktree(&sid, &value("path"), &value("branch"), &value("base")).await?)
            }
            Some("delete") => ok(&app.runtime.delete_worktree(&sid, &value("path")).await?),
            _ => Err(invalid("action must be 'list', 'create' or 'delete'")),
        }
    })
}

pub fn session_git(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let session = session(&app, ctx.param("id"))?;
        ok(&files::git_status(Path::new(&session.directory)).await.map_err(CoreError::from)?)
    })
}

pub fn session_git_diff(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let session = session(&app, ctx.param("id"))?;
        let diff = files::git_diff(Path::new(&session.directory), ctx.query_param("path")).await;
        ok(&diff.map_err(CoreError::from)?)
    })
}

// -- files ----------------------------------------------------------------------------------------

pub fn project_files(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "POST" {
            let body = ctx.body().await?;
            let text = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
            let (Some(action), Some(path)) = (text("action"), text("path")) else {
                return Err(invalid("action and path are required"));
            };
            let destination = text("to");
            let root = file_root(&app, &ctx, None)?;
            let guard = app.runtime.file_lock.lock().await;
            let working = root.clone();
            let done = blocking(move || files::mutate_path(&working, &action, &path, destination.as_deref())).await?;
            drop(guard);
            let done = match done {
                Ok(done) => done,
                Err(error @ FileError::Fs { .. }) => return Ok(HttpResponse::json(error.status(), &error.body())),
                Err(error) => return Err(error.into()),
            };
            let mut event = Map::new();
            event.insert("project_id".into(), ctx.param("id").into());
            event.insert("workspace".into(), root.to_string_lossy().into_owned().into());
            event.extend(done.as_object().cloned().unwrap_or_default());
            event.insert("source".into(), "user".into());
            publish(&app, "files.changed", Value::Object(event))?;
            return ok(&done);
        }
        let root = file_root(&app, &ctx, None)?;
        let path = ctx.query_param("path").to_owned();
        if ctx.query_param("count") == "true" {
            let count = blocking(move || files::count_entries(&root, &path)).await?.map_err(CoreError::from)?;
            return ok(&json!({"count": count}));
        }
        ok(&files::list_directory(&root, &path).await.map_err(path_error)?)
    })
}

pub fn project_watch(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let action = body.get("action").map_or(Some("renew"), Value::as_str);
        let Some(action @ ("renew" | "release")) = action else {
            return Err(invalid("watch action must be renew or release"));
        };
        let root = file_root(&app, &ctx, None)?;
        let client = body.get("client_id").and_then(Value::as_str).unwrap_or("");
        ok(&app.file_watches.renew(ctx.param("id"), &root, client, action == "release").map_err(CoreError::from)?)
    })
}

pub fn project_file(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "PUT" {
            let body = ctx.body().await?;
            let path = ctx.query_param("path").to_owned();
            let content = body.get("content").and_then(Value::as_str).map(str::to_owned);
            let expected = body.get("expected_revision").and_then(Value::as_str).filter(|s| !s.is_empty());
            let (Some(content), Some(expected)) = (content, expected.map(str::to_owned)) else {
                return Err(invalid("content and expected_revision (a read's revision, or \"new\") are required"));
            };
            let project = project(&app, ctx.param("id"))?;
            let root = file_root(&app, &ctx, None)?;
            let guard = app.runtime.file_lock.lock().await;
            let (working, name) = (root.clone(), path.clone());
            let done = blocking(move || files::write_file(&working, &name, &content, &expected)).await?;
            drop(guard);
            let done = match done {
                Ok(done) => done,
                Err(FileError::Stale { message, revision }) => {
                    return Err(CoreError::Conflict {
                        message,
                        code: Some("stale_file".into()),
                        payload: json!({"path": path, "current_revision": revision}).as_object().cloned(),
                    });
                }
                Err(error) => return Err(path_error(error)),
            };
            search::invalidate_index(Some(&root));
            publish(
                &app,
                "files.changed",
                json!({"project_id": project.id, "path": path, "revision": done["revision"], "source": "editor",
                       "workspace": root.to_string_lossy()}),
            )?;
            return ok(&done);
        }
        let root = file_root(&app, &ctx, None)?;
        let path = ctx.query_param("path").to_owned();
        match blocking(move || files::read_file(&root, &path)).await? {
            Ok(data) => ok(&data),
            Err(error @ FileError::NotText { .. }) => file_error(error),
            Err(error) => Err(path_error(error)),
        }
    })
}

pub fn project_files_exists(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let paths = string_list(body.get("paths"))
            .map(|paths| paths.into_iter().map(str::to_owned).collect::<Vec<_>>())
            .ok_or_else(|| invalid("paths must be an array of strings"))?;
        if paths.len() > files::MAX_PATHS_EXIST {
            return Err(invalid(format!("at most {} paths are allowed", files::MAX_PATHS_EXIST)));
        }
        let session = match body.get("session") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.as_str()),
            Some(_) => return Err(invalid("session must be a string")),
        };
        let root = file_root(&app, &ctx, session)?;
        ok(&json!({"paths": blocking(move || files::paths_exist(&root, &paths)).await?}))
    })
}

pub fn project_file_raw(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let path = ctx.query_param("path").to_owned();
        let root = file_root(&app, &ctx, None)?;
        let name = path.clone();
        let (file, size, mtime) = blocking(move || files::open_raw(&root, &name)).await?.map_err(path_error)?;
        let plan = fs_api::raw_plan(&path, size, mtime, ctx.header("range").unwrap_or(""));
        if plan.status == 416 {
            return Ok(response(416, Vec::new(), None, plan.headers));
        }
        send_file(file, plan).await
    })
}

pub fn project_file_open(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.peer.is_none_or(|peer| !peer.is_loopback()) || local::proxied(&ctx.headers) {
            return Err(invalid("Open with system only works from the machine Core runs on"));
        }
        let reveal = matches!(ctx.query_param("reveal").to_ascii_lowercase().as_str(), "1" | "true");
        let root = file_root(&app, &ctx, None)?;
        let path = ctx.query_param("path").to_owned();
        let opened = blocking(move || {
            if reveal { files::reveal_in_file_manager(&root, &path) } else { files::open_with_system(&root, &path) }
        })
        .await?
        .map_err(path_error)?;
        let mut data = Map::new();
        data.insert(if reveal { "revealed" } else { "opened" }.into(), opened.into());
        ok(&Value::Object(data))
    })
}

pub fn project_file_search(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let query = ctx.query_param("q").to_owned();
        let limit = py_int(ctx.query.get("limit").unwrap_or("30"))
            .ok_or_else(|| invalid("limit must be a non-negative integer"))?;
        let directories = matches!(ctx.query_param("directories"), "1" | "true");
        let root = file_root(&app, &ctx, None)?;
        let paths = search::search_files(&root, &query, limit, directories).await.map_err(CoreError::from)?;
        ok(&json!({"query": query, "paths": paths}))
    })
}

/// `?worktree=` of a grep without a session: a session id, or a checkout this project owns.
async fn grep_root(app: &App, project: &Project, ctx: &Ctx, worktree: &str) -> Result<PathBuf, CoreError> {
    let known = app.runtime.store.peek(|db| db.session(worktree)).map_err(CoreError::from)?;
    if known.is_some() {
        return file_root(app, ctx, Some(worktree));
    }
    let expanded = nx_base::paths::expand_user(worktree);
    let target = resolve_path(&expanded);
    let mut allowed = vec![project.path.clone()];
    if let Ok(data) = listed(app, project, &project.path).await {
        let items = data["worktrees"].as_array().map(Vec::as_slice).unwrap_or_default();
        allowed.extend(items.iter().filter_map(|item| item["path"].as_str()).map(str::to_owned));
    }
    let sessions = app
        .runtime
        .store
        .peek(|db| db.sessions(Some(&project.id), "include", Some("user")))
        .map_err(CoreError::from)?;
    allowed.extend(sessions.into_iter().map(|session| session.directory));
    if allowed.iter().any(|path| resolve_path(Path::new(path)) == target) {
        return Ok(target);
    }
    Err(invalid("worktree is not a checkout or session worktree of this project"))
}

pub fn project_file_grep(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let project = project(&app, ctx.param("id"))?;
        let mut root = file_root(&app, &ctx, None)?;
        let worktree = ctx.query_param("worktree");
        if !worktree.is_empty() && ctx.query_param("session").is_empty() {
            root = grep_root(&app, &project, &ctx, worktree).await?;
        }
        let limit = match ctx.query.get("limit") {
            None => None,
            Some(text) => Some(py_int(text).ok_or_else(|| invalid("limit must be an integer"))?),
        };
        let flag =
            |name: &str| matches!(ctx.query.get(name).unwrap_or("0").to_ascii_lowercase().as_str(), "1" | "true");
        let options = Options {
            regex: flag("regex"),
            case: flag("case"),
            word: flag("word"),
            include: ctx.query.get("include").map(str::to_owned),
            exclude: ctx.query.get("exclude").map(str::to_owned),
            limit,
        };
        let scope = match ctx.query_param("session") {
            "" => worktree,
            session => session,
        };
        let key = (project.id.clone(), scope.to_owned(), root.to_string_lossy().into_owned());
        let cancel = CancellationToken::new();
        if let Ok(mut greps) = app.greps.lock()
            && let Some(previous) = greps.insert(key.clone(), cancel.clone())
        {
            previous.cancel();
        }
        let result = tokio::select! {
            () = cancel.cancelled() => None,
            result = content_search::search(&root, ctx.query_param("q"), &options) => Some(result),
        };
        let Some(result) = result else {
            return Err(invalid("search was cancelled by a newer request or a dropped client"));
        };
        if let Ok(mut greps) = app.greps.lock()
            && !cancel.is_cancelled()
        {
            greps.remove(&key);
        }
        ok(&result.map_err(CoreError::from)?)
    })
}

pub fn project_prompts(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let project = project(&app, ctx.param("id"))?;
        let number = |text: &str| py_int(text).ok_or_else(|| invalid("limit and before must be integers"));
        let limit = number(ctx.query.get("limit").unwrap_or("50"))?.clamp(1, 200) as usize;
        let before = match ctx.query_param("before") {
            "" => None,
            text => Some(number(text)?),
        };
        let q = ctx.query_param("q").to_owned();
        let prompts = app
            .runtime
            .store
            .r(move |db| db.prompt_history(&project.id, &q, limit, before))
            .await
            .map_err(CoreError::from)?;
        ok(&json!({"prompts": prompts}))
    })
}
