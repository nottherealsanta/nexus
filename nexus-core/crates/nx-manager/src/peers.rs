//! Peers: `ask_agent` between General agents, the wait graph, and confirmations asked by another agent.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use nx_types::ToolError;
use serde_json::{Value, json};
use tokio::sync::Notify;

use nx_base::compat::py_strip;

use crate::risk::{Forwarded, Pending, Risk};
use crate::service::{ManagerService, Utterance, lock_state};
use crate::tools::ManagerTools;
use crate::turn::{AskedBy, Audience, TurnState};

const MAX_REQUEST_CHARS: usize = 2000;
const MAX_CHAIN: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub enum AskStatus {
    Done,
    NeedsConfirmation,
    Failed,
}

/// A confirmation stored with the asked agent, carried back to the asking agent's conversation.
#[derive(Clone, Debug)]
pub struct RemotePending {
    pub confirmation_id: String,
    pub description: String,
    pub tool: String,
    pub risk: Risk,
    pub chain: Vec<String>,
    pub turn_id: Option<String>,
}

/// The result of one asked turn.
#[derive(Clone, Debug)]
pub struct AskOutcome {
    pub status: AskStatus,
    pub answer: String,
    pub pending: Option<RemotePending>,
}

/// Completion mailbox for one asked turn.
#[derive(Debug, Default)]
pub struct AskReply {
    outcome: Mutex<Option<AskOutcome>>,
    notify: Notify,
}

impl AskReply {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn complete(&self, outcome: AskOutcome) {
        {
            let mut slot = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(outcome);
            }
        }
        self.notify.notify_waiters();
    }

    async fn wait(&self) -> AskOutcome {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            if let Some(outcome) = self.outcome.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return outcome;
            }
            notified.await;
        }
    }
}

/// A late `ask_agent` result waiting for the asking agent's next turn.
#[derive(Clone, Debug)]
pub struct LateResult {
    pub ask_id: String,
    pub json: Value,
}

/// The message to an asked service. Its `audience` is optional only so a missing audience can be tested and
/// counts as `others`.
#[derive(Clone, Debug)]
pub struct AskRequest {
    pub target_id: String,
    pub asker_id: String,
    pub asker_name: String,
    pub request: String,
    pub audience: Option<Audience>,
    pub chain: Vec<String>,
    pub authority: bool,
    pub user_words: String,
    pub user_source: String,
    pub asking_utterance: u64,
}

pub struct EnqueuedAsk {
    pub ask_id: String,
    pub reply: Arc<AskReply>,
    pub chain: Vec<String>,
}

struct Asking {
    svc: Arc<ManagerService>,
    ask_id: String,
    target_id: String,
    asking_utterance: u64,
    asking_episode: Option<String>,
    asking_heard: String,
}

fn audit_ask(
    svc: &ManagerService,
    turn: &TurnState,
    target: Option<&str>,
    ok: bool,
    result: &str,
    chain: Option<&[String]>,
) {
    let full_chain = chain.map(|ids| ids.join(">")).or_else(|| (turn.chain.len() > 1).then(|| turn.chain.join(">")));
    let _ = svc.store.db().add_audit_for_chain(
        svc.agent.id(),
        "ask_agent",
        target,
        Some(&turn.heard),
        ok,
        &crate::redact::redact(result),
        turn.episode_id.as_deref(),
        Some(&turn.turn_id),
        full_chain.as_deref(),
    );
}

fn refused(
    svc: &ManagerService,
    turn: &TurnState,
    target: Option<&str>,
    message: impl Into<String>,
    chain: Option<&[String]>,
) -> Result<String, ToolError> {
    let message = message.into();
    audit_ask(svc, turn, target, false, &message, chain);
    Ok(json!({
        "agent": target.unwrap_or(""),
        "status": "refused",
        "answer": message,
    })
    .to_string())
}

