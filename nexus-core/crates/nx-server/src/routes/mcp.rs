//! The global MCP servers and their OAuth sign-in (`server.py`: `/api/mcp*`), over `nx-mcp`.

use std::sync::Arc;
use std::time::Duration;

use nx_mcp::config::{self, ServerConfig};
use nx_mcp::{McpManager, McpUnavailable, oauth_store};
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
async fn extra(app: Arc<App>, ctx: Ctx, what: &str) -> Result<HttpResponse, CoreError> {
    let manager = app.runtime.mcp_manager();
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
    Box::pin(extra(app, ctx, "resources"))
}

pub fn resource(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(extra(app, ctx, "resource"))
}

pub fn prompts(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(extra(app, ctx, "prompts"))
}

pub fn prompt(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(extra(app, ctx, "prompt"))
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
async fn forget_unused(name: &str, live: Option<ServerConfig>) -> Result<(), CoreError> {
    let prefix = oauth_store::prefix("global", name);
    let keep = live.filter(|c| c.oauth.is_some()).map(|c| oauth_store::key("global", &c));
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
    drop(guard);
    publish(app, "config.changed", json!({"revision": revision}))?;
    let manager = app.runtime.mcp_manager();
    manager.configure();
    manager.settle().await;
    publish(app, "mcp.changed", json!({}))?;
    if create {
        try_connect(&manager, name).await;
    }
    forget_unused(name, manager.get(name).map(|c| c.config.clone())).await?;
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

// -- sign-in ----------------------------------------------------------------------------------------

pub fn login(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let manager = app.runtime.mcp_manager();
        let config = manager.config_for(ctx.param("name")).map_err(unavailable)?;
        let name = config.name.clone();
        let logins = app.logins.clone();
        let ident = format!("global:{name}");
        if ctx.method == "GET" {
            let mut state = logins.state("global", &name);
            if state["status"] == "idle" && app.signed_out.lock().is_ok_and(|set| set.contains(&ident)) {
                state = json!({"server": name, "status": "signed_out"});
            }
            return ok(&state);
        }
        if ctx.method == "DELETE" {
            logins.cancel("global", &name).await;
            let key = oauth_store::key("global", &config);
            tokio::task::spawn_blocking(move || oauth_store::clear(&key))
                .await
                .map_err(join)?
                .map_err(|e| CoreError::Internal(e.to_string()))?;
            if config.enabled {
                manager.restart(&name).await.map_err(unavailable)?;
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
        if logins.running("global", &name) {
            return Err(CoreError::Busy(format!("sign-in to {name} is already running")));
        }
        if let Ok(mut set) = app.signed_out.lock() {
            set.remove(&ident);
        }
        let done = {
            let name = name.clone();
            Box::new(move || {
                Box::pin(async move {
                    if let Err(error) = manager.restart(&name).await {
                        tracing::warn!("reconnecting after sign-in failed: {}", error.0);
                    }
                }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
            })
        };
        Ok(HttpResponse::json(202, &logins.start("global", config, Map::new(), done)))
    })
}
