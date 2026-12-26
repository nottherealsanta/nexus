//! Settings, agents, extensions and skills (`server.py`), over `nx-config` and `nx-tools`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nx_config::agent_overrides::{self, OverrideError};
use nx_config::agents::{self, AgentSet};
use nx_config::{ConfigError, ConfigFile};
use nx_tools::skills::{self, Skill, frontmatter, install, resources};
use nx_types::{AgentDef, CoreError};
use serde_json::{Map, Value, json};

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;
use crate::local;

use super::fs::join;
use super::{project, publish, session};

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

pub(super) fn config_error(error: ConfigError) -> CoreError {
    match error {
        ConfigError::Conflict => CoreError::Status {
            status: 409,
            message: ConfigError::Conflict.to_string(),
            code: Some("revision_conflict".into()),
        },
        other => CoreError::Invalid(other.to_string()),
    }
}

pub(super) fn config_file() -> Result<ConfigFile, CoreError> {
    ConfigFile::user().map_err(config_error)
}

// -- settings -----------------------------------------------------------------------------------

pub fn config(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let file = config_file()?;
        let guard = app.config_lock.lock().await;
        // Clients replace their config object on either response, so both carry the platform reason.
        let reason = nx_workers::registry::unavailable();
        let answer = |mut data: Value| {
            if let Some(map) = data.as_object_mut() {
                map.insert("workers_unavailable".into(), reason.into());
                map.insert("zmx_unavailable".into(), reason.into());
            }
            Ok(HttpResponse::json(200, &data))
        };
        if ctx.method == "GET" {
            return answer(file.read().map_err(config_error)?);
        }
        let body = ctx.body().await?;
        let revision = body.get("expected_revision").and_then(Value::as_str);
        let set = body.get("set").map_or_else(|| Some(Map::new()), |v| v.as_object().cloned());
        let unset = body.get("unset").map_or_else(|| Some(Vec::new()), |v| v.as_array().cloned());
        let (Some(revision), Some(set), Some(unset)) = (revision, set, unset) else {
            return Err(CoreError::Invalid(
                "expected_revision must be a string, set an object, and unset an array".into(),
            ));
        };
        let Some(unset) = unset.iter().map(|k| k.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>() else {
            return Err(CoreError::Invalid("setting paths must be strings".into()));
        };
        let result = file.patch(revision, &set, &unset).map_err(config_error)?;
        app.note_config_revision(&result["revision"]);
        publish(&app, "config.changed", json!({"revision": result["revision"]}))?;
        app.pwa.apply(crate::pwa_enabled()).await;
        drop(guard);
        // Outside the lock: stopping a server can take seconds.
        if set.keys().chain(&unset).any(|key| key.starts_with("lsp.")) {
            app.runtime.reconcile_lsp().await;
        }
        answer(result)
    })
}

// -- agents -------------------------------------------------------------------------------------

/// `?project=` or `?directory=` (which registers the directory, as `open_project` does).
pub(super) fn project_path(app: &App, ctx: &Ctx) -> Result<Option<String>, CoreError> {
    match (ctx.query_param("project"), ctx.query_param("directory")) {
        ("", "") => Ok(None),
        ("", directory) => register(app, directory).map(Some),
        (id, _) => Ok(Some(project(app, id)?.path)),
    }
}

fn register(app: &App, directory: &str) -> Result<String, CoreError> {
    let (project, created) =
        app.runtime.store.db().project_for_path(directory, None, false).map_err(CoreError::from)?;
    if created {
        let data = super::projects::project_json(&project);
        publish(app, "project.created", data)?;
    }
    Ok(project.path)
}

fn load_agents(path: Option<&str>) -> Result<AgentSet, CoreError> {
    agents::load(path).map_err(config_error)
}

pub(super) fn config_values() -> Result<Value, CoreError> {
    Ok(config_file()?.read().map_err(config_error)?["values"].clone())
}

/// `agent_json`.
fn agent_json(agent: &AgentDef, prompt: bool, found: &AgentSet, values: &Value) -> Result<Value, CoreError> {
    let mut data = json!({"name": agent.name, "description": agent.description, "source": agent.source,
        "path": agent.path, "mode": agent.mode, "color": agent.color, "model": agent.model,
        "effort": agent.effort, "tools": agent.tools, "steps": agent.steps});
    let permission: Map<String, Value> =
        agent.permission.iter().map(|(rule, action)| (rule.clone(), action.clone().into())).collect();
    data["permission"] = permission.into();
    let catalog = agent_overrides::catalog_fields(&agent.name).map_err(|e| CoreError::Internal(e.to_string()))?;
    if let (Some(map), Some(extra)) = (data.as_object_mut(), catalog.as_object()) {
        map.extend(extra.clone());
    }
    let delegates = found.delegates(agent);
    if !delegates.is_empty() {
        data["delegates"] = delegates.into();
    }
    // `runtime.subagent_models`.
    if matches!(agent.mode.as_str(), "subagent" | "all") {
        let settings = &values["agents"];
        let list = |table: &str| settings[table].get(&agent.name).cloned().unwrap_or_else(|| json!([]));
        let effective = match agent.model.as_deref().filter(|m| !m.is_empty()) {
            Some(model) => json!({"model": model, "source": "agent"}),
            None => json!({"model": "", "source": "parent"}),
        };
        data["subagent"] = json!({"pool": list("models"), "fallbacks": list("fallbacks"),
            "efforts": settings["efforts"].get(&agent.name).cloned().unwrap_or_else(|| json!({})),
            "effective": effective});
    }
    if prompt {
        data["prompt"] = agent.prompt.clone().into();
    }
    Ok(data)
}

