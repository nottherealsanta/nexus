//! The Manager's turn: the runtime builds its Agent from `ManagerService::build_agent` (`nx_types::AgentSpec`).
//!
//! The frozen snapshot supplies the provider, prompt and tool specs, the episode's messages and max steps 10.
//! Manager tools enforce their own authority themselves, so a Manager turn does not ask the approval dialog.

use nx_types::{AgentSpec, CoreError, CoreResult, Session};

use crate::Runtime;
use crate::agent_loop::Agent;
use crate::assembly::{Built, LiveMessages};

pub(crate) fn build(runtime: &Runtime, session: &Session, _live: &LiveMessages) -> CoreResult<Built> {
    let unavailable = || CoreError::Invalid("the Manager is not available in this build of Nexus yet".into());
    let services = runtime.services().ok_or_else(unavailable)?;
    let AgentSpec {
        provider,
        model,
        model_ref,
        workspace,
        tools,
        instructions,
        reasoning_effort,
        max_steps,
        messages,
        conversation_id,
    } = services.manager_agent(session)?.ok_or_else(unavailable)?;
    let mut agent = Agent::new(provider, model, workspace);
    agent.model_ref = model_ref;
    agent.tools = tools.into_iter().map(|tool| (tool.spec().name.clone(), tool)).collect();
    agent.instructions = instructions;
    agent.reasoning_effort = reasoning_effort;
    agent.max_steps = max_steps;
    agent.messages = messages;
    agent.conversation_id = conversation_id;
    agent.retry_policy = runtime.retry_policy;
    let snapshot = runtime.snapshot_for(session)?;
    if session.kind == "manager"
        && session.launched_by == "automation"
        && let Some(defs) = snapshot.get("tool_definitions").and_then(serde_json::Value::as_object)
    {
        for name in [
            nx_services::automations::tool::TELL_USER,
            nx_services::automations::tool::NOTHING_TO_TELL,
        ] {
            let Some(definition) = defs.get(name) else { continue };
            let spec = nx_types::ToolSpec {
                name: name.to_owned(),
                description: definition.get("description").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
                parameters: definition.get("parameters").cloned().unwrap_or_else(|| serde_json::json!({})),
            };
            let weak = runtime.weak();
            let session_id = session.id.clone();
            let tool_name = name.to_owned();
            let run = Box::new(move |args: serde_json::Value, _ctx: nx_types::ToolContext| {
                let weak = weak.clone();
                let session_id = session_id.clone();
                let tool_name = tool_name.clone();
                Box::pin(async move {
                    let runtime = weak
                        .upgrade()
                        .ok_or_else(|| nx_types::ToolError::new("Core is shutting down"))?;
                    let services = runtime
                        .services()
                        .ok_or_else(|| nx_types::ToolError::new("the Manager is not available"))?;
                    let result = if tool_name == nx_services::automations::tool::TELL_USER {
                        services.routine_tell(&session_id, &args).await
                    } else {
                        services.routine_nothing(&session_id)
                    };
                    result.map(nx_types::ToolOutput::from)
                })
                    as std::pin::Pin<
                        Box<
                            dyn std::future::Future<
                                    Output = Result<nx_types::ToolOutput, nx_types::ToolError>,
                                > + Send,
                        >,
                    >
            });
            agent
                .tools
                .insert(name.to_owned(), std::sync::Arc::new(nx_types::FnTool { spec, run }) as std::sync::Arc<dyn nx_types::Tool>);
        }
    }
    let reference = agent.model_ref.clone();
    let fallbacks = runtime.fallback_models_for(&snapshot, &reference)?;
    agent.model_efforts = fallbacks
        .iter()
        .map(|(item, ..)| (item.clone(), Runtime::resolve_effort(session, &snapshot, item).0))
        .collect();
    agent.fallback_models = fallbacks;
    Ok(Built { agent, builtin_lsp: false })
}

/// Build on the Manager's first usable fallback when the primary cannot be built (preflight). Returns the built
/// fallback, the primary reference and the primary error; `None` when there is no configured fallback.
pub(crate) fn build_fallback(
    runtime: &Runtime,
    session: &Session,
    live: &LiveMessages,
    error: &CoreError,
) -> CoreResult<Option<(Built, String, String)>> {
    let snapshot = runtime.snapshot_for(session)?;
    let record = &snapshot["model_fallbacks"];
    let primary = record["primary"].as_str().filter(|p| !p.is_empty()).map(str::to_owned);
    let Some(primary) = primary.filter(|p| session.model.is_empty() || *p == session.model) else {
        return Ok(None);
    };
    let models: Vec<String> =
        record["models"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(str::to_owned)).collect();
    if models.is_empty() {
        return Ok(None);
    }
    let mut failures = Vec::new();
    for reference in &models {
        let mut fallback_session = session.clone();
        fallback_session.model = reference.clone();
        match build(runtime, &fallback_session, live) {
            Ok(mut built) => {
                built.agent.fallback_from = Some(primary.clone());
                return Ok(Some((built, primary, error.to_string())));
            }
            Err(why) => failures.push(format!("{reference}: {why}")),
        }
    }
    Err(CoreError::Invalid(format!(
        "{primary} failed ({error}); fallback {} failed ({})",
        models.join(", "),
        failures.join("; ")
    )))
}

impl Runtime {
    /// `provider_for(ref)` with the runtime's scripted-provider override, for modules wired over the runtime.
    pub fn provider_lookup(&self, reference: &str) -> Result<(std::sync::Arc<dyn nx_types::Provider>, String), String> {
        self.provider_for(reference).map_err(|error| error.message().to_owned())
    }
}