/// Validate and queue one ask at the asked service. Both ends check the audience; a missing audience is `others`.
pub fn enqueue_ask(target: &Arc<ManagerService>, req: AskRequest) -> Result<EnqueuedAsk, String> {
    if req.audience != Some(Audience::Owner) {
        return Err("an ask is only allowed when the answer is for the user; this turn's audience is others".into());
    }
    let agent = target.agent_def().map_err(|reason| format!("{} is not available: {reason}", target.agent_id()))?;
    if req.target_id != target.agent_id() {
        return Err(format!("this is {}, not the requested agent {:?}", target.agent_id(), req.target_id));
    }
    let mut chain = req.chain.clone();
    if chain.is_empty() {
        chain.push(req.asker_id.clone());
    }
    if chain.iter().any(|id| id == &req.target_id) {
        return Err(format!("{} is already in this request chain; an agent cannot be asked again", agent.name));
    }
    if chain.len() >= MAX_CHAIN {
        return Err("an ask can go at most two steps deep (user -> A -> B -> C)".into());
    }
    chain.push(req.target_id.clone());
    let reply = AskReply::new();
    let ask_id = format!("ask_{}", nx_base::ids::token_hex(6));
    let turn_id = format!("mt_{}", nx_base::ids::token_hex(6));
    let asked_by = AskedBy {
        agent_id: req.asker_id.clone(),
        agent_name: req.asker_name,
        request: req.request.clone(),
        user_words: req.user_words.clone(),
        user_source: req.user_source.clone(),
        ask_id: ask_id.clone(),
    };
    let mut utterance = Utterance::new(turn_id, req.request, "ask");
    utterance.audience = Audience::Owner;
    utterance.chain = chain.clone();
    utterance.granted = Some(req.authority);
    utterance.user_words = Some(req.user_words);
    utterance.user_source = Some(req.user_source);
    utterance.via = Some(req.asker_id);
    utterance.asked_by = Some(asked_by);
    utterance.ask_reply = Some(reply.clone());
    let Some(this) = target.self_arc() else {
        return Err("the asked agent is shutting down".into());
    };
    {
        let mut state = lock_state(target);
        state.last_activity = (target.clock)();
        if state.call.as_ref().is_none_or(|call| !call.active) {
            let call = target.new_typed_call();
            state.worker = Some(this.spawn_worker(&call.call_id));
            state.call = Some(call);
        }
        state.queue.push_back(utterance);
        if let Some(worker) = &state.worker {
            worker.wake.notify_one();
        }
    }
    Ok(EnqueuedAsk { ask_id, reply, chain })
}

fn ensure_confirmation_episode(svc: &ManagerService, state: &mut crate::service::State, episode: Option<&str>) {
    let key = episode.map(str::to_owned);
    let archived = key
        .as_deref()
        .and_then(|id| svc.store.db().session(id).ok().flatten())
        .is_some_and(|session| session.archived != 0);
    if archived || state.confirmation_episode != key {
        state.confirmations = Default::default();
        state.confirmation_order.clear();
        state.confirmation_episode = if archived { None } else { key };
    }
}

fn result_json(agent: &str, outcome: &AskOutcome, confirmation: Option<Value>) -> Value {
    let mut value = json!({
        "agent": agent,
        "status": match outcome.status {
            AskStatus::Done => "done",
            AskStatus::NeedsConfirmation => "needs_confirmation",
            AskStatus::Failed => "failed",
        },
        "answer": outcome.answer,
    });
    if let Some(confirmation) = confirmation {
        value["confirmation"] = confirmation;
    }
    value
}

fn store_outcome(asking: Asking, mut outcome: AskOutcome) {
    let mut confirmation = None;
    if outcome.status == AskStatus::NeedsConfirmation
        && let Some(remote) = outcome.pending.take()
    {
        let mut state = lock_state(&asking.svc);
        ensure_confirmation_episode(&asking.svc, &mut state, asking.asking_episode.as_deref());
        let forwarded = Forwarded {
            asked_agent: asking.target_id.clone(),
            asked_confirmation: remote.confirmation_id,
            description: remote.description.clone(),
            chain: remote.chain,
            turn_id: remote.turn_id,
        };
        let id = state.confirmations.request_forwarded(
            &remote.tool,
            remote.risk,
            asking.asking_utterance,
            &asking.asking_heard,
            forwarded,
        );
        if !state.confirmation_order.contains(&id) {
            state.confirmation_order.push(id.clone());
        }
        confirmation = Some(json!({
            "id": id,
            "description": remote.description,
        }));
    }
    let value = result_json(&asking.target_id, &outcome, confirmation);
    {
        let mut state = lock_state(&asking.svc);
        state.pending_results.push(LateResult { ask_id: asking.ask_id, json: value });
    }
    asking.svc.ask_notify.notify_waiters();
}

