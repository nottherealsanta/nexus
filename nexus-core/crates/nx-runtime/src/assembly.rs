//! Agent assembly (`_agent`): the loop bound to one session's frozen snapshot and its current switches.
//!
//! A tool this build cannot run yet keeps its frozen definition (the request prefix must not change) and
//! returns an error saying so.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::FutureExt;
use indexmap::IndexMap;
use nx_config::agents as agents_;
use nx_config::hooks::{HookRunner, config_hooks};
use nx_types::{
    CoreError, CoreResult, Message, Provider, Session, Tool, ToolCall, ToolContext, ToolError, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};

use crate::Runtime;
use crate::agent_loop::{Agent, MAX_STEPS};
use crate::registry::effective_tool_names;

const FORK_MAX_STEPS: u64 = 16;
const FORK_MAX_CALLS: usize = 100;
const SCOUT_MAX_CALLS: usize = 150;
const FORK_MAX_SECONDS: f64 = 180.0;
const BTW_MAX_STEPS: u64 = 20;
const BTW_MAX_CALLS: usize = 10;
const BTW_MAX_SECONDS: f64 = 120.0;

/// The messages of the newest request, for tools that look back at the context.
pub(crate) type LiveMessages = Arc<Mutex<Vec<Message>>>;

pub(crate) struct Built {
    pub agent: Agent,
    pub builtin_lsp: bool,
}

/// `provider_for`, replaceable for scripted tests.
pub type Providers = Arc<dyn Fn(&str) -> Option<(Arc<dyn Provider>, String)> + Send + Sync>;

/// A fallback model reference, its provider and the bare model id.
pub(crate) type FallbackModel = (String, Arc<dyn Provider>, String);

/// The `[web]` and Cargo settings the built-in tools read.
pub(crate) struct ConfigSettings;

fn config_values() -> Value {
    match nx_config::ConfigFile::user().and_then(|c| c.read()) {
        Ok(mut read) => read["values"].take(),
        Err(error) => {
            tracing::warn!("reading the configuration failed: {error}");
            Value::Null
        }
    }
}

pub(crate) fn config_value(section: &str, key: &str) -> Value {
    config_values()[section][key].take()
}

impl nx_tools::Settings for ConfigSettings {
    fn web_fetch_timeout_s(&self) -> f64 {
        config_value("web", "fetch_timeout_s").as_f64().unwrap_or(20.0)
    }
    fn web_search_url(&self) -> String {
        config_value("web", "search_url")
            .as_str()
            .map_or_else(|| nx_tools::DefaultSettings.web_search_url(), str::to_owned)
    }
    fn cargo_env(&self, workspace: &Path) -> Vec<(String, String)> {
        nx_files::cargo_env::extra_env(workspace, || config_value("builds", "shared_cargo").as_bool() != Some(false))
    }
}