fn problems(found: &[nx_config::agents::Problem]) -> Value {
    found.iter().map(|p| json!({"path": p.path, "error": p.error})).collect()
}

pub fn agent_list(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let found = load_agents(project_path(&app, &ctx)?.as_deref())?;
        let values = config_values()?;
        let list = found
            .agents
            .iter()
            .map(|agent| agent_json(agent, false, &found, &values))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(HttpResponse::json(200, &json!({"agents": list, "problems": problems(&found.problems)})))
    })
}

fn one_agent(path: Option<&str>, name: &str) -> Result<HttpResponse, CoreError> {
    let found = load_agents(path)?;
    let agent = found.get(name, None).map_err(config_error)?;
    Ok(HttpResponse::json(200, &agent_json(agent, true, &found, &config_values()?)?))
}

pub fn agent_one(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move { one_agent(project_path(&app, &ctx)?.as_deref(), ctx.param("name")) })
}

fn override_error(error: OverrideError) -> CoreError {
    match error {
        OverrideError::NotFound(message) => CoreError::NotFound(message),
        OverrideError::Exists(message) => CoreError::conflict(message),
        other => CoreError::Internal(other.to_string()),
    }
}

pub fn agent_customize(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let name = ctx.param("name").to_owned();
        let wanted = name.clone();
        tokio::task::spawn_blocking(move || agent_overrides::customize(&wanted))
            .await
            .map_err(join)?
            .map_err(override_error)?;
        publish(&app, "agents.changed", json!({}))?;
        one_agent(project_path(&app, &ctx)?.as_deref(), &name)
    })
}

pub fn agent_reset(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let name = ctx.param("name").to_owned();
        let moved = tokio::task::spawn_blocking(move || agent_overrides::reset(&name))
            .await
            .map_err(join)?
            .map_err(override_error)?;
        publish(&app, "agents.changed", json!({}))?;
        Ok(HttpResponse::json(200, &json!({"backup": moved.to_string_lossy()})))
    })
}

// -- extensions and skills ------------------------------------------------------------------------

pub fn extension_list(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let path = project_path(&app, &ctx)?;
        let reserved = nx_runtime::registry::builtin_names();
        let found = tokio::task::spawn_blocking(move || nx_tools::extensions::discover(path.as_deref(), &reserved))
            .await
            .map_err(join)?;
        let tools: Vec<Value> = found
            .order
            .iter()
            .filter_map(|name| found.tools.get(name))
            .map(|t| {
                json!({"name": t.name, "description": t.description, "scope": t.scope, "path": t.path,
                       "sha256": t.sha256, "timeout": t.timeout})
            })
            .collect();
        Ok(HttpResponse::json(200, &json!({"tools": tools, "problems": found.problems})))
    })
}

fn skill_json(skill: &Skill) -> Value {
    json!({"name": skill.name, "description": skill.description, "scope": skill.scope, "path": skill.path,
           "sha256": skill.sha256, "allowed_tools": skill.allowed_tools, "warnings": skill.warnings})
}

pub fn skill_list(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let path = project_path(&app, &ctx)?;
        let found = tokio::task::spawn_blocking(move || skills::discover(path.as_deref())).await.map_err(join)?;
        let list: Vec<Value> = found.skills.iter().map(skill_json).collect();
        Ok(HttpResponse::json(200, &json!({"skills": list, "problems": found.problems})))
    })
}

fn find_skill(app: &App, ctx: &Ctx) -> Result<Skill, CoreError> {
    let name = ctx.param("name");
    let found = skills::discover(project_path(app, ctx)?.as_deref());
    found.get(name).cloned().ok_or_else(|| CoreError::NotFound(format!("no skill {name}")))
}

fn io_error(error: std::io::Error) -> CoreError {
    CoreError::Internal(error.to_string())
}

