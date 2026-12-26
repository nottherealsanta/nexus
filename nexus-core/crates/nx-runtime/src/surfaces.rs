//! `runtime.py` 487-553, 2982-3320 and 6411-6473: browser, context and LSP surfaces.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::FutureExt;
use serde_json::{Map, Value, json};

use nx_browser::discovery::BrowserSettings;
use nx_browser::install::Dirs;
use nx_browser::mcp::{
    Connection as BrowserConnection, Connector, McpResult as BrowserResult, ServerConfig as BrowserServerConfig,
    ServerPublish,
};
use nx_browser::process::{BrowserHost, LocalMachine, Machine, Options};
use nx_browser::service::BrowserService;
use nx_browser::tools as browser;
use nx_config::ConfigFile;
use nx_llm::counting::{budget, estimate_tokens, tool_history_tokens};
use nx_mcp::bridge;
use nx_tools::skills::SKILL_TOOL;
use nx_types::{
    CoreError, EventSink, NewSession, Project, Provider, Request, Session, Tool, ToolContext, ToolError, ToolOutput,
    ToolSpec, snapshot as snapshots,
};

use crate::Runtime;
use crate::common::{CoreResult, config_values, internal, invalid, strings};
use crate::prompt::Prompt;
use crate::registry::effective_tool_names;
use crate::mcp_skills::MediaSaver;

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|v| v != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn format_g(value: f64) -> String {
    if value.is_finite() && value == value.trunc() && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

fn est(value: &Value) -> i64 {
    i64::try_from(estimate_tokens(value, false)).unwrap_or(i64::MAX)
}

fn est_text(text: &str) -> i64 {
    i64::try_from(estimate_tokens(&Value::String(text.to_owned()), false)).unwrap_or(i64::MAX)
}

fn extend_object(target: &mut Map<String, Value>, extra: &Value) {
    if let Some(map) = extra.as_object() {
        for (key, value) in map {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// The browser part of the settings, as the browser service reads it.
pub fn browser_settings() -> BrowserSettings {
    let values = config_values().unwrap_or(Value::Null);
    let browser = &values["browser"];
    BrowserSettings {
        engine: browser["engine"]
            .as_str()
            .filter(|engine| !engine.is_empty())
            .unwrap_or(nx_browser::engines::DEFAULT)
            .to_owned(),
        user_browser: browser["user_browser"]
            .as_str()
            .filter(|name| !name.is_empty())
            .unwrap_or("Google Chrome")
            .to_owned(),
        user_browser_path: browser["user_browser_path"].as_str().unwrap_or("").to_owned(),
        user_browser_profile: browser["user_browser_profile"].as_str().unwrap_or("").to_owned(),
    }
}

struct RuntimeBrowserHost {
    weak: Weak<Runtime>,
}

impl BrowserHost for RuntimeBrowserHost {
    fn publish(&self, kind: &str, data: Value, session: Option<&str>) {
        if let Some(runtime) = self.weak.upgrade() {
            let to = nx_types::Publish { session_id: session.map(str::to_owned), ..nx_types::Publish::default() };
            if let Err(error) = runtime.bus.publish(kind, data, to) {
                tracing::warn!("publishing {kind} failed: {}", error.message());
            }
        }
    }

    fn show_window(&self) -> bool {
        crate::assembly::config_value("browser", "show_window").as_bool().unwrap_or(false)
    }

    fn busy(&self, session: &str) -> bool {
        self.weak.upgrade().is_some_and(|runtime| runtime.has_turn(session))
    }

    fn forward_notice(&self, session: &str, text: &str) {
        if let Some(runtime) = self.weak.upgrade()
            && let Err(error) = runtime.forward_notice(session, text)
        {
            tracing::warn!("forwarding a browser notice to {session} failed: {error}");
        }
    }

    fn title_of(&self, session: &str) -> String {
        self.weak
            .upgrade()
            .and_then(|runtime| runtime.store.peek(|db| db.session(session)).ok().flatten())
            .map(|session| session.title)
            .unwrap_or_default()
    }

    fn core_env(&self) -> (String, String) {
        self.weak.upgrade().and_then(|runtime| runtime.core_env.get().cloned()).unwrap_or_default()
    }
}

struct RuntimeBrowserConnector;

struct RuntimeBrowserConnection {
    inner: Arc<nx_mcp::Connection>,
}

#[async_trait]
impl BrowserConnection for RuntimeBrowserConnection {
    fn state(&self) -> String {
        self.inner.state().to_owned()
    }

    async fn call(&self, tool: &str, arguments: Value) -> Result<BrowserResult, String> {
        let raw = self.inner.call(tool, arguments).await.map_err(|error| error.0)?;
        let content = raw.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
        let is_error = raw.get("isError").and_then(Value::as_bool).unwrap_or(false);
        Ok(BrowserResult { content, is_error })
    }

    fn retire(&self) {
        self.inner.retire();
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}

impl Connector for RuntimeBrowserConnector {
    fn connection(&self, config: BrowserServerConfig, publish: ServerPublish, log_file: PathBuf) -> Arc<dyn BrowserConnection> {
        let env: BTreeMap<String, String> = config.env.into_iter().collect();
        let inner_config = nx_mcp::config::ServerConfig {
            name: config.name,
            transport: "stdio",
            enabled: true,
            command: config.command,
            args: config.args,
            env,
            cwd: None,
            url: String::new(),
            headers: BTreeMap::new(),
            include: Vec::new(),
            exclude: Vec::new(),
            connect_timeout: config.connect_timeout.as_secs_f64(),
            call_timeout: config.call_timeout.as_secs_f64(),
            ignored: Vec::new(),
            oauth: None,
        };
        let publish: nx_mcp::manager::Publish = Arc::new(move |kind: &str, data: Value| publish(kind, data));
        let inner = nx_mcp::Connection::new(inner_config, publish, log_file, None, "browser");
        Arc::new(RuntimeBrowserConnection { inner })
    }
}

struct NotifyLspTool {
    spec: ToolSpec,
    inner: Arc<dyn Tool>,
    name: String,
    weak: Weak<Runtime>,
}

#[async_trait]
impl Tool for NotifyLspTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn run(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let result = self.inner.run(args.clone(), ctx.clone()).await;
        if let Some(runtime) = self.weak.upgrade() {
            runtime.notify_tool_changed_paths(&self.name, &args, &ctx.workspace);
        }
        result
    }
}

impl Runtime {
    /// Where the browser window and the extension reach this Core.
    pub fn set_core_env(&self, url: &str, token: &str) {
        let _ = self.core_env.set((url.to_owned(), token.to_owned()));
        self.browser().ext.set_core_url(url);
    }

    /// Drive a browser service built elsewhere (tests with a stand-in machine).
    pub fn set_browser(&self, service: Arc<BrowserService>) {
        let _ = self.browser_service.set(service);
    }

    /// Apply changed `[lsp]` settings to the running language servers; starts nothing.
    pub async fn reconcile_lsp(&self) {
        if let Some(manager) = self.lsp_manager.get() {
            manager.reconcile().await;
        }
    }

    /// The two browsers this daemon drives, built on first use.
    pub fn browser(&self) -> Arc<BrowserService> {
        self.browser_service
            .get_or_init(|| {
                let host: Arc<dyn BrowserHost> = Arc::new(RuntimeBrowserHost { weak: self.weak() });
                let home = nx_base::paths::home().unwrap_or_else(|_| nx_base::paths::default_home());
                let machine: Arc<dyn Machine> = Arc::new(LocalMachine {
                    dirs: Dirs::new(home),
                    settings: Arc::new(browser_settings),
                });
                let connector: Arc<dyn Connector> = Arc::new(RuntimeBrowserConnector);
                BrowserService::new(host, machine, connector, |_| Options::default())
            })
            .clone()
    }

    /// Soft yield: wait while the user is active in one of this session's Nexus-browser tabs.
    async fn yield_to_user(&self, service: &Arc<BrowserService>, session_id: &str) -> Result<(), ToolError> {
        let (pause, max) = service.yields();
        let deadline = Instant::now() + Duration::from_secs_f64(max);
        let clock = service.nexus.options().clock.clone();
        let mut waiting: Option<String> = None;
        let outcome = loop {
            let Some(target) = service.user_active(session_id) else { break Ok(()) };
            if waiting.as_deref() != Some(target.as_str()) {
                if let Some(old) = waiting.take() {
                    service.publish_yield(&old, session_id, "idle");
                }
                service.publish_yield(&target, session_id, "waiting");
                waiting = Some(target.clone());
            }
            let now = clock();
            let last = service.last_input(&target).filter(|value| *value != 0.0).unwrap_or(now);
            let left = pause - (now - last);
            let remaining = deadline.saturating_duration_since(Instant::now()).as_secs_f64();
            if Instant::now() >= deadline {
                break Err(ToolError::new(format!(
                    "the user has been actively using this Nexus browser tab for over {} s, so the action did \
                     not run. Ask them in chat or try again when they pause.",
                    format_g(max)
                )));
            }
            let delay = 0.02_f64.max(left.min(0.2).min(remaining));
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
        };
        if let Some(old) = waiting {
            service.publish_yield(&old, session_id, "idle");
        }
        outcome
    }

    /// `_browser_call`: run one browser tool, preserving screenshots as artifacts.
    pub async fn browser_call(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        _call_id: Option<&str>,
    ) -> CoreResult<ToolOutput> {
        let saver = MediaSaver::new(self, session_id, &format!("{}/{}", browser::SERVER, tool));
        let service = self.browser();
        let before = service.uses(session_id);
        let chosen = match args.get(browser::BROWSER_ARG) {
            Some(value) if truthy(value) => value.as_str().unwrap_or("\0").to_owned(),
            _ => browser::NEXUS.to_owned(),
        };
        if tool == browser::EXEC && chosen == browser::NEXUS {
            self.yield_to_user(&service, session_id).await.map_err(|error| CoreError::Tool(error.0))?;
        }
        let runtime = self.shared();
        let sid = session_id.to_owned();
        let called = service
            .call(session_id, tool, args, move |which: &str| {
                let messages = runtime.store.peek(|db| db.messages(&sid)).unwrap_or_default();
                runtime.used_browser(&messages, which)
            })
            .await;
        let (result, notice) = match called {
            Ok(found) => found,
            Err(browser::BrowserError::Timeout) => {
                return Err(CoreError::Tool(browser::error_summary(tool, "timed out")));
            }
            Err(browser::BrowserError::TabBusy(message))
            | Err(browser::BrowserError::ChromeUnreachable(message)) => {
                return Err(CoreError::Tool(message));
            }
            Err(browser::BrowserError::Unavailable(message)) => {
                let fenced = bridge::fence_from(
                    &browser::scrub(&message),
                    browser::SERVER,
                    "tool-error",
                    2000,
                    browser::FENCE_SOURCE,
                );
                return Err(CoreError::Tool(format!(
                    "{fenced}\nThe next browser call starts browser-use again, with no tabs or variables."
                )));
            }
            Err(other) => return Err(CoreError::Tool(other.to_string())),
        };
        if service.uses(session_id) != before {
            self.publish_browser(session_id);
        }
        let payload = json!({"is_error": result.is_error, "content": result.content});
        let save = |data: &str, mime: &str, kind: &str| saver.save(data, mime, kind);
        let save_ref: bridge::Save<'_> = &save;
        let (mut text, is_error) = bridge::convert_result(&payload, browser::SERVER, Some(save_ref), browser::FENCE_SOURCE);
        text = browser::scrub(&text);
        if is_error {
            text = format!("{}\n{text}", browser::error_summary(tool, &text));
        }
        if let Some(notice) = notice.filter(|notice| !notice.is_empty()) {
            text = format!("{notice}\n{text}");
        }
        let media = saver.take_media();
        if is_error {
            return Err(CoreError::Tool(text));
        }
        if media.is_empty() {
            Ok(ToolOutput::from(text))
        } else {
            Ok(ToolOutput { text, media, ..ToolOutput::default() })
        }
    }

    fn session_title(&self, session_id: &str) -> String {
        self.store
            .peek(|db| db.session(session_id))
            .ok()
            .flatten()
            .map(|session| session.title)
            .unwrap_or_default()
    }

    /// `_comment_receiver`: the topmost existing, non-archived ancestor of a tab's owner.
    pub(crate) fn comment_receiver(&self, owner: &str) -> String {
        let mut chain: Vec<Session> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut current: Option<String> = Some(owner.to_owned());
        while let Some(id) = current.take().filter(|id| seen.insert(id.clone())) {
            let Some(session) = self.store.peek(|db| db.session(&id)).ok().flatten() else { break };
            current = session.parent_id.clone();
            chain.push(session);
        }
        for session in chain.into_iter().rev() {
            if session.archived == 0 {
                return session.id;
            }
        }
        owner.to_owned()
    }

    /// A point-and-comment post from the Nexus extension: one user message, origin `browser`, to the root of
    /// the tree that owns the page.
    pub fn browser_comment(&self, body: &Value) -> CoreResult<Value> {
        let (target, parts, images) = nx_browser::ext::comment_message(body, None).map_err(CoreError::Invalid)?;
        let Some(owner) = self.browser().owner_of_target(&target) else {
            return Err(CoreError::NotFound("no session owns that tab".into()));
        };
        let sid = self.comment_receiver(&owner);
        let (parts, images) = if sid != owner {
            let title = self.session_title(&owner);
            let (_, parts, images) =
                nx_browser::ext::comment_message(body, Some(&title)).map_err(CoreError::Invalid)?;
            (parts, images)
        } else {
            (parts, images)
        };
        let busy = self.has_turn(&sid);
        let mode = if busy { "queue" } else { "send" };
        let images = if images.is_empty() { Value::Null } else { Value::Array(images) };
        let result = self.prompt(
            &sid,
            Prompt {
                text: String::new(),
                images,
                parts: Some(parts),
                mode: Some(mode.to_owned()),
                via: Some(nx_browser::ext::ORIGIN.to_owned()),
                ..Prompt::default()
            },
        )?;
        let mut out = Map::new();
        out.insert("session_id".into(), Value::String(sid));
        if let Some(map) = result.as_object() {
            for (key, value) in map {
                out.insert(key.clone(), value.clone());
            }
        }
        Ok(Value::Object(out))
    }

    /// What switching the model or agent would do to the prompt cache.
    pub fn switch_cost(&self, session_id: &str, model: Option<&str>, agent: Option<&str>) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let current = self.session_json(&session)?;
        let current_model = current.get("model").and_then(Value::as_str).unwrap_or_default().to_owned();
        let mut reasons = Vec::new();
        if let Some(model) = model {
            if !model.is_empty() {
                crate::preferences::check_provider(model)?;
            }
            let target = (!model.is_empty()).then_some(model);
            if let Some(target) = target.filter(|target| *target != current_model) {
                reasons.push(format!("model {current_model} -> {target}: the provider caches the prefix per model"));
            } else if target.is_none() && current.get("model_source").and_then(Value::as_str) == Some("session") {
                reasons.push(
                    "model returns to the agent's choice: the provider caches the prefix per model".to_owned(),
                );
            }
        }
        if let Some(agent) = agent.filter(|agent| *agent != session.agent.as_str()) {
            reasons.push(format!(
                "agent {} -> {agent}: the system prompt and tool definitions come first in the request, so \
                 everything after them is a new prefix",
                session.agent
            ));
        }
        let turns = self.read_db(|db| db.turns_for_session(session_id))?;
        let mut found: Option<(i64, i64)> = None;
        'outer: for turn in turns.iter().rev() {
            let Some(id) = turn["id"].as_str() else { continue };
            let requests = self.read_db(|db| db.requests_for_turn(id))?;
            for request in requests.iter().rev() {
                if let Some(input) = request["usage"]["input"].as_i64() {
                    let cached = request["usage"]["cached"].as_i64().unwrap_or(0);
                    found = Some((input, cached));
                    break 'outer;
                }
            }
        }
        let cached = found.map(|(_, cached)| cached);
        let input = found.map(|(input, _)| input);
        let cache_lost = !reasons.is_empty() && cached.unwrap_or(0) != 0;
        Ok(json!({
            "session_id": session_id,
            "cache_lost": cache_lost,
            "reasons": reasons,
            "cached_tokens": cached,
            "input_tokens": input,
        }))
    }

    /// `_context_parts`: estimated tokens of the next request body by category.
    pub(crate) fn context_parts(body: &Value, snapshot: &Value) -> Value {
        let empty = Value::Object(Map::new());
        let file = snapshot.get("instruction_file").filter(|value| truthy(value)).unwrap_or(&empty);
        let system = match body.get("instructions") {
            Some(Value::String(text)) => text.clone(),
            _ => match body.get("system") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Array(blocks)) => blocks
                    .iter()
                    .filter_map(Value::as_object)
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<String>(),
                _ => snapshot.get("system_prompt").and_then(Value::as_str).unwrap_or("").to_owned(),
            },
        };
        let content = file
            .get("content")
            .filter(|value| truthy(value))
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()));
        let file_tokens = est(&content);
        let mut parts = Map::new();
        parts.insert("instructions".into(), json!(std::cmp::max(0, est_text(&system) - file_tokens)));
        parts.insert("instruction_file".into(), json!(file_tokens));
        let tools = body
            .get("tools")
            .filter(|value| truthy(value))
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let mut tools_tokens = est(&tools);
        parts.insert("tools".into(), json!(tools_tokens));
        let definitions = snapshot.get("tool_definitions").filter(|value| truthy(value)).unwrap_or(&empty);
        let groups: [(&str, Vec<String>); 2] = [
            ("skills", vec![SKILL_TOOL.to_owned()]),
            ("mcp", nx_mcp::MCP_TOOLS.iter().map(|name| (*name).to_owned()).collect()),
        ];
        for (key, names) in groups {
            let present: Vec<&Value> = names.iter().filter_map(|name| definitions.get(name)).collect();
            if !present.is_empty() {
                let rows: Vec<Value> = present
                    .iter()
                    .map(|definition| {
                        Value::Array(vec![
                            definition.get("description").cloned().unwrap_or(Value::Null),
                            definition.get("parameters").cloned().unwrap_or(Value::Null),
                        ])
                    })
                    .collect();
                let tokens = est(&Value::Array(rows));
                parts.insert(key.into(), json!(tokens));
                tools_tokens = std::cmp::max(0, tools_tokens - tokens);
                parts.insert("tools".into(), json!(tools_tokens));
            }
        }
        let total = budget(body, None, None).get("used").and_then(Value::as_i64).unwrap_or(0);
        let sum: i64 = parts.values().filter_map(Value::as_i64).sum();
        let history = std::cmp::max(0, total - sum);
        let tool_history =
            std::cmp::min(history, i64::try_from(tool_history_tokens(body)).unwrap_or(i64::MAX));
        parts.insert("tool_history".into(), json!(tool_history));
        parts.insert("conversation".into(), json!(history - tool_history));
        parts.insert("messages".into(), json!(history));
        Value::Object(parts)
    }

    /// `_context_stats`: session-wide counts and provenance for the context popover.
    fn context_stats(&self, session_id: &str, model: &str) -> CoreResult<Value> {
        let counts = self.read_db(|db| db.session_counts(session_id))?;
        let ledger = self.read_db(|db| db.session_usage(session_id))?;
        let requests: i64 = ledger["models"]
            .as_object()
            .into_iter()
            .flat_map(|models| models.values())
            .map(|row| row.get("requests").and_then(Value::as_i64).unwrap_or(0))
            .sum();
        let session = self.session(session_id)?;
        Ok(json!({
            "turns": counts.get("turns").cloned().unwrap_or(Value::Null),
            "tool_calls": counts.get("tool_calls").cloned().unwrap_or(Value::Null),
            "requests": requests,
            "created": session.created,
            "model": model,
            "usage_since": ledger.get("since").cloned().unwrap_or(Value::Null),
        }))
    }

    /// `context()` plus `used`, `window` and `exact`; `breakdown` adds estimates and session stats.
    pub async fn context_usage(&self, session_id: &str, summary: bool, breakdown: bool) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let stored = self.read_db(|db| db.snapshot(session_id))?;
        let has_snapshot = stored.is_some();
        if summary && !breakdown && session.kind != "manager" && has_snapshot {
            let model = self.session_json(&session)?.get("model").and_then(Value::as_str).unwrap_or_default().to_owned();
            if let Some(measured) = self.measured_input(session_id, &model)?
                && !matches!(model.split('/').next(), Some("claude-code" | "agy"))
            {
                let window = self.window_for(&model).await;
                return Ok(json!({"used": measured, "window": window, "exact": true}));
            }
        }
        let snapshot = if session.kind == "manager" {
            stored.unwrap_or_else(|| Value::Object(Map::new()))
        } else {
            match stored {
                Some(snapshot) => snapshot,
                None => self.snapshot_for(&session)?,
            }
        };
        let body = self.context(session_id)?;
        let model = self.session_json(&session)?.get("model").and_then(Value::as_str).unwrap_or_default().to_owned();
        let measured = self.measured_input(session_id, &model)?;
        let mut extra = Map::new();
        if breakdown {
            let parts = Self::context_parts(&body, &snapshot);
            let stats = self.context_stats(session_id, &model)?;
            extra.insert("parts".into(), parts);
            extra.insert("parts_exact".into(), Value::Bool(false));
            extra.insert("stats".into(), stats);
        }
        let mut out = body
            .as_object()
            .cloned()
            .ok_or_else(|| invalid("provider body must be an object"))?;
        if body.get("backend").and_then(Value::as_str) == Some("external-cli") {
            extend_object(
                &mut out,
                &json!({"used": Value::Null, "window": Value::Null, "exact": false, "context_complete": false}),
            );
            extend_object(&mut out, &Value::Object(extra));
            return Ok(Value::Object(out));
        }
        let window = self.window_for(&model).await;
        extend_object(&mut out, &budget(&body, window, measured));
        extend_object(&mut out, &Value::Object(extra));
        Ok(Value::Object(out))
    }

    /// The request a new session would send first; same planning as `create_session`, nothing stored.
    #[allow(clippy::too_many_arguments)]
    pub async fn draft_context(
        &self,
        project: &Project,
        model: Option<&str>,
        effort: Option<&str>,
        agent: Option<&str>,
        disabled_tools: Option<&[String]>,
        directory: Option<&str>,
        worktree: bool,
    ) -> CoreResult<Value> {
        let disabled: Vec<String> = match disabled_tools {
            Some(names) => names.to_vec(),
            None => strings(&config_values()?["tools"]["disabled"]),
        };
        let disabled_set: HashSet<String> = disabled.into_iter().collect();
        self.connect_mcp(project, &disabled_set).await;
        let directory_path = directory.filter(|value| !value.is_empty()).unwrap_or(project.path.as_str());
        let offer = nx_files::worktrees::start_offer(Path::new(directory_path))
            .await
            .map_err(|error| invalid(error.to_string()))?;
        let worktree = worktree && offer.get("available").is_some_and(truthy);
        let fields = NewSession {
            model: model.map(str::to_owned),
            permission: None,
            effort: effort.map(str::to_owned),
            agent: agent.map(str::to_owned),
            parent: None,
            disabled_tools: disabled_tools.map(|names| names.to_vec()),
            directory: directory.map(str::to_owned),
            worktree,
            ..NewSession::default()
        };
        let plan = self.plan_session(project, &fields)?;
        let snapshot = plan.get("snapshot").cloned().unwrap_or(Value::Null);
        let spec_model = snapshot["agent"]["model"].as_str().filter(|value| !value.is_empty());
        let reference: Option<String> = plan
            .get("model")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or(spec_model)
            .map(str::to_owned);
        let (provider, model_id) = match &reference {
            Some(reference) => {
                let (provider, model_id) = self.provider_for(reference)?;
                (Some(provider), model_id)
            }
            None => (None, String::new()),
        };
        let reasoning_effort = plan
            .get("effort")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or_else(|| snapshot["agent"]["effort"].as_str().filter(|value| !value.is_empty()))
            .map(str::to_owned);
        let instructions = snapshot["system_prompt"].as_str().unwrap_or_default().to_owned();
        let tools: Vec<ToolSpec> = snapshot
            .get("tool_definitions")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|definitions| definitions.iter())
            .map(|(name, definition)| ToolSpec {
                name: name.clone(),
                description: definition.get("description").and_then(Value::as_str).unwrap_or_default().to_owned(),
                parameters: definition.get("parameters").cloned().unwrap_or(Value::Null),
            })
            .collect();
        let request = Request {
            model: model_id,
            instructions,
            messages: Vec::new(),
            tools,
            reasoning_effort,
            ..Request::default()
        };
        let window = match &reference {
            Some(reference) => self.window_for(reference).await,
            None => None,
        };
        let reference_view = reference.clone();
        let plan_view = plan.clone();
        let offer_view = offer.clone();
        let disabled_view = disabled_set.clone();
        tokio::task::spawn_blocking(move || {
            Self::draft_view(
                provider,
                &request,
                window,
                reference_view.as_deref(),
                &plan_view,
                &offer_view,
                worktree,
                &disabled_view,
            )
        })
        .await
        .map_err(internal)?
    }

    #[allow(clippy::too_many_arguments)]
    fn draft_view(
        provider: Option<Arc<dyn Provider>>,
        request: &Request,
        window: Option<i64>,
        reference: Option<&str>,
        plan: &Value,
        offer: &Value,
        worktree: bool,
        disabled: &HashSet<String>,
    ) -> CoreResult<Value> {
        let snapshot = plan.get("snapshot").cloned().unwrap_or(Value::Null);
        let body = match provider {
            Some(provider) => provider.body(request).map_err(CoreError::from)?,
            None => {
                let tools: Vec<Value> = request
                    .tools
                    .iter()
                    .map(|tool| json!({"name": tool.name, "description": tool.description, "parameters": tool.parameters}))
                    .collect();
                json!({"instructions": request.instructions, "tools": tools})
            }
        };
        let file = snapshot.get("instruction_file").cloned().unwrap_or(Value::Null);
        let mut parts = Map::new();
        parts.insert("instructions".into(), json!(est_text(&request.instructions)));
        let tool_rows: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                Value::Array(vec![
                    Value::String(tool.name.clone()),
                    Value::String(tool.description.clone()),
                    tool.parameters.clone(),
                ])
            })
            .collect();
        parts.insert("tools".into(), json!(est(&Value::Array(tool_rows))));
        let content = file
            .get("content")
            .filter(|value| truthy(value))
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()));
        parts.insert("instruction_file".into(), json!(est(&content)));
        let definitions = snapshot
            .get("tool_definitions")
            .filter(|value| truthy(value))
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let groups: [(&str, Vec<String>); 2] = [
            ("skills", vec![SKILL_TOOL.to_owned()]),
            ("mcp", nx_mcp::MCP_TOOLS.iter().map(|name| (*name).to_owned()).collect()),
        ];
        for (key, names) in groups {
            let present: Vec<&Value> = names.iter().filter_map(|name| definitions.get(name)).collect();
            if !present.is_empty() {
                let rows: Vec<Value> = present
                    .iter()
                    .map(|definition| {
                        Value::Array(vec![
                            definition.get("description").cloned().unwrap_or(Value::Null),
                            definition.get("parameters").cloned().unwrap_or(Value::Null),
                        ])
                    })
                    .collect();
                parts.insert(key.into(), json!(est(&Value::Array(rows))));
            }
        }
        if worktree {
            parts.insert("worktree".into(), json!(est_text(&crate::sessions::worktree_notice(offer))));
        }
        let mut info = Map::new();
        for (name, definition) in definitions.as_object().into_iter().flatten() {
            info.insert(
                name.clone(),
                json!({"description": definition.get("description").cloned().unwrap_or(Value::Null)}),
            );
        }
        let (skills, servers) = crate::sessions::switches(&snapshot, disabled, false);
        let mut details = Self::draft_details(&snapshot);
        if let Some(reference) = reference.filter(|value| !value.is_empty()) {
            let claude = reference.split_once('/').is_some_and(|(provider, _)| {
                matches!(nx_llm::accounts::find_base(provider), Ok(Some(base)) if base == "claude")
            });
            if claude {
                let prompt = nx_llm::anthropic::compatibility_prompt(
                    snapshot["system_prompt"].as_str().unwrap_or_default(),
                );
                if let Some(map) = details.as_object_mut() {
                    map.insert("system_prompt".into(), Value::String(prompt.clone()));
                }
                parts.insert("instructions".into(), json!(est_text(&prompt)));
            }
        }
        let mut out = body
            .as_object()
            .cloned()
            .ok_or_else(|| invalid("provider body must be an object"))?;
        extend_object(&mut out, &budget(&body, window, None));
        let mut extra = Map::new();
        extra.insert(
            "model".into(),
            reference.map(|value| Value::String(value.to_owned())).unwrap_or(Value::Null),
        );
        extra.insert("agent".into(), plan.get("agent").cloned().unwrap_or(Value::Null));
        extra.insert("parts".into(), Value::Object(parts));
        extra.insert("details".into(), details);
        extra.insert("snapshot".into(), snapshots::summary(&snapshot));
        extra.insert("tool_info".into(), Value::Object(info));
        extra.insert("tools".into(), snapshot.get("tools").cloned().unwrap_or(Value::Null));
        extra.insert("skills".into(), Value::Array(skills));
        extra.insert("mcp".into(), Value::Array(servers));
        extra.insert(
            "session".into(),
            json!({
                "model": plan.get("model").cloned().unwrap_or(Value::Null),
                "effort": plan.get("effort").cloned().unwrap_or(Value::Null),
            }),
        );
        let mut worktree_entry = offer.as_object().cloned().unwrap_or_default();
        worktree_entry.insert("on".into(), Value::Bool(worktree));
        if offer.get("available").is_some_and(truthy) {
            worktree_entry.insert("notice".into(), Value::String(crate::sessions::worktree_notice(offer)));
        }
        extra.insert("worktree".into(), Value::Object(worktree_entry));
        if worktree {
            extra.insert("notice".into(), Value::String(crate::sessions::worktree_notice(offer)));
        }
        for (key, value) in extra {
            out.insert(key, value);
        }
        Ok(Value::Object(out))
    }

    /// `_draft_details`: the per-section text of a draft's starting context.
    fn draft_details(snapshot: &Value) -> Value {
        let file = snapshot.get("instruction_file").cloned().unwrap_or(Value::Null);
        let mut instruction = Map::new();
        for key in ["path", "status", "bytes", "content", "error"] {
            instruction.insert(key.into(), file.get(key).cloned().unwrap_or(Value::Null));
        }
        let tools: Map<String, Value> = snapshot
            .get("tool_definitions")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|definitions| definitions.iter())
            .map(|(name, definition)| {
                (
                    name.clone(),
                    json!({
                        "description": definition.get("description").cloned().unwrap_or(Value::Null),
                        "parameters": definition.get("parameters").cloned().unwrap_or(Value::Null),
                    }),
                )
            })
            .collect();
        let skills: Vec<Value> = snapshot
            .get("skills")
            .and_then(|book| book.get("items"))
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|items| items.iter())
            .map(|(name, record)| {
                json!({
                    "name": name,
                    "description": record.get("description").cloned().unwrap_or(Value::Null),
                    "scope": record.get("scope").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        let mut out = Map::new();
        out.insert(
            "system_prompt".into(),
            snapshot.get("system_prompt").cloned().unwrap_or(Value::String(String::new())),
        );
        out.insert("instruction_file".into(), Value::Object(instruction));
        out.insert("tools".into(), Value::Object(tools));
        out.insert("skills".into(), Value::Array(skills));
        out.insert(
            "mcp_listing".into(),
            Value::String(snapshot.get("mcp").and_then(|mcp| mcp.get("listing")).and_then(Value::as_str).unwrap_or("").to_owned()),
        );
        Value::Object(out)
    }

    /// Unknown catalog models are treated as image-capable; explicit external CLI backends are not.
    pub async fn image_input(&self, reference: &str) -> bool {
        if matches!(reference.split('/').next(), Some("claude-code" | "agy")) {
            return false;
        }
        nx_llm::catalog::image_input(reference).await
    }

    /// Whether the cached catalog lists this model; unknown or unreadable catalogs count as listed.
    #[allow(dead_code, reason = "ported helper; sessions.rs has its own listed_in_catalog")]
    pub(crate) fn in_catalog(reference: &str) -> bool {
        let Ok((provider, model)) = nx_llm::hub::split_ref(reference) else { return true };
        let Some(path) = nx_llm::catalog::cache_path() else { return true };
        let Ok(raw) = std::fs::read(path) else { return true };
        let Ok(data) = serde_json::from_slice::<Value>(&raw) else { return true };
        let models = nx_llm::catalog::models_for(&data, &provider);
        models.is_empty() || models.iter().any(|item| item.id == model)
    }

    /// The language-server manager, constructed on first use; off unless `[lsp] enabled` is true.
    pub fn lsp(&self) -> Arc<nx_lsp::LspManager> {
        self.lsp_manager
            .get_or_init(|| {
                let config = ConfigFile::user().unwrap_or_else(|_| {
                    ConfigFile::new(
                        nx_base::paths::home()
                            .unwrap_or_else(|_| nx_base::paths::default_home())
                            .join("config.toml"),
                    )
                });
                nx_lsp::manager_with_watches(nx_lsp::ManagerOptions::new(Arc::new(config)))
            })
            .clone()
    }

    /// The kernel-only `lsp` function, bound to the calling session's directory and read rules.
    pub(crate) fn lsp_tool(&self, session_id: &str) -> Arc<dyn Tool> {
        let weak = self.weak();
        let session_id = session_id.to_owned();
        Arc::new(nx_types::FnTool {
            spec: ToolSpec {
                name: "lsp".into(),
                description: "Kernel-only code lookup.".into(),
                parameters: json!({"type": "object"}),
            },
            run: Box::new(move |args, ctx| {
                let weak = weak.clone();
                let session_id = session_id.clone();
                async move {
                    let runtime = weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                    runtime.lsp_call(&session_id, &ctx.workspace, &args).await
                }
                .boxed()
            }),
        })
    }

    async fn lsp_call(&self, session_id: &str, workspace: &Path, args: &Value) -> Result<ToolOutput, ToolError> {
        let session = self.session(session_id).map_err(|error| ToolError::new(error.to_string()))?;
        let snapshot = self.snapshot_for(&session).map_err(|error| ToolError::new(error.to_string()))?;
        if !effective_tool_names(&snapshot, &session, None).iter().any(|name| name == "read") {
            let value = json!({
                "status": "unavailable",
                "server": Value::Null,
                "items": [],
                "total": 0,
                "note": "lsp needs the read tool, which is off for this session",
            });
            return serde_json::to_string(&value).map(ToolOutput::from).map_err(|error| ToolError::new(error.to_string()));
        }
        let runtime = self.shared();
        let read_session = session.clone();
        let read_action: nx_lsp::ReadAction = Arc::new(move |path: &Path| {
            let args = json!({"path": path.to_string_lossy()});
            match runtime.permission_verdict(&read_session, "read", &args) {
                None => "allow".to_owned(),
                Some(verdict) => verdict.action.as_str().to_owned(),
            }
        });
        let result = nx_lsp::lookup(&self.lsp(), workspace, args, read_action).await?;
        serde_json::to_string(&result)
            .map(ToolOutput::from)
            .map_err(|error| ToolError::new(error.to_string()))
    }

    /// Wrap edit/write/patch so completed changes are forwarded to running language servers.
    pub(crate) fn notify_lsp_tool(&self, name: &str, inner: Arc<dyn Tool>) -> Arc<dyn Tool> {
        Arc::new(NotifyLspTool { spec: inner.spec().clone(), inner, name: name.to_owned(), weak: self.weak() })
    }

    /// `_tool_changed_paths`: resolved paths an edit/write/patch call touched, only after LSP was built.
    pub(crate) fn tool_changed_paths(&self, name: &str, args: &Value, workspace: &Path) -> Vec<PathBuf> {
        if self.lsp_manager.get().is_none() {
            return Vec::new();
        }
        let mut paths = Vec::new();
        if (name == "edit" || name == "write")
            && let Some(raw) = args.get("path").and_then(Value::as_str).filter(|value| !value.is_empty())
        {
            paths.push(nx_types::resolve_path(&workspace.join(raw)));
        } else if name == "patch"
            && let Some(text) = args.get("patch").and_then(Value::as_str)
        {
            let ops = nx_tools::patch::parse_patch(text).unwrap_or_default();
            for (path, move_to) in ops {
                paths.push(nx_types::resolve_path(&workspace.join(path)));
                if let Some(move_to) = move_to.as_deref().filter(|value| !value.is_empty()) {
                    paths.push(nx_types::resolve_path(&workspace.join(move_to)));
                }
            }
        }
        paths
    }

    /// `_notify_lsp_paths`: tell the manager about changed files in the background.
    pub(crate) fn notify_lsp_paths(&self, paths: Vec<PathBuf>) {
        let Some(manager) = self.lsp_manager.get().cloned() else { return };
        if paths.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let task = handle.spawn(async move {
            let _ = manager.note_changed(&paths).await;
        });
        let mut state = self.state();
        state.background.retain(|handle| !handle.is_finished());
        state.background.push(task);
    }

    fn notify_tool_changed_paths(&self, name: &str, args: &Value, workspace: &Path) {
        let paths = self.tool_changed_paths(name, args, workspace);
        if paths.is_empty() {
            return;
        }
        self.notify_lsp_paths(paths);
    }
}