/// A tool built from a closure, under the snapshot's definition.
fn bound<F, Fut>(spec: ToolSpec, run: F) -> Arc<dyn Tool>
where
    F: Fn(Value, ToolContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<ToolOutput, ToolError>> + Send + 'static,
{
    Arc::new(nx_types::FnTool { spec, run: Box::new(move |args, ctx| run(args, ctx).boxed()) })
}

fn unavailable(spec: ToolSpec) -> Arc<dyn Tool> {
    let name = spec.name.clone();
    bound(spec, move |_, _| {
        let error = ToolError(format!("the {name} tool is not available in this build of Nexus yet"));
        async move { Err(error) }
    })
}

struct CodeTool {
    spec: ToolSpec,
    runtime: std::sync::Weak<Runtime>,
    session_id: String,
    isolated: bool,
    manager: bool,
    tools: Vec<Arc<dyn Tool>>,
    kernel_tools: Vec<Arc<dyn Tool>>,
    builtin_lsp: bool,
}

#[async_trait]
impl Tool for CodeTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn run(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let gone = || ToolError::new("the daemon is shutting down");
        let runtime = self.runtime.upgrade().ok_or_else(gone)?;
        let (weak, session_id, builtin_lsp) = (self.runtime.clone(), self.session_id.clone(), self.builtin_lsp);
        let manager = self.manager;
        let approve: nx_tools::kernels::Approve = Arc::new(move |call: ToolCall, args: Value| {
            let (weak, session_id) = (weak.clone(), session_id.clone());
            async move {
                if manager {
                    // Manager nested calls enforce their own gate (risk and permission confirmation).
                    return Ok(true);
                }
                match weak.upgrade() {
                    Some(runtime) => runtime.approve(&session_id, &call, &args, builtin_lsp).await,
                    None => Ok(false),
                }
            }
            .boxed()
        });
        let (bus, session_id) = (runtime.bus.clone(), self.session_id.clone());
        let publish: nx_tools::kernels::Publish = Arc::new(move |kind: &str, data: Value| {
            let to = nx_types::Publish::session(&session_id);
            if let Err(error) = nx_types::EventSink::publish(&bus, kind, data, to) {
                tracing::warn!("publishing {kind} failed: {error}");
            }
        });
        let session = runtime.session(&self.session_id).map_err(|e| ToolError::new(e.message().to_owned()))?;
        let tree = runtime.shared_store_root(&session).map_err(|e| ToolError::new(e.message().to_owned()))?;
        let run = nx_tools::kernels::Run {
            root: self.session_id.clone(),
            caller: self.session_id.clone(),
            tree: tree.id,
            tree_created: tree.created,
            ctx,
            tools: self.tools.clone(),
            approve,
            publish,
            isolated: self.isolated,
            kernel_tools: self.kernel_tools.clone(),
        };
        runtime.kernels.run(args, run).await
    }
}

impl Runtime {
    /// Replace how model refs become providers (scripted tests); `None` from it falls through to the hub.
    pub fn set_providers(&self, providers: Providers) {
        let _ = self.providers.set(providers);
    }

    pub(crate) fn provider_for(&self, reference: &str) -> CoreResult<(Arc<dyn Provider>, String)> {
        if let Some(found) = self.providers.get().and_then(|providers| providers(reference)) {
            return Ok(found);
        }
        nx_llm::hub::provider_for(reference, &|_| None).map_err(|e| CoreError::Upstream(e.message))
    }

    pub(crate) fn root(&self, session: &Session) -> CoreResult<Session> {
        let mut root = session.clone();
        let mut seen = std::collections::HashSet::new();
        while let Some(parent) = root.parent_id.clone().filter(|_| seen.insert(root.id.clone())) {
            root = self.session(&parent)?;
        }
        Ok(root)
    }

    /// The `provider/model` ref the session runs with now, as `agent` resolves it.
    pub(crate) fn model_ref(&self, session_id: &str) -> CoreResult<Option<String>> {
        let Some(session) = self.store.db().session(session_id)? else { return Ok(None) };
        let snapshot = self.snapshot_for(&session)?;
        Ok(Some(self.resolve_model(&session, &snapshot["agent"])?.0))
    }

    pub(crate) fn effort_for(&self, session_id: &str, reference: &str) -> CoreResult<Option<String>> {
        let session = self.session(session_id)?;
        let snapshot = self.snapshot_for(&session)?;
        Ok(Runtime::resolve_effort(&session, &snapshot, reference).0)
    }

    /// Rebind explicit changes at dispatch boundaries, never within a running call. Returns `builtin_lsp`.
    pub(crate) fn refresh_call(&self, active: &mut Agent, session_id: &str, live: &LiveMessages) -> CoreResult<bool> {
        self.apply_pending_directory(session_id)?; // a queued move lands between calls, not inside one
        let Built { agent: updated, builtin_lsp } = self.agent(&self.session(session_id)?, live)?;
        // While a fallback runs the turn, keep it unless the user changed the session's model.
        if active.fallback_from.as_deref() != Some(updated.model_ref.as_str()) {
            active.provider = updated.provider;
            active.model = updated.model;
            active.model_ref = updated.model_ref;
            active.fallback_models = updated.fallback_models;
            active.reasoning_effort = updated.reasoning_effort;
            active.model_efforts = updated.model_efforts;
        }
        active.workspace = updated.workspace;
        active.tools = updated.tools;
        active.nested_tools = updated.nested_tools;
        active.instructions = updated.instructions;
        active.file_lock = updated.file_lock;
        active.cwd_changed = updated.cwd_changed;
        Ok(builtin_lsp)
    }