fn take_pending(svc: &ManagerService, ask_id: &str) -> Option<Value> {
    let mut state = lock_state(svc);
    let index = state.pending_results.iter().position(|item| item.ask_id == ask_id)?;
    Some(state.pending_results.remove(index).json)
}

fn find_target(
    registry: &Arc<crate::registry::Registry>,
    value: &str,
) -> Option<crate::general::GeneralAgent> {
    let agents = registry.agents();
    agents.agents.iter().find(|agent| {
        agent.id == value || agent.name.eq_ignore_ascii_case(value)
    }).cloned()
}

/// `ask_agent {agent, request}`: validate policy, queue a turn at the other agent, and wait up to 120 s.
pub async fn ask_agent(svc: &ManagerService, args: &Value) -> Result<String, ToolError> {
    let turn = lock_state(svc)
        .turn
        .clone()
        .ok_or_else(|| ToolError::new("there is no turn in progress"))?;
    let raw_agent = args.get("agent").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
    let Some(raw_agent) = raw_agent else {
        return Err(ToolError::new("agent must be a non-empty agent id or name"));
    };
    let raw_request = args.get("request").and_then(Value::as_str).map(py_strip).unwrap_or_default();
    let request: String = raw_request.to_owned();
    let count = request.chars().count();
    if count == 0 || count > MAX_REQUEST_CHARS {
        return Err(ToolError::new(format!(
            "request must be 1 to {MAX_REQUEST_CHARS} characters (got {count})"
        )));
    }
    if turn.audience != Audience::Owner {
        let audience = turn.audience.as_str();
        return refused(
            svc,
            &turn,
            Some(raw_agent),
            format!("this turn's answer is not for the user (audience: {audience}); another agent cannot be asked"),
            None,
        );
    }
    if !turn.authority() {
        let origin = if turn.source == "forwarded" {
            "a forwarded message"
        } else {
            "a notification"
        };
        return refused(
            svc,
            &turn,
            Some(raw_agent),
            format!(
                "asking another agent needs the user's own words in this turn, and this turn was started by {origin}. Tell the user what is happening and ask what they want."
            ),
            None,
        );
    }
    let Some(registry) = svc.registry_arc() else {
        return refused(svc, &turn, Some(raw_agent), "no agent registry is available; nothing was asked", None);
    };
    let Some(target) = find_target(&registry, raw_agent) else {
        let reason = registry
            .problem_for(raw_agent)
            .unwrap_or_else(|| format!("no General agent is called {raw_agent:?}"));
        return refused(svc, &turn, Some(raw_agent), reason, None);
    };
    if turn.chain.iter().any(|id| id == &target.id) {
        return refused(
            svc,
            &turn,
            Some(&target.id),
            format!("{} is already in this request chain; an agent cannot be asked again", target.name),
            None,
        );
    }
    if turn.chain.len() >= MAX_CHAIN {
        return refused(
            svc,
            &turn,
            Some(&target.id),
            "an ask can go at most two steps deep (user -> A -> B -> C)",
            None,
        );
    }
    let rate_refusal = {
        let mut limiter = crate::retrieval::lock(&svc.limiter);
        limiter.check(&turn, "ask_agent")
    };
    if let Some(reason) = rate_refusal {
        return refused(svc, &turn, Some(&target.id), reason, None);
    }
    let Some(target_service) = registry.service(&target.id) else {
        return refused(
            svc,
            &turn,
            Some(&target.id),
            format!("{} is not available; nothing was asked", target.name),
            None,
        );
    };
    if let Err(reason) = target_service.agent_def() {
        return refused(
            svc,
            &turn,
            Some(&target.id),
            format!("{} is not available: {reason}", target.name),
            None,
        );
    }
    let wait_edge = match registry.begin_wait(svc.agent_id(), &target.id) {
        Ok(edge) => edge,
        Err(message) => return refused(svc, &turn, Some(&target.id), message, None),
    };
    let req = AskRequest {
        target_id: target.id.clone(),
        asker_id: svc.agent_id().to_owned(),
        asker_name: svc.agent_name(),
        request: request.clone(),
        audience: Some(turn.audience),
        chain: turn.chain.clone(),
        authority: turn.authority(),
        user_words: turn.user_words.clone(),
        user_source: turn.user_source.clone(),
        asking_utterance: turn.utterance,
    };
    let enqueued = match enqueue_ask(&target_service, req) {
        Ok(enqueued) => enqueued,
        Err(message) => return refused(svc, &turn, Some(&target.id), message, None),
    };
    {
        let mut limiter = crate::retrieval::lock(&svc.limiter);
        if let Some(current) = lock_state(svc).turn.as_mut().filter(|current| current.turn_id == turn.turn_id) {
            limiter.count(current, "ask_agent");
            current.acted = true;
        }
    }
    let full_chain = enqueued.chain.clone();
    audit_ask(
        svc,
        &turn,
        Some(&target.id),
        true,
        &format!("asked {} ({}): {request}", target.name, target.id),
        Some(&full_chain),
    );
    let Some(svc_arc) = svc.self_arc() else {
        return Err(ToolError::new("the Manager is shutting down"));
    };
    let asking = Asking {
        svc: svc_arc,
        ask_id: enqueued.ask_id.clone(),
        target_id: target.id.clone(),
        asking_utterance: turn.utterance,
        asking_episode: turn.episode_id.clone(),
        asking_heard: turn.heard.clone(),
    };
    let reply = enqueued.reply.clone();
    tokio::spawn(async move {
        let outcome = reply.wait().await;
        store_outcome(asking, outcome);
    });
    let timeout = *crate::retrieval::lock(&svc.ask_timeout_seconds);
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
    loop {
        let notified = svc.ask_notify.notified();
        tokio::pin!(notified);
        if let Some(value) = take_pending(svc, &enqueued.ask_id) {
            drop(wait_edge);
            return Ok(value.to_string());
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            drop(wait_edge);
            return Ok(json!({
                "agent": target.id,
                "status": "still_working",
                "answer": format!("{} is still working on it; the result will be given to you at the start of your next turn.", target.name),
            })
            .to_string());
        }
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }
}

