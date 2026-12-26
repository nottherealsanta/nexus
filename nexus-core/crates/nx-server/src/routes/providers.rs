//! Providers, their accounts and sign-ins, the model list and plan usage (`server.py`), over `nx-llm`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use nx_llm::accounts::{self, Account};
use nx_llm::auth::{AuthError, AuthErrorKind, SIGN_IN_IDS, SignIn, new_sign_in, sign_in_for};
use nx_llm::provider_usage::{self, Agy, UsageCache, UsageError, UsageStore};
use nx_llm::providers::{self, Dialect};
use nx_llm::{catalog, hub};
use nx_types::CoreError;
use nx_workers::registry::{self, Registry};
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

use crate::app::{App, BoxFuture, Ctx};
use crate::http::HttpResponse;

use super::config::config_file;
use super::fs::join;
use super::publish;

type Reply = BoxFuture<Result<HttpResponse, CoreError>>;

/// The loopback callback port of each browser sign-in.
const LOGIN_PORTS: [(&str, u16); 2] = [("codex", 1455), ("claude", 54545)];

fn ok(value: &Value) -> Result<HttpResponse, CoreError> {
    Ok(HttpResponse::json(200, value))
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

/// Account registry refusals are Python `ValueError`s; sign-in and credential failures are 502.
fn auth_error(error: AuthError) -> CoreError {
    match error.kind {
        AuthErrorKind::Accounts => CoreError::Invalid(error.message),
        _ => CoreError::Upstream(error.message),
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(f).await.map_err(join)
}

/// The usage snapshot in the Core's database, through its own connection.
struct UsageDb(PathBuf);

impl UsageDb {
    fn open(&self) -> rusqlite::Result<rusqlite::Connection> {
        let connection = rusqlite::Connection::open(&self.0)?;
        connection.busy_timeout(std::time::Duration::from_secs(30))?;
        connection.execute(provider_usage::CREATE_SQL, [])?;
        Ok(connection)
    }
}

#[async_trait]
impl UsageStore for UsageDb {
    fn load(&self) -> Option<String> {
        self.open().ok()?.query_row(provider_usage::SELECT_SQL, [], |row| row.get(0)).ok()
    }

    async fn save(&self, snapshot: String) -> Result<(), UsageError> {
        let db = UsageDb(self.0.clone());
        tokio::task::spawn_blocking(move || db.open()?.execute(provider_usage::SAVE_SQL, [snapshot]).map(|_| ()))
            .await
            .map_err(|error| UsageError(error.to_string()))?
            .map_err(|error| UsageError(error.to_string()))
    }
}

/// What the provider routes keep between requests.
pub struct State {
    pub workers: Arc<Registry>,
    pub usage: Arc<UsageCache>,
    login_states: Arc<Mutex<HashMap<String, Value>>>,
    login_tasks: Mutex<HashMap<String, JoinHandle<()>>>,
}

fn setting(section: &str, key: &str) -> Value {
    let read = config_file().ok().and_then(|file| file.read().ok());
    read.map_or(Value::Null, |data| data["values"][section][key].clone())
}

impl State {
    pub fn new(database: PathBuf) -> Self {
        let workers = Registry::new(|| setting("workers", "antigravity") == Value::Bool(true), registry::find_cli);
        let agy = workers.clone();
        let usage = Arc::new(UsageCache::new(
            Arc::new(UsageDb(database)),
            Box::new(|| setting("usage", "refresh_minutes").as_u64().unwrap_or(5)),
            Box::new(move || {
                let executable = agy.enabled("agy").then(|| agy.cli_path("agy")).flatten()?;
                Some(Agy { executable, env: nx_workers::base::child_env(None).into_iter().collect() })
            }),
        ));
        Self { workers, usage, login_states: Default::default(), login_tasks: Default::default() }
    }

    /// Stop every sign-in still waiting.
    pub async fn close(&self) {
        let tasks: Vec<JoinHandle<()>> = locked(&self.login_tasks).drain().map(|(_, task)| task).collect();
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
    }

    async fn cancel_login(&self, provider: &str) {
        let task = locked(&self.login_tasks).remove(provider);
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }
}

fn publish_account(app: &App, account: &Account, action: &str) -> Result<(), CoreError> {
    publish(
        app,
        "provider.account",
        json!({"provider": account.id, "base": account.base, "label": account.label, "action": action}),
    )
}

fn dialect(dialect: &Dialect) -> &'static str {
    match dialect {
        Dialect::Responses(_) => "responses",
        Dialect::Chat(_) => "chat",
        Dialect::Messages => "messages",
        Dialect::Scripted => "scripted",
    }
}

/// The environment variable and hint of a provider that takes a pasted key.
fn key_hint(base: &str) -> Option<(&'static str, &'static str)> {
    Some(match base {
        "opencode" => ("OPENCODE_API_KEY", "from opencode.ai/auth"),
        "openai" => ("OPENAI_API_KEY", "from platform.openai.com/api-keys"),
        "groq" => ("GROQ_API_KEY", "from console.groq.com/keys"),
        "nvidia" => ("NVIDIA_API_KEY", "from build.nvidia.com"),
        "opendesign" => ("OPENDESIGN_API_KEY", "Cloud Key from https://open-design.ai/cloud/dashboard → API keys"),
        _ => return None,
    })
}

/// How a client connects this provider.
fn sign_in(provider: &str, account_id: &str) -> Result<Map<String, Value>, AuthError> {
    let mut out = Map::new();
    let Some(plain) = new_sign_in(provider, None) else {
        out.insert("methods".into(), json!([]));
        return Ok(out);
    };
    let extra = account_id != provider;
    let auth: Arc<dyn SignIn> = if extra { sign_in_for(account_id)? } else { plain };
    out.insert("methods".into(), json!(auth.methods()));
    if let Some((env, hint)) = key_hint(provider) {
        let source = match auth.key_source() {
            Ok(source) => source,
            Err(error) if !extra => return Err(error),
            Err(_) => None,
        };
        out.insert("key_hint".into(), hint.into());
        out.insert("key_env".into(), if extra { Value::Null } else { env.into() });
        out.insert("key_source".into(), source.into());
    }
    if provider == "claude" {
        let note = if extra {
            "Experimental direct OAuth.\nNexus stores and refreshes its own tokens."
        } else {
            "Experimental direct OAuth.\nBrowser login: Nexus stores and refreshes its own tokens.\nOtherwise: CLAUDE_CODE_OAUTH_TOKEN, then the CLI profile.\nCLI tokens are read-only; no Keychain access."
        };
        out.insert("note".into(), note.into());
    }
    Ok(out)
}

/// Every provider and, after it, its extra accounts. Reads credentials.
fn provider_rows(external: &[String], visible: &[registry::WorkerInfo]) -> Result<Vec<Value>, AuthError> {
    let live = hub::connected(external)?;
    let mut rows = Vec::new();
    for info in providers::table() {
        let row = |id: &str, label: &str, number: u64| {
            json!({"id": id, "label": label, "dialect": dialect(&info.dialect), "base_url": info.base_url,
                   "catalog": info.catalog_id, "base": info.id, "account": number, "state": "active",
                   "connected": live.iter().any(|l| l == id), "verified": info.verified})
        };
        let merge = |mut row: Value, extra: Map<String, Value>| {
            if let Some(map) = row.as_object_mut() {
                map.extend(extra);
            }
            row
        };
        rows.push(merge(row(info.id, info.label, 1), sign_in(info.id, info.id)?));
        for account in hub::extras(info.id) {
            let mut data = row(&account.id, &account.label, account.number());
            data["state"] = account.state.clone().into();
            rows.push(merge(data, sign_in(info.id, &account.id)?));
        }
    }
    for info in visible {
        rows.push(json!({"id": info.id, "label": info.label, "dialect": "external-cli", "base_url": info.base_url,
            "catalog": info.catalog_id, "base": info.id, "account": 1, "state": "active",
            "connected": live.iter().any(|l| l == info.id), "verified": false, "methods": [], "zmx": true}));
    }
    Ok(rows)
}

async fn rows(app: &App) -> Result<Vec<Value>, CoreError> {
    let workers = app.providers.workers.clone();
    blocking(move || {
        let external: Vec<String> = workers.connected_ids().into_iter().map(str::to_owned).collect();
        provider_rows(&external, &workers.visible())
    })
    .await?
    .map_err(auth_error)
}

pub fn list(app: Arc<App>, _ctx: Ctx) -> Reply {
    Box::pin(async move { ok(&Value::Array(rows(&app).await?)) })
}

fn live_account(id: &str) -> Result<Option<Account>, CoreError> {
    Ok(accounts::get(id).map_err(auth_error)?.filter(|account| account.state != "removed"))
}

pub fn account(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let provider = ctx.param("id").to_owned();
        let other = matches!(provider.as_str(), "mock" | "claude-code" | "agy");
        let existing = if ctx.method == "POST" {
            if !SIGN_IN_IDS.contains(&provider.as_str()) {
                if other || accounts::get(&provider).map_err(auth_error)?.is_some() {
                    return Err(invalid(format!("accounts are added to a provider, not to {provider}")));
                }
                return Err(CoreError::NotFound(format!("unknown provider {provider}")));
            }
            None
        } else {
            if other || providers::info(&provider).is_some() {
                return Err(invalid(format!("{provider} is not an extra account")));
            }
            let found = live_account(&provider)?;
            Some(found.ok_or_else(|| CoreError::NotFound(format!("unknown account {provider}")))?)
        };
        if ctx.method == "DELETE" {
            app.providers.cancel_login(&provider).await;
            let id = provider.clone();
            blocking(move || accounts::remove(&id)).await?.map_err(auth_error)?;
            app.providers.cancel_login(&provider).await; // one started while the account was being removed
            locked(&app.providers.login_states).remove(&provider);
            if let Some(account) = existing {
                publish_account(&app, &account, "removed")?;
            }
            return Ok(HttpResponse::empty(204));
        }
        let body = ctx.body().await?;
        let created = ctx.method == "POST";
        let label = match body.get("label") {
            Some(Value::String(label)) => Some(label.clone()),
            None | Some(Value::Null) if created => None,
            _ => return Err(invalid("label must be a string")),
        };
        let account = blocking(move || {
            if created {
                accounts::create(&provider, label.as_deref())
            } else {
                accounts::rename(&provider, label.as_deref().unwrap_or(""))
            }
        })
        .await?
        .map_err(auth_error)?;
        publish_account(&app, &account, if created { "added" } else { "renamed" })?;
        let row = rows(&app)
            .await?
            .into_iter()
            .find(|row| row["id"] == account.id.as_str())
            .ok_or_else(|| CoreError::Internal("the account has no row".into()))?;
        Ok(HttpResponse::json(if created { 201 } else { 200 }, &row))
    })
}

