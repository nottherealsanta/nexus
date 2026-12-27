//! The global MCP servers and their OAuth sign-in (`server.py`: `/api/mcp*`), over `nx-mcp`.

use std::sync::Arc;
use std::time::Duration;

use nx_mcp::config::{self, ServerConfig};
use nx_mcp::project_edit::ProjectEditError;
use nx_mcp::{McpManager, McpUnavailable, ProjectMcp, oauth_store};
use nx_types::CoreError;
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

use super::config::{config_error, config_file};
use super::fs::join;
use super::publish;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

fn ok(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json(200, value))
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

fn unavailable(error: McpUnavailable) -> CoreError {
    CoreError::NotFound(error.0)
}

fn row(manager: &McpManager, name: &str) -> Option<Value> {
    manager.status().into_iter().find(|row| row["server"] == name)
}

pub fn list(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { ok(&json!({"servers": app.runtime.mcp_manager().status()})) })
}

pub fn one(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let manager = app.runtime.mcp_manager();
        let name = ctx.param("name");
        let mut data = row(&manager, name).ok_or_else(|| CoreError::NotFound(format!("no MCP server {name}")))?;
        let tools: Vec<Value> =
            manager.get(name).map(|c| c.tools().iter().map(|t| t["name"].clone()).collect()).unwrap_or_default();
        data["tool_names"] = tools.into();
        data["log"] = manager.log_path(name).to_string_lossy().into_owned().into();
        ok(&data)
    })
}

pub fn restart(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move { ok(&app.runtime.mcp_manager().restart(ctx.param("name")).await.map_err(unavailable)?) })
}

/// `mcp_extra`: read-only resources and prompts. These connect the server; nothing reaches a session.
async fn extra(manager: Arc<McpManager>, ctx: Ctx, what: &str) -> Result<HttpResponse, CoreError> {
    let name = ctx.param("name");
    match what {
        "resources" => ok(&json!({"server": name, what: manager.resources(name).await.map_err(unavailable)?})),
        "prompts" => ok(&json!({"server": name, what: manager.prompts(name).await.map_err(unavailable)?})),
        "resource" => {
            let uri = ctx.query_param("uri");
            if uri.is_empty() || uri.chars().count() > 2000 {
                return Err(invalid("uri is required (at most 2000 characters)"));
            }
            let text = manager.read_resource(name, uri).await.map_err(unavailable)?;
            ok(&json!({"server": name, "uri": uri, "text": text}))
        }
        _ => {
            let prompt = ctx.query_param("name");
            let raw = ctx.query_param("arguments");
            let arguments: Value = if raw.is_empty() {
                json!({})
            } else {
                nx_base::json::loads(raw).map_err(|_| invalid("arguments must be JSON"))?
            };
            if prompt.is_empty() || prompt.chars().count() > 200 {
                return Err(invalid("name is required (at most 200 characters)"));
            }
            if !arguments.as_object().is_some_and(|m| m.len() <= 50 && m.values().all(Value::is_string)) {
                return Err(invalid("arguments must be a JSON object of strings (at most 50)"));
            }
            let text = manager.get_prompt(name, prompt, Some(arguments)).await.map_err(unavailable)?;
            ok(&json!({"server": name, "prompt": prompt, "text": text}))
        }
    }
}

pub fn resources(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(extra(app.runtime.mcp_manager(), ctx, "resources"))
}

pub fn resource(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(extra(app.runtime.mcp_manager(), ctx, "resource"))
}

pub fn prompts(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(extra(app.runtime.mcp_manager(), ctx, "prompts"))
}

pub fn prompt(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(extra(app.runtime.mcp_manager(), ctx, "prompt"))
}

// -- writing the global table ---------------------------------------------------------------------