/// Late ask results for the start of the asking agent's next turn, inside a fenced block.
pub fn late_results_block(items: &[LateResult]) -> String {
    let mut out = String::from("Late results from ask_agent (kept until now, given once):\n");
    for item in items {
        let body = item.json.to_string();
        let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat((longest + 1).max(3));
        out.push_str(&format!("{fence}ask_result\n{body}\n{fence}\n"));
    }
    out.trim_end().to_owned()
}

/// Record the end of an asked turn for the agent that asked it.
pub fn complete_asked_turn(svc: &ManagerService, turn: &TurnState, call_error: Option<&serde_json::Map<String, Value>>) {
    let Some(reply) = &turn.ask_reply else { return };
    let pending = {
        let state = lock_state(svc);
        state
            .confirmation_order
            .iter()
            .rev()
            .find_map(|id| state.confirmations.get(id).filter(|pending| pending.asked && pending.origin_turn.as_deref() == Some(turn.turn_id.as_str())).map(|pending| (id.clone(), pending.clone())))
    };
    let answer = last_assistant_text(svc, turn.runtime_turn_id.as_deref()).unwrap_or_default();
    let outcome = if let Some((id, pending)) = pending {
        let description = format!(
            "It would {}. {}.",
            ManagerTools::describe_risky_call(&pending.tool, &pending.args),
            pending.risk.reason.trim_end_matches('.')
        );
        AskOutcome {
            status: AskStatus::NeedsConfirmation,
            answer,
            pending: Some(RemotePending {
                confirmation_id: id,
                description,
                tool: pending.tool,
                risk: pending.risk,
                chain: pending.chain,
                turn_id: pending.origin_turn,
            }),
        }
    } else if turn.cancelled {
        AskOutcome { status: AskStatus::Failed, answer: "the asked turn was interrupted".into(), pending: None }
    } else if let Some(error) = call_error {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the asked turn failed")
            .to_owned();
        AskOutcome { status: AskStatus::Failed, answer: message, pending: None }
    } else {
        AskOutcome { status: AskStatus::Done, answer, pending: None }
    };
    reply.complete(outcome);
}