// -- sign-in ----------------------------------------------------------------------------------------

/// `Open <url> and enter code <code>` (device flows) or any URL (browser flows).
fn sign_in_link(state: &mut Value, message: &str) {
    let url_at = |text: &str| {
        let start = text.find("https://").into_iter().chain(text.find("http://")).min()?;
        let rest = &text[start..];
        Some(rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())].to_owned())
    };
    let device = message.split_once("Open ").and_then(|(_, rest)| {
        let (url, rest) = rest.split_once(" and enter code ")?;
        let code = rest.split_whitespace().next()?;
        (url.starts_with("http") && !url.contains(char::is_whitespace)).then(|| (url.to_owned(), code.to_owned()))
    });
    if let Some((url, code)) = device {
        state["verification_uri"] = url.into();
        state["user_code"] = code.into();
    } else if let Some(url) = url_at(message) {
        state["verification_uri"] = url.trim_end_matches(['.', ',', ';']).into();
    }
}

fn settle(state: &mut Value, status: &str, message: Value) {
    state["status"] = status.into();
    state["message"] = message;
    state["verification_uri"] = Value::Null;
    state["user_code"] = Value::Null;
}

/// Credentials are stored: the account exists before anyone hears `connected`.
async fn finish(provider: &str, extra: bool, state: &mut Value) {
    hub::forget(provider); // no token of an earlier sign-in survives
    if extra {
        let id = provider.to_owned();
        let activated = tokio::task::spawn_blocking(move || accounts::activate(&id)).await;
        if !matches!(activated, Ok(Ok(_))) {
            // Whatever failed, keep no credentials for it.
            let id = provider.to_owned();
            let _ = tokio::task::spawn_blocking(move || hub::sign_out(&id)).await;
            settle(state, "failed", "Could not add the account; retry.".into());
            return;
        }
    }
    settle(state, "connected", Value::Null);
}