/// `merged_entry`: a null deletes a key, a table merges one level deep.
fn merged_entry(stored: &Value, patch: &Map<String, Value>) -> Map<String, Value> {
    let mut out = stored.as_object().cloned().unwrap_or_default();
    for (key, value) in patch {
        match (value, out.get(key)) {
            (Value::Null, _) => {
                out.shift_remove(key);
            }
            (Value::Object(changes), Some(Value::Object(current))) => {
                let mut inner = current.clone();
                for (name, value) in changes {
                    if value.is_null() {
                        inner.shift_remove(name);
                    } else {
                        inner.insert(name.clone(), value.clone());
                    }
                }
                if inner.is_empty() {
                    out.shift_remove(key);
                } else {
                    out.insert(key.clone(), inner.into());
                }
            }
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    out
}

/// Drop stored OAuth entries for this name except the one for its current address.
async fn forget_unused(scope: &str, name: &str, live: Option<ServerConfig>) -> Result<(), CoreError> {
    let prefix = oauth_store::prefix(scope, name);
    let keep = live.filter(|c| c.oauth.is_some()).map(|c| oauth_store::key(scope, &c));
    tokio::task::spawn_blocking(move || {
        let store = nx_llm::auth::CredentialStore::new();
        let failed = |e: nx_llm::auth::AuthError| CoreError::Upstream(e.to_string());
        let _lock = store.locked().map_err(failed)?;
        for key in store.names().map_err(failed)? {
            if key.starts_with(&prefix) && Some(&key) != keep.as_ref() {
                store.write(&key, None).map_err(failed)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(join)?
}

/// A newly added remote server connects now, so its row does not just say `idle`.
async fn try_connect(manager: &McpManager, name: &str) {
    let Ok(config) = manager.config_for(name) else { return };
    if config.enabled && config.transport != "stdio" {
        let limit = Duration::from_secs_f64((config.connect_timeout + 10.0).clamp(0.0, 3600.0));
        let _ = tokio::time::timeout(limit, manager.restart(name)).await;
    }
}

/// Add (`create`), replace (PUT), merge (PATCH) or remove (DELETE) one server in the global table.
async fn write(app: &App, ctx: &mut Ctx, name: &str, create: bool) -> Result<HttpResponse, CoreError> {
    let merge = ctx.method == "PATCH";
    let mut entry = None;
    if ctx.method != "DELETE" {
        let body = ctx.body().await?;
        let Some(table) = body.get("entry").and_then(Value::as_object) else {
            return Err(invalid("entry must be an object"));
        };
        entry = Some(table.clone());
    }
    let file = config_file()?;
    let missing = || CoreError::NotFound(format!("no MCP server {name}"));
    if merge {
        let stored = file.mcp_servers().map_err(config_error)?;
        let stored = stored.get(name).ok_or_else(missing)?;
        entry = entry.map(|patch| merged_entry(stored, &patch));
    }
    let entry = entry.map(Value::Object);
    if let Some(entry) = &entry {
        config::validate(name, entry, "").map_err(|e| invalid(e.0))?;
    }
    let guard = app.config_lock.lock().await;
    let revision = match file.edit_mcp_server(name, entry.as_ref(), create) {
        Ok(()) => file.read().map_err(config_error)?["revision"].clone(),
        Err(nx_config::ConfigError::Missing(_)) => return Err(missing()),
        Err(error) if error.to_string().contains("already exists") => {
            return Err(CoreError::conflict(error.to_string()));
        }
        Err(error) => return Err(config_error(error)),
    };
    app.note_config_revision(&revision);
    drop(guard);
    publish(app, "config.changed", json!({"revision": revision}))?;
    let manager = app.runtime.mcp_manager();
    manager.configure();
    manager.settle().await;
    publish(app, "mcp.changed", json!({}))?;
    if create {
        try_connect(&manager, name).await;
    }
    forget_unused("global", name, manager.get(name).map(|c| c.config.clone())).await?;
    let data = row(&manager, name).unwrap_or_else(|| json!({"server": name, "removed": true}));
    Ok(HttpResponse::json(if create { 201 } else { 200 }, &data))
}

/// The body's `name`, else one made from the entry's address.
fn new_name(body: &Map<String, Value>, taken: &[String]) -> Result<String, CoreError> {
    match body.get("name") {
        Some(Value::String(name)) => Ok(name.clone()),
        None | Some(Value::Null) => ["url", "serverUrl", "httpUrl"]
            .iter()
            .find_map(|key| body.get("entry")?.get(key)?.as_str())
            .map(|url| config::name_from_url(url, taken))
            .ok_or_else(|| invalid("name must be a string")),
        Some(_) => Err(invalid("name must be a string")),
    }
}

pub fn add(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let mut taken: Vec<String> = app
            .runtime
            .mcp_manager()
            .status()
            .iter()
            .filter_map(|row| row["server"].as_str().map(str::to_owned))
            .collect();
        taken.extend(config_file()?.mcp_servers().map_err(config_error)?.keys().cloned());
        let name = new_name(&body, &taken)?;
        write(&app, &mut ctx, &name, true).await
    })
}

pub fn replace(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let name = ctx.param("name").to_owned();
        write(&app, &mut ctx, &name, false).await
    })
}

// -- a project's MCP files -------------------------------------------------------------------------

fn project_scope(app: &App, id: &str) -> Result<(nx_types::Project, Arc<ProjectMcp>), CoreError> {
    let project = app.runtime.project(id)?;
    let scope = app.runtime.project_mcp(&project);
    Ok((project, scope))
}

fn project_missing(name: &str) -> CoreError {
    CoreError::NotFound(format!("no MCP server {} in this project", nx_base::compat::py_repr(name)))
}

fn edit_error(error: ProjectEditError, name: &str) -> CoreError {
    match error {
        ProjectEditError::Missing(_) => project_missing(name),
        ProjectEditError::Refused(message) if message.contains("already exists") => CoreError::conflict(message),
        ProjectEditError::Refused(message) => invalid(message),
    }
}

pub fn project_list(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, _scope) = project_scope(&app, ctx.param("id"))?;
        ok(&app.runtime.project_mcp_summary(&project))
    })
}