    /// The agent of a session, without its history (`refresh_call` keeps the running one's).
    pub(crate) fn agent(&self, session: &Session, live: &LiveMessages) -> CoreResult<Built> {
        if session.kind == "manager" {
            return crate::manager_turn::build(self, session, live);
        }
        if session.kind == "chat" {
            return crate::channel_turn::build(self, session, live);
        }
        let snapshot = self.snapshot_for(session)?;
        let spec = &snapshot["agent"];
        let reference = self.resolve_model(session, spec)?.0;
        if reference.is_empty() {
            return Err(CoreError::Invalid("no model selected; choose one first".into()));
        }
        if nx_workers::registry::external(&reference) {
            return Err(CoreError::Internal(
                "external worker sessions run through Runtime::external_agent, not the Nexus agent loop".into(),
            ));
        }
        let (provider, model) = self.provider_for(&reference)?;
        let fallback_models = self.fallback_models_for(&snapshot, &reference)?;
        let names = effective_tool_names(&snapshot, session, None);
        let definitions = &snapshot["tool_definitions"];
        let missing: Vec<&str> =
            names.iter().filter(|n| definitions[n.as_str()].is_null()).map(String::as_str).collect();
        if !missing.is_empty() {
            return Err(CoreError::Invalid(format!(
                "session snapshot is missing definitions for: {}; switch the agent or clear the tool switch that \
                 re-enabled them",
                missing.join(", ")
            )));
        }
        let workspace = PathBuf::from(&session.directory);
        let starting = snapshot["directory"].as_str().unwrap_or(&session.directory);
        let cwd_changed = nx_types::resolve_path(&workspace).as_os_str() != starting;
        let root = self.root(session)?;
        let settings: Arc<dyn nx_tools::Settings> = Arc::new(ConfigSettings);
        let mut builtins: IndexMap<String, Arc<dyn Tool>> = nx_tools::default_tools(settings.clone())
            .into_iter()
            .chain(nx_tools::bash_job_tools(settings.clone()))
            .map(|tool| (tool.spec().name.clone(), tool))
            .collect();
        let frozen = &snapshot["extensions"];
        let has = |name: &str| names.iter().any(|n| n == name);
        let definition = |name: &str| ToolSpec {
            name: name.to_owned(),
            description: definitions[name]["description"].as_str().unwrap_or_default().to_owned(),
            parameters: definitions[name]["parameters"].clone(),
        };

        let mut tools: IndexMap<String, Arc<dyn Tool>> = IndexMap::new();
        let weak = self.weak();
        for name in names.iter().filter(|n| *n != "code") {
            let spec = definition(name);
            let tool = match name.as_str() {
                "bash" => self.bash_tool(spec, session, &root.id, settings.clone(), has("bash_output"), has("code")),
                "bash_output" => self.bash_output_tool(spec, session, &root.id),
                "bash_kill" => self.bash_kill_tool(spec, &root.id),
                "ask" => self.ask_tool(spec, &session.id),
                "ls" => bound(spec, |args, ctx| async move {
                    let path = args.get("path").cloned().unwrap_or_else(|| json!("."));
                    let Some(path) = path.as_str() else {
                        return Err(ToolError::new("ls expects a directory"));
                    };
                    if !ctx.workspace.join(path).is_dir() {
                        return Err(ToolError::new("ls expects a directory"));
                    }
                    nx_tools::read::run(json!({"path": path}), ctx).await
                }),
                agents_::AUTOMATION_TOOL => {
                    let (weak, session) = (weak.clone(), session.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session) = (weak.clone(), session.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            runtime.automation_tool(&session, &args).await
                        }
                    })
                }
                agents_::TICKET_TOOL => {
                    let (weak, session) = (weak.clone(), session.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session) = (weak.clone(), session.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            runtime.ticket_tool(&session, &args).await
                        }
                    })
                }
                agents_::NOTIFY_TOOL => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let text = runtime.notify_tool(&session_id, &args)?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                name if name == nx_files::workspace::EXPOSE => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |_, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            runtime
                                .activate_workspace_tools(&session_id, "tool")
                                .map(ToolOutput::from)
                                .map_err(|e| ToolError::new(e.message().to_owned()))
                        }
                    })
                }
                name if name == nx_files::workspace::CHANGE_DIRECTORY => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let directory = args.get("directory").cloned().unwrap_or(Value::Null);
                            let result = runtime
                                .change_directory(&session_id, &directory, "tool")
                                .await
                                .map_err(|e| ToolError::new(e.message().to_owned()))?;
                            Ok(ToolOutput::from(result["notice"].as_str().unwrap_or_default().to_owned()))
                        }
                    })
                }
                name if name == nx_files::workspace::WORKTREE => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let text = runtime
                                .worktree_tool(&session_id, &args)
                                .await
                                .map_err(|e| ToolError::new(e.message().to_owned()))?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                "session" | agents_::FORK_TOOL => {
                    let weak = weak.clone();
                    let session_id = session.id.clone();
                    let fork = name == agents_::FORK_TOOL;
                    let wait_default = if fork {
                        true
                    } else {
                        definitions["session"]["parameters"]["properties"]["wait"]["default"].as_bool().unwrap_or(true)
                    };
                    bound(spec, move |args, ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let args = if fork {
                                let mut map = args.as_object().cloned().unwrap_or_default();
                                map.insert("agent".into(), agents_::FORK_AGENT.into());
                                Value::Object(map)
                            } else {
                                if args.get("agent").and_then(Value::as_str) == Some(agents_::FORK_AGENT) {
                                    return Err(ToolError::new(
                                        "`session` launches named agents; to fork yourself use the `fork` tool",
                                    ));
                                }
                                args
                            };
                            let text = runtime.launch(&session_id, &args, ctx.call_id.as_deref(), wait_default).await?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                agents_::MESSAGE_TOOL => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let text = runtime.message_child(&session_id, &args).await?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                agents_::LIST_TOOL => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |_, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let text = runtime.list_children(&session_id)?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                agents_::INSPECT_TOOL => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let text = runtime.inspect_child(&session_id, &args)?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                agents_::ESCALATE_TOOL => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let child = runtime.session(&session_id).map_err(|e| ToolError::new(e.to_string()))?;
                            let text = runtime.escalate(&child, &args)?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                name if nx_mcp::MCP_TOOLS.contains(&name) => {
                    let (weak, session_id, call) = (weak.clone(), session.id.clone(), name == nx_mcp::MCP_CALL);
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let output = if call {
                                runtime.mcp_call(&session_id, &args).await
                            } else {
                                runtime.mcp_search(&session_id, &args).await
                            }
                            .map_err(|error| ToolError::new(error.message().to_owned()))?;
                            Ok(output)
                        }
                    })
                }
                name if name == nx_tools::skills::SKILL_TOOL => {
                    let (weak, session_id) = (weak.clone(), session.id.clone());
                    bound(spec, move |args, _ctx| {
                        let (weak, session_id) = (weak.clone(), session_id.clone());
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let text = runtime.load_skill(&session_id, &args)?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                name if nx_browser::tools::BROWSER_TOOLS.contains(&name) => {
                    let (weak, session_id, tool_name) = (weak.clone(), session.id.clone(), name.to_owned());
                    let max_dim_default = if name == nx_browser::tools::SCREENSHOT {
                        definitions[name]["parameters"]["properties"]["max_dim"]
                            .get("default")
                            .cloned()
                            .unwrap_or_else(|| json!(1800))
                    } else {
                        Value::Null
                    };
                    bound(spec, move |args, ctx| {
                        let (weak, session_id, tool_name) = (weak.clone(), session_id.clone(), tool_name.clone());
                        let max_dim_default = max_dim_default.clone();
                        async move {
                            let runtime =
                                weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                            let mut args = args;
                            if tool_name == nx_browser::tools::SCREENSHOT
                                && !args.as_object().is_some_and(|map| map.contains_key("max_dim"))
                            {
                                let Some(map) = args.as_object_mut() else {
                                    return Err(ToolError::new("arguments must be an object"));
                                };
                                map.insert("max_dim".into(), max_dim_default);
                            }
                            runtime
                                .browser_call(&session_id, &tool_name, args, ctx.call_id.as_deref())
                                .await
                                .map_err(|error| ToolError::new(error.message().to_owned()))
                        }
                    })
                }
                name if !frozen[name].is_null() => {
                    let record = frozen[name].clone();
                    bound(spec, move |args, ctx| {
                        let record = record.clone();
                        async move {
                            let text = nx_tools::extensions::call(&record, &args, &ctx.workspace).await?;
                            Ok(ToolOutput::from(text))
                        }
                    })
                }
                name => match builtins.shift_remove(name) {
                    Some(tool) => {
                        let tool: Arc<dyn Tool> = Arc::new(nx_types::Respecced { spec, tool });
                        if name == "read" {
                            let live = live.clone();
                            nx_tools::read_repeat::guard(tool, move || {
                                live.lock().unwrap_or_else(|p| p.into_inner()).clone()
                            })
                        } else {
                            tool
                        }
                    }
                    None => unavailable(spec),
                },
            };
            let tool = if matches!(name.as_str(), "edit" | "write" | "patch") {
                self.notify_lsp_tool(name, tool)
            } else {
                tool
            };
            tools.insert(name.clone(), tool);
        }

        // A user extension tool named `lsp` wins over the kernel function.
        let builtin_lsp = has("code") && !has("lsp");
        let mut nested: IndexMap<String, Arc<dyn Tool>> = IndexMap::new();
        if builtin_lsp {
            nested.insert("lsp".into(), self.lsp_tool(&session.id));
        }
        if has("code") {
            let code = CodeTool {
                spec: definition("code"),
                runtime: self.weak(),
                session_id: session.id.clone(),
                isolated: session.fork.is_some(),
                manager: false,
                tools: tools
                    .iter()
                    .filter(|(name, _)| !nx_config::agents::NEXUS_CONTROL_TOOLS.contains(&name.as_str()))
                    .map(|(_, tool)| tool.clone())
                    .collect(),
                kernel_tools: nested.values().cloned().collect(),
                builtin_lsp,
            };
            let at = names.iter().position(|n| n == "code").unwrap_or(tools.len()).min(tools.len());
            tools.shift_insert(at, "code".into(), Arc::new(code));
        }

        let fork = session.fork.as_deref().is_some_and(|f| !f.is_empty());
        let info = session.fork_info().unwrap_or(Value::Null);
        let btw = session.kind == "btw";
        let steps = spec["steps"].as_u64().filter(|s| *s > 0).unwrap_or(MAX_STEPS as u64);
        let mut agent = Agent::new(provider, model, workspace.clone());
        agent.model_efforts = fallback_models
            .iter()
            .map(|(item, ..)| (item.clone(), Runtime::resolve_effort(session, &snapshot, item).0))
            .collect();
        agent.model_ref = reference.clone();
        agent.fallback_models = fallback_models;
        agent.tools = tools;
        agent.nested_tools = nested;
        agent.instructions = snapshot["system_prompt"].as_str().unwrap_or_default().to_owned();
        agent.reasoning_effort = Runtime::resolve_effort(session, &snapshot, &reference).0;
        agent.max_steps = if fork {
            let budget = info["max_steps"].as_u64().unwrap_or(if btw { BTW_MAX_STEPS } else { FORK_MAX_STEPS });
            steps.min(budget) as usize
        } else {
            steps as usize
        };
        agent.max_tool_calls = if btw {
            Some(BTW_MAX_CALLS)
        } else if fork {
            Some(FORK_MAX_CALLS)
        } else {
            (spec["name"] == "scout").then_some(SCOUT_MAX_CALLS)
        };
        agent.max_tool_seconds = fork.then_some(if btw { BTW_MAX_SECONDS } else { FORK_MAX_SECONDS });
        agent.retain_tools_on_budget = fork;
        // A fork keys its prompt cache like its parent, whose prefix it repeats.
        agent.conversation_id = if fork {
            let key = info["cache_key"].as_str().filter(|k| !k.is_empty()).or_else(|| info["parent_id"].as_str());
            key.unwrap_or(&session.id).to_owned()
        } else {
            session.id.clone()
        };
        agent.thread_id = Some(session.id.clone());
        agent.file_lock = Some(self.file_lock.clone());
        agent.cwd_changed = cwd_changed;
        agent.save_media = Some(self.save_media(&session.id));
        agent.retry_policy = self.retry_policy;
        let (hooks, _) = config_hooks().map_err(|e| CoreError::Invalid(e.to_string()))?;
        if !hooks.is_empty() {
            agent.hooks = Some(Arc::new(HookRunner::new(hooks, workspace, Some(session.id.clone()))));
        }
        Ok(Built { agent, builtin_lsp })
    }

    /// Fallback models after `reference` from a snapshot's `model_fallbacks`, with removed accounts skipped.
    pub(crate) fn fallback_models_for(&self, snapshot: &Value, reference: &str) -> CoreResult<Vec<FallbackModel>> {
        let fallbacks = &snapshot["model_fallbacks"];
        let sequence: Vec<&str> = std::iter::once(&fallbacks["primary"])
            .chain(fallbacks["models"].as_array().into_iter().flatten())
            .map(|v| v.as_str().unwrap_or_default())
            .collect();
        let mut fallback_models = Vec::new();
        if let Some(at) = sequence.iter().position(|r| *r == reference) {
            for item in &sequence[at + 1..] {
                let account = item.split('/').next().unwrap_or_default();
                let removed = nx_llm::accounts::is_removed(account).map_err(|e| CoreError::Upstream(e.to_string()))?;
                if item.is_empty() || *item == reference || removed {
                    continue;
                }
                let (provider, model) = self.provider_for(item)?;
                fallback_models.push(((*item).to_owned(), provider, model));
            }
        }
        Ok(fallback_models)
    }

    /// The `nx-workers` external agent for an ordinary sub agent session (`runtime.py` 4060-4090).
    pub(crate) fn external_agent(
        &self,
        session: &Session,
        turn_id: &str,
    ) -> CoreResult<nx_workers::agent::ExternalAgent> {
        let snapshot = self.snapshot_for(session)?;
        let reference = self.resolve_model(session, &snapshot["agent"])?.0;
        if !nx_workers::registry::external(&reference) {
            return Err(CoreError::Internal("not an external worker session".into()));
        }
        if session.parent_id.is_none() || session.fork.as_deref().is_some_and(|fork| !fork.is_empty()) {
            return Err(CoreError::Invalid(
                "External workers are only available to ordinary sub agent sessions, never roots or read-only forks"
                    .into(),
            ));
        }
        let history = self.read_db(|db| db.context_messages(&session.id))?;
        let effort = Runtime::resolve_effort(session, &snapshot, &reference).0;
        let worker = snapshot.get("worker").and_then(Value::as_object);
        let registry = nx_workers::registry::Registry::new(
            || {
                crate::common::config_values()
                    .ok()
                    .and_then(|values| values["workers"]["antigravity"].as_bool())
                    .unwrap_or(false)
            },
            nx_workers::registry::find_cli,
        );
        let home = self.store.path().parent().map(PathBuf::from).unwrap_or_default();
        let records = nx_workers::records::Records::new(home);
        let weak = self.weak();
        let session_id = session.id.clone();
        let approve: nx_workers::antigravity::Approve = Arc::new(move |call, args| {
            let (weak, session_id) = (weak.clone(), session_id.clone());
            Box::pin(async move {
                match weak.upgrade() {
                    Some(runtime) => Ok(Some(runtime.approve_external(&session_id, &call, &args).await)),
                    None => Ok(Some(false)),
                }
            })
        });
        let mut agent = nx_workers::agent::ExternalAgent::new(
            registry,
            records,
            &reference,
            Path::new(&session.directory),
            history,
            &session.permission,
            effort.as_deref(),
            worker,
        )
        .map_err(|error| CoreError::Invalid(error.to_string()))?;
        agent.project = self.project(&session.project_id).ok().map(|project| PathBuf::from(project.path));
        agent.approve = Some(approve);
        agent.turn_id = turn_id.to_owned();
        Ok(agent)
    }

    /// Run one ordinary workspace tool for a Manager episode with the runtime's own handler.
    pub async fn manager_workspace_tool(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let session = self.session(session_id).map_err(|e| ToolError::new(e.message().to_owned()))?;
        let root = self.root(&session).map_err(|e| ToolError::new(e.message().to_owned()))?;
        let settings: Arc<dyn nx_tools::Settings> = Arc::new(ConfigSettings);
        let spec = |name: &str| nx_tools::spec(name).ok_or_else(|| ToolError::new(format!("unknown tool {name}")));
        match tool {
            "bash" => self
                .bash_tool(spec("bash")?, &session, &root.id, settings, true, true)
                .run(args, ctx)
                .await,
            "bash_output" => self.bash_output_tool(spec("bash_output")?, &session, &root.id).run(args, ctx).await,
            "bash_kill" => self.bash_kill_tool(spec("bash_kill")?, &root.id).run(args, ctx).await,
            "read" | "grep" | "glob" | "edit" | "patch" | "write" => {
                let mut handler = nx_tools::default_tools(settings)
                    .into_iter()
                    .find(|t| t.spec().name == tool)
                    .ok_or_else(|| ToolError::new(format!("unknown tool {tool}")))?;
                if matches!(tool, "edit" | "write" | "patch") {
                    handler = self.notify_lsp_tool(tool, handler);
                }
                handler.run(args, ctx).await
            }
            "skill" => self.load_skill(session_id, &args).map(ToolOutput::from),
            other => Err(ToolError::new(format!("unknown workspace tool {other}"))),
        }
    }

    /// The ordinary `code` tool bound to a Manager episode and the Manager's nested tool wrappers.
    pub fn manager_code_tool(&self, session_id: &str, spec: ToolSpec, tools: Vec<Arc<dyn Tool>>) -> Arc<dyn Tool> {
        Arc::new(CodeTool {
            spec,
            runtime: self.weak(),
            session_id: session_id.to_owned(),
            isolated: false,
            manager: true,
            tools,
            kernel_tools: Vec::new(),
            builtin_lsp: false,
        })
    }

    fn save_media(&self, session_id: &str) -> nx_types::SaveMedia {
        let (runtime, session_id) = (self.shared(), session_id.to_owned());
        Arc::new(move |data: &[u8], mime: &str, name: &str| {
            let source = format!("read:{name}");
            runtime
                .save_artifact(&session_id, data, Some(mime), name, &source)
                .map_err(|error| ToolError::new(error.message().to_owned()))
        })
    }

    fn ask_tool(&self, spec: ToolSpec, session_id: &str) -> Arc<dyn Tool> {
        let (weak, session_id) = (self.weak(), session_id.to_owned());
        bound(spec, move |args, ctx| {
            let (weak, session_id) = (weak.clone(), session_id.clone());
            async move {
                let questions = nx_types::questions::normalize_request(&args).map_err(|e| ToolError(e.to_string()))?;
                let runtime = weak.upgrade().ok_or_else(|| ToolError::new("the daemon is shutting down"))?;
                Ok(ToolOutput::from(runtime.ask_user(&session_id, ctx.call_id.as_deref(), questions).await?))
            }
        })
    }
}