pub fn login(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        let provider = ctx.param("id").to_owned();
        let account = if SIGN_IN_IDS.contains(&provider.as_str()) {
            None
        } else {
            let found = live_account(&provider)?;
            Some(found.ok_or_else(|| CoreError::NotFound(format!("unknown provider {provider}")))?)
        };
        let base = account.as_ref().map_or_else(|| provider.clone(), |a| a.base.clone());
        let states = app.providers.login_states.clone();
        if ctx.method == "GET" {
            let state = locked(&states).get(&provider).cloned();
            return ok(&state.unwrap_or_else(|| json!({"status": "idle"})));
        }
        if ctx.method == "DELETE" {
            app.providers.cancel_login(&provider).await;
            let id = provider.clone();
            let dropped = if account.is_some() {
                blocking(move || accounts::drop_pending(&id)).await?.map_err(auth_error)?
            } else {
                false
            };
            if !dropped {
                hub::forget(&provider);
                let id = provider.clone();
                blocking(move || hub::sign_out(&id)).await?.map_err(auth_error)?;
            }
            locked(&states).remove(&provider);
            publish(&app, "provider.login", json!({"provider": provider, "status": "signed_out"}))?;
            if let (true, Some(account)) = (dropped, &account) {
                publish_account(&app, account, "removed")?;
            }
            return Ok(HttpResponse::empty(204));
        }
        let auth = sign_in_for(&provider).map_err(auth_error)?;
        let body = ctx.body().await?;
        if locked(&app.providers.login_tasks).get(&provider).is_some_and(|task| !task.is_finished()) {
            return Err(CoreError::Busy(format!("{provider} sign-in already running")));
        }
        let methods = auth.methods();
        let default = if methods.contains(&"device") { "device" } else { methods.first().copied().unwrap_or("") };
        let method = match body.get("method") {
            None => default,
            Some(value) => value.as_str().unwrap_or(""),
        };
        let Some(method) = methods.iter().copied().find(|m| *m == method) else {
            return Err(invalid(format!("{provider} sign-in methods are {}", methods.join(", "))));
        };
        let extra = account.is_some();
        if method == "api_key" {
            let Some(key) = body.get("api_key").and_then(Value::as_str).map(str::to_owned) else {
                return Err(invalid("api_key must be a string"));
            };
            blocking(move || auth.set_key(&key)).await?.map_err(|error| invalid(error.message))?;
            let mut state = json!({"provider": provider});
            finish(&provider, extra, &mut state).await;
            if let Some(map) = state.as_object_mut() {
                map.retain(|_, value| !value.is_null());
            }
            locked(&states).insert(provider.clone(), state.clone());
            publish(&app, "provider.login", state.clone())?;
            return ok(&state);
        }
        let initial = json!({"provider": provider, "status": "pending", "message": null});
        locked(&states).insert(provider.clone(), initial.clone());
        let announce = {
            let (states, runtime, provider) = (states.clone(), Arc::downgrade(&app.runtime), provider.clone());
            move |change: &dyn Fn(&mut Value)| {
                let state = {
                    let mut states = locked(&states);
                    let Some(state) = states.get_mut(&provider) else { return };
                    change(state);
                    state.clone()
                };
                if let Some(runtime) = runtime.upgrade() {
                    use nx_types::EventSink;
                    if let Err(error) = runtime.bus.publish("provider.login", state, Default::default()) {
                        tracing::warn!("publishing provider.login failed: {}", error.message());
                    }
                }
            }
        };
        let announce = Arc::new(announce);
        let task = {
            let (provider, base) = (provider.clone(), base.clone());
            let notify: nx_llm::auth::Notify = {
                let announce = announce.clone();
                Arc::new(move |message: String| {
                    announce(&|state| {
                        state["message"] = message.clone().into();
                        sign_in_link(state, &message);
                    });
                })
            };
            // The daemon never launches a browser: the client opens the URL.
            let handoff: Option<nx_llm::auth::BrowserOpen> =
                (method == "browser" || (base == "claude" && method == "browser-long")).then(|| {
                    let (notify, name) = (notify.clone(), if base == "claude" { "Claude" } else { "ChatGPT" });
                    Arc::new(move |url: &str| {
                        notify(format!("Open {url} to sign in to {name}."));
                        true
                    }) as nx_llm::auth::BrowserOpen
                });
            async move {
                match auth.login(method, notify, handoff).await {
                    Ok(()) => {
                        let mut done = json!({});
                        finish(&provider, extra, &mut done).await;
                        announce(&|state| {
                            for (key, value) in done.as_object().into_iter().flatten() {
                                state[key.as_str()] = value.clone();
                            }
                        });
                    }
                    Err(error) => {
                        let port = LOGIN_PORTS.iter().find(|(id, _)| *id == base).map(|(_, port)| *port);
                        let message = match port {
                            Some(port) if error.message.contains("Address already in use") => {
                                let other = if base == "codex" {
                                    "try the device code"
                                } else {
                                    "finish or cancel it and retry"
                                };
                                format!("Port {port} is in use (another sign-in may be running); {other}.")
                            }
                            _ => error.message,
                        };
                        announce(&|state| settle(state, "failed", message.clone().into()));
                    }
                }
            }
        };
        locked(&app.providers.login_tasks).insert(provider, tokio::spawn(task));
        Ok(HttpResponse::json(202, &initial))
    })
}