pub fn project_one(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (_project, scope) = project_scope(&app, ctx.param("id"))?;
        let name = ctx.param("name");
        let mut data = scope.row(name).ok_or_else(|| project_missing(name))?;
        let tools: Vec<Value> =
            scope.manager.get(name).map(|c| c.tools().iter().map(|t| t["name"].clone()).collect()).unwrap_or_default();
        data["tool_names"] = tools.into();
        data["log"] = scope.log_path(name).to_string_lossy().into_owned().into();
        ok(&data)
    })
}

pub fn project_restart(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (_project, scope) = project_scope(&app, ctx.param("id"))?;
        scope.refresh();
        let row = scope.restart(ctx.param("name")).await?;
        scope.emit("mcp.changed", json!({"file": scope.definition().file}));
        ok(&row)
    })
}

async fn project_extra(app: Arc<App>, ctx: Ctx, what: &str) -> Result<HttpResponse, CoreError> {
    let (_project, scope) = project_scope(&app, ctx.param("id"))?;
    extra(scope.manager.clone(), ctx, what).await
}

pub fn project_resources(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(project_extra(app, ctx, "resources"))
}

pub fn project_resource(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(project_extra(app, ctx, "resource"))
}

pub fn project_prompts(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(project_extra(app, ctx, "prompts"))
}

pub fn project_prompt(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(project_extra(app, ctx, "prompt"))
}

fn global_names(app: &App) -> Result<Vec<String>, CoreError> {
    let mut names: Vec<String> =
        app.runtime.mcp_manager().status().iter().filter_map(|row| row["server"].as_str().map(str::to_owned)).collect();
    names.extend(config_file()?.mcp_servers().map_err(config_error)?.keys().cloned());
    Ok(names)
}

/// Add (`create`), replace (PUT), merge (PATCH) or remove (DELETE) one server in a project's MCP files.
async fn write_project(
    app: &App,
    ctx: &mut Ctx,
    project: &nx_types::Project,
    name: &str,
    create: bool,
) -> Result<HttpResponse, CoreError> {
    let merge = ctx.method == "PATCH";
    let mut entry = None;
    if ctx.method != "DELETE" {
        let body = ctx.body().await?;
        let Some(table) = body.get("entry").and_then(Value::as_object) else {
            return Err(invalid("entry must be an object"));
        };
        entry = Some(Value::Object(table.clone()));
    }
    let scope = app.runtime.project_mcp(project);
    scope.refresh();
    if merge {
        let located = nx_mcp::project_edit::locate(&scope, name).map_err(|error| edit_error(error, name))?;
        let Some((_path, document, wrapper)) = located else {
            return Err(project_missing(name));
        };
        let stored = &document[wrapper][name];
        let patch = entry.as_ref().and_then(Value::as_object).ok_or_else(|| invalid("entry must be an object"))?;
        entry = Some(Value::Object(merged_entry(stored, patch)));
    }
    let edited = {
        let (scope, name, entry) = (scope.clone(), name.to_owned(), entry);
        tokio::task::spawn_blocking(move || nx_mcp::project_edit::edit(&scope, &name, entry.as_ref(), create, merge))
            .await
            .map_err(join)?
    };
    if let Err(error) = edited {
        return Err(edit_error(error, name));
    }
    scope.sync().await;
    scope.emit("mcp.changed", json!({"file": scope.definition().file}));
    scope.refresh();
    if create {
        try_connect(&scope.manager, name).await;
    }
    let live = scope.manager.get(name).map(|c| c.config.clone());
    forget_unused(scope.manager.connections_scope(), name, live).await?;
    let row = scope.row(name).unwrap_or_else(|| json!({"server": name, "removed": true}));
    Ok(HttpResponse::json(if create { 201 } else { 200 }, &row))
}

