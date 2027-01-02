//! A channel chat turn: the runtime builds its Agent from the channel service's fixed two-tool snapshot.

use nx_types::{AgentSpec, CoreError, CoreResult, Session};

use crate::Runtime;
use crate::agent_loop::Agent;
use crate::assembly::{Built, LiveMessages};

pub(crate) fn build(runtime: &Runtime, session: &Session, _live: &LiveMessages) -> CoreResult<Built> {
    let unavailable = || CoreError::Invalid("channel chats are not available in this build of Nexus yet".into());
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
    } = services.channel_agent(session)?.ok_or_else(unavailable)?;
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
    let reference = agent.model_ref.clone();
    let fallbacks = runtime.fallback_models_for(&snapshot, &reference)?;
    agent.model_efforts = fallbacks
        .iter()
        .map(|(item, ..)| (item.clone(), Runtime::resolve_effort(session, &snapshot, item).0))
        .collect();
    agent.fallback_models = fallbacks;
    Ok(Built { agent, builtin_lsp: false })
}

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