// -- usage and models -------------------------------------------------------------------------------

pub fn usage(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let cache = app.providers.usage.clone();
        if ctx.method == "POST" {
            return ok(&cache.refresh().await.map_err(|error| CoreError::Internal(error.0))?);
        }
        ok(&blocking(move || cache.snapshot()).await?)
    })
}

/// The numbers in a model's display name, so "Sonnet 5.5" sorts above "Sonnet 5".
fn version(name: &str) -> Vec<u64> {
    let head = name.split('(').next().unwrap_or("");
    head.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).take(3).collect()
}

pub fn models(app: Arc<App>, ctx: Ctx) -> Reply {
    Box::pin(async move {
        let (data, source) = catalog::load(false).await.map_err(|error| CoreError::Internal(error.0))?;
        let workers = app.providers.workers.clone();
        let external: Vec<String> = workers.connected_ids().into_iter().map(str::to_owned).collect();
        let connected = blocking(move || hub::connected(&external)).await?.map_err(auth_error)?;
        let wanted = ctx.query_param("provider");
        let mut listed: Vec<(Vec<u64>, String, Value)> = Vec::new();
        for id in connected.iter().filter(|id| wanted.is_empty() || *id == wanted) {
            let agy = if id == "agy" {
                workers.agy_models().await.map_err(|error| invalid(error.to_string()))?
            } else {
                Vec::new()
            };
            let label = accounts::label_of(id).map_err(auth_error)?;
            let base = accounts::base_of(id).map_err(auth_error)?;
            for model in catalog::list_models(&data, id, &agy).await.map_err(auth_error)? {
                let mut row = model.to_json();
                row["ref"] = model.model_ref().into();
                row["provider_label"] = label.clone().into();
                row["provider_base"] = base.clone().into();
                if matches!(id.as_str(), "claude-code" | "agy") {
                    row["zmx"] = true.into();
                }
                listed.push((version(&model.name), model.released.clone().unwrap_or_default(), row));
            }
        }
        listed.sort_by(|a, b| (&b.0, &b.1).cmp(&(&a.0, &a.1)));
        let models: Vec<Value> = listed.into_iter().map(|(_, _, row)| row).collect();
        ok(&json!({"source": source, "models": models}))
    })
}

pub fn last_model(app: Arc<App>, mut ctx: Ctx) -> Reply {
    Box::pin(async move {
        if ctx.method == "POST" {
            let body = ctx.body().await?;
            let text = |name: &str| body.get(name).and_then(Value::as_str).filter(|s| !s.trim().is_empty());
            let (Some(agent), Some(model)) = (text("agent"), text("model")) else {
                return Err(invalid("agent and model are required"));
            };
            let effort = match body.get("effort") {
                None => None,
                Some(Value::String(effort)) => Some(effort.as_str()),
                Some(_) => return Err(invalid("effort must be a string")),
            };
            app.runtime.remember_model(agent, model)?;
            app.runtime.remember_agent(agent)?;
            if let Some(effort) = effort {
                app.runtime.remember_effort(agent, effort, Some(model))?;
            }
            return ok(&json!({"model": model, "source": "agent"}));
        }
        let (reference, source) = app.runtime.remembered_model(ctx.query.get("agent"))?;
        ok(&json!({"model": reference, "source": source}))
    })
}