fn last_assistant_text(svc: &ManagerService, runtime_turn_id: Option<&str>) -> Option<String> {
    let turn_id = runtime_turn_id?;
    let turn = svc.store.db().turn(turn_id).ok().flatten()?;
    let session_id = turn.get("session_id").and_then(Value::as_str)?;
    let start_seq = turn.get("start_seq").and_then(Value::as_i64)?;
    let started = turn.get("started").and_then(Value::as_f64).unwrap_or(0.0);
    let through = svc
        .store
        .db()
        .turns_for_session(session_id)
        .ok()?
        .into_iter()
        .filter_map(|other| {
            let id = other.get("id").and_then(Value::as_str)?;
            let at = other.get("started").and_then(Value::as_f64).unwrap_or(0.0);
            (at > started || (at == started && id > turn_id))
                .then(|| other.get("start_seq").and_then(Value::as_i64))?
        })
        .min();
    for stored in svc.store.db().messages(session_id).ok()?.into_iter().rev() {
        if stored.message.role != nx_types::Role::Assistant {
            continue;
        }
        if stored.seq <= start_seq || through.is_some_and(|through| stored.seq > through) {
            continue;
        }
        let joined: String = stored
            .message
            .parts
            .iter()
            .filter_map(|part| match part {
                nx_types::Part::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        if !py_strip(&joined).is_empty() {
            return Some(joined);
        }
    }
    None
}

/// The user's confirmed yes in the asking conversation runs the stored call in the asked agent's service.
pub async fn run_forwarded_confirmation(
    svc: &ManagerService,
    pending: &Pending,
) -> Result<nx_types::ToolOutput, ToolError> {
    let Some(forwarded) = pending.forwarded.as_ref() else {
        return Err(ToolError::new("no forwarded confirmation is stored on this action"));
    };
    let Some(registry) = svc.registry_arc() else {
        return Err(ToolError::new(format!(
            "{} is no longer available (there is no agent registry); the stored call was dropped and nothing ran",
            forwarded.asked_agent
        )));
    };
    let asked_name = registry
        .agents()
        .find(&forwarded.asked_agent)
        .map(|agent| agent.name.clone())
        .unwrap_or_else(|| forwarded.asked_agent.clone());
    let Some(asked) = registry.service(&forwarded.asked_agent) else {
        return Err(ToolError::new(format!(
            "{asked_name} is no longer available; the stored call was dropped and nothing ran"
        )));
    };
    if let Err(reason) = asked.agent_def() {
        drop_remote_confirmation(svc, forwarded);
        return Err(ToolError::new(format!(
            "{asked_name} is no longer available ({reason}); the stored call was dropped and nothing ran"
        )));
    }
    asked.tools.run_remote_confirmed(&asked, &forwarded.asked_confirmation).await
}

/// Drop the asked agent's stored call when the asking conversation says no.
pub fn drop_remote_confirmation(svc: &ManagerService, forwarded: &Forwarded) {
    let Some(registry) = svc.registry_arc() else { return };
    let Some(asked) = registry.service(&forwarded.asked_agent) else { return };
    let mut state = lock_state(&asked);
    state.confirmations.remove(&forwarded.asked_confirmation);
    state.confirmation_order.retain(|key| key != &forwarded.asked_confirmation);
}

/// Drop all forwarded stored calls removed from the asking agent's pending list by a clear no.
pub fn drop_removed(svc: &ManagerService, removed: &[(String, Pending)]) {
    for (_, pending) in removed {
        if let Some(forwarded) = pending.forwarded.as_ref() {
            drop_remote_confirmation(svc, forwarded);
        }
    }
}