pub fn project_collection(app: Arc<App>, ctx: Ctx) -> Reply {
    if ctx.method == "POST" { project_add(app, ctx) } else { project_list(app, ctx) }
}

pub fn project_add(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, scope) = project_scope(&app, ctx.param("id"))?;
        let body = ctx.body().await?;
        let mut taken: Vec<String> =
            scope.status().iter().filter_map(|row| row["server"].as_str().map(str::to_owned)).collect();
        taken.extend(global_names(&app)?);
        let name = new_name(&body, &taken)?;
        write_project(&app, &mut ctx, &project, &name, true).await
    })
}

pub fn project_replace(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (project, _scope) = project_scope(&app, ctx.param("id"))?;
        let name = ctx.param("name").to_owned();
        write_project(&app, &mut ctx, &project, &name, false).await
    })
}

// -- sign-in ----------------------------------------------------------------------------------------

enum Owner {
    Global(Arc<McpManager>),
    Project(Arc<ProjectMcp>),
}

impl Clone for Owner {
    fn clone(&self) -> Self {
        match self {
            Self::Global(manager) => Self::Global(manager.clone()),
            Self::Project(scope) => Self::Project(scope.clone()),
        }
    }
}

impl Owner {
    async fn restart(&self, name: &str) -> Result<Value, McpUnavailable> {
        match self {
            Self::Global(manager) => manager.restart(name).await,
            Self::Project(scope) => scope.restart(name).await,
        }
    }
}

pub fn login(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let has_project = ctx.params.iter().any(|(key, _)| key == "id");
        let project = if has_project { Some(app.runtime.project(ctx.param("id"))?) } else { None };
        let (scope_name, config, owner) = if let Some(project) = &project {
            let scope = app.runtime.project_mcp(project);
            scope.refresh();
            let config = scope.manager.config_for(ctx.param("name")).map_err(unavailable)?;
            (scope.manager.connections_scope().to_owned(), config, Owner::Project(scope))
        } else {
            let manager = app.runtime.mcp_manager();
            let config = manager.config_for(ctx.param("name")).map_err(unavailable)?;
            ("global".to_owned(), config, Owner::Global(manager))
        };
        let name = config.name.clone();
        let logins = app.logins.clone();
        let ident = format!("{scope_name}:{name}");
        if ctx.method == "GET" {
            let mut state = logins.state(&scope_name, &name);
            if state["status"] == "idle" && app.signed_out.lock().is_ok_and(|set| set.contains(&ident)) {
                state = json!({"server": name, "status": "signed_out"});
            }
            return ok(&state);
        }
        if ctx.method == "DELETE" {
            logins.cancel(&scope_name, &name).await;
            let key = oauth_store::key(&scope_name, &config);
            tokio::task::spawn_blocking(move || oauth_store::clear(&key))
                .await
                .map_err(join)?
                .map_err(|e| CoreError::Internal(e.to_string()))?;
            if config.enabled {
                owner.restart(&name).await.map_err(unavailable)?;
            }
            if let Ok(mut set) = app.signed_out.lock() {
                set.insert(ident);
            }
            publish(&app, "mcp.login", json!({"server": name, "status": "signed_out"}))?;
            return Ok(HttpResponse::empty(204));
        }
        if config.transport == "stdio" || config.oauth.is_none() {
            return Err(invalid(format!(
                "{name} does not use OAuth (a remote server without its own Authorization header does)"
            )));
        }
        if logins.running(&scope_name, &name) {
            return Err(CoreError::Busy(format!("sign-in to {name} is already running")));
        }
        if let Ok(mut set) = app.signed_out.lock() {
            set.remove(&ident);
        }
        let done = {
            let (name, owner) = (name.clone(), owner.clone());
            Box::new(move || {
                Box::pin(async move {
                    if let Err(error) = owner.restart(&name).await {
                        tracing::warn!("reconnecting after sign-in failed: {}", error.0);
                    }
                }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
            })
        };
        let extra = match &project {
            Some(project) => {
                let mut extra = Map::new();
                extra.insert("project_id".into(), project.id.clone().into());
                extra.insert("scope".into(), "project".into());
                extra
            }
            None => Map::new(),
        };
        Ok(HttpResponse::json(202, &logins.start(&scope_name, config, extra, done)))
    })
}