pub fn skill_one(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let skill = find_skill(&app, &ctx)?;
        let content = std::fs::read_to_string(&skill.path).map_err(io_error)?;
        let parsed = frontmatter::parse(content.as_bytes()).map_err(CoreError::Invalid)?;
        let mut children: Vec<(String, bool)> = std::fs::read_dir(&skill.directory)
            .map_err(io_error)?
            .flatten()
            .map(|entry| {
                let directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
                (entry.file_name().to_string_lossy().into_owned(), directory)
            })
            .filter(|(name, _)| name != "SKILL.md")
            .collect();
        children.sort();
        let children: Vec<String> =
            children.into_iter().map(|(name, dir)| if dir { name + "/" } else { name }).collect();
        let mut data = skill_json(&skill);
        data["body"] = parsed.body.into();
        data["content"] = content.into();
        data["extra"] = parsed.extra.into();
        data["children"] = children.into();
        data["files"] = resources::listing(Path::new(&skill.directory)).into();
        Ok(HttpResponse::json(200, &data))
    })
}

pub fn skill_reveal(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.peer.is_none_or(|peer| !peer.is_loopback()) || local::proxied(&ctx.headers) {
            return Ok(HttpResponse::error(403, "Open location only works from the machine Core runs on"));
        }
        let skill = find_skill(&app, &ctx)?;
        let name = Path::new(&skill.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let path = tokio::task::spawn_blocking(move || {
            nx_files::files::reveal_in_file_manager(Path::new(&skill.directory), &name)
        })
        .await
        .map_err(join)?
        .map_err(CoreError::from)?;
        Ok(HttpResponse::json(200, &json!({"revealed": path})))
    })
}

/// `skill_target`: the scope the body or the source asks for, and its folder.
fn skill_target(
    app: &App,
    body: &Map<String, Value>,
    source: Option<&install::Source>,
) -> Result<(String, PathBuf), CoreError> {
    let scope = body
        .get("scope")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| source.and_then(|s| s.scope.clone()))
        .unwrap_or_else(|| "None".into());
    let text = |name: &str| body.get(name).and_then(Value::as_str).filter(|s| !s.is_empty());
    let path = match (text("project"), text("directory")) {
        (Some(id), _) => Some(project(app, id)?.path),
        (None, Some(directory)) => Some(register(app, directory)?),
        (None, None) => None,
    };
    let destination = install::destination(&scope, path.as_deref()).map_err(CoreError::Invalid)?;
    Ok((scope, destination))
}

fn source_of(body: &Map<String, Value>) -> Result<install::Source, CoreError> {
    install::parse(body.get("source").and_then(Value::as_str).unwrap_or("")).map_err(CoreError::Invalid)
}

pub fn skill_preview(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let source = source_of(&body)?;
        let (scope, destination) = skill_target(&app, &body, Some(&source))?;
        let held = install::stage(source).await.map_err(CoreError::Invalid)?;
        let found = install::preview(&held, &destination);
        Ok(HttpResponse::json(
            200,
            &json!({"fetch_id": held.id, "source": held.source.label, "scope": scope, "problems": held.problems,
                    "requested": held.source.skills, "found": found}),
        ))
    })
}

pub fn skill_install(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let body = ctx.body().await?;
        let overwrite = body.get("overwrite").is_some_and(|v| v == &Value::Bool(true));
        let session_id = match body.get("session") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
            Some(_) => return Err(CoreError::Invalid("session must be a session id".into())),
        };
        if let Some(id) = &session_id {
            session(&app, id)?; // a bad id fails before anything is copied
        }
        let fetch = body.get("fetch_id").and_then(Value::as_str).filter(|s| !s.is_empty());
        let (scope, destination, mut result) = if let Some(fetch) = fetch {
            let held = install::staged(fetch).map_err(CoreError::Invalid)?;
            let (scope, destination) = skill_target(&app, &body, Some(&held.source))?;
            let names = match body.get("skills") {
                None | Some(Value::Null) => None,
                Some(value) => {
                    let names: Option<Vec<String>> =
                        value.as_array().and_then(|list| list.iter().map(|n| n.as_str().map(str::to_owned)).collect());
                    let names = names.ok_or_else(|| CoreError::Invalid("skills must be a list of names".into()))?;
                    if names.is_empty() {
                        return Err(CoreError::Invalid("choose at least one skill".into()));
                    }
                    Some(names)
                }
            };
            let id = held.id.clone();
            let result = install::install_staged(held, destination.clone(), names, overwrite)
                .await
                .map_err(CoreError::Invalid)?;
            install::release(&id); // a failed install keeps the fetch, so the user can choose again
            (scope, destination, result)
        } else {
            let source = source_of(&body)?;
            let (scope, destination) = skill_target(&app, &body, Some(&source))?;
            let result = install::learn(source, destination.clone(), overwrite).await.map_err(CoreError::Invalid)?;
            (scope, destination, result)
        };
        publish(&app, "skills.changed", json!({}))?;
        if let Some(id) = &session_id {
            let installed = result["installed"].as_array().into_iter().flatten();
            let names: Vec<String> = installed.filter_map(|s| s["name"].as_str().map(str::to_owned)).collect();
            app.runtime.announce_skills_added(id, &names, &destination.to_string_lossy())?;
        }
        result["scope"] = scope.into();
        Ok(HttpResponse::json(200, &result))
    })
}
