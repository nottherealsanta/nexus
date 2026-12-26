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
    Ok(Built { agent, builtin_lsp: false })
}
