//! Peers: `ask_agent` between General agents, the wait graph, and confirmations asked by another agent.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use nx_types::{ToolError, ToolOutput};
use serde_json::{Value, json};
use tokio::sync::Notify;

use nx_base::compat::py_strip;

use crate::risk::{AskPending, Forwarded, Pending, Risk, RiskKind};
use crate::service::{ManagerService, Utterance, lock_state};
use crate::taint;
use crate::tools::ManagerTools;
use crate::turn::{AskedBy, Audience, TurnState};

const MAX_REQUEST_CHARS: usize = 2000;
const MAX_CHAIN: usize = 3;
const MAX_LATE_RESULTS: usize = 5;
const MAX_LATE_CHARS: usize = 4000;
const MAX_PASSED_CONFIRMATIONS: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub enum AskStatus {
    Done,
    NeedsConfirmation,
    Failed,
}

/// A confirmation stored with the asked agent, carried back to the asking agent's conversation.
#[derive(Clone, Debug)]
pub struct RemotePending {
    pub asked_agent: String,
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
    pub pending: Vec<RemotePending>,
    /// Whether the asked conversation had received text from outside when it answered.
    pub tainted: bool,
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
    /// The conversation that asked; after a rollover the result is dropped.
    pub episode_id: Option<String>,
    pub target_id: String,
    /// Confirmations created by this result; their question is delivered when the result is.
    pub confirmation_ids: Vec<String>,
    pub tainted: bool,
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
    pub user_via: Option<String>,
    pub asking_utterance: u64,
}

pub struct EnqueuedAsk {
    pub ask_id: String,
    pub reply: Arc<AskReply>,
    pub chain: Vec<String>,
}

/// An answer Knuth promised on WhatsApp (`ask.promised.<ask id>`: who was asked), until he has it.
pub const PROMISED: &str = "ask.promised.";
/// On WhatsApp nobody waits long: after this the agent says it is on it, and writes again with the answer.
const WHATSAPP_ASK_SECONDS: f64 = 5.0;

struct Asking {
    /// The asking turn ended without the answer, which now starts a turn of its own.
    promised: Arc<std::sync::atomic::AtomicBool>,
    svc: Arc<ManagerService>,
    ask_id: String,
    target_id: String,
    asking_utterance: u64,
    asking_episode: Option<String>,
    asking_heard: String,
    asking_turn_id: Option<String>,
    asking_was_asked: bool,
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
    enqueue_ask_inner(target, req, false, false)
}

fn enqueue_ask_inner(
    target: &Arc<ManagerService>,
    req: AskRequest,
    source_tainted: bool,
    taint_bypass: bool,
) -> Result<EnqueuedAsk, String> {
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
    utterance.user_via = req.user_via;
    utterance.via = Some(req.asker_id);
    utterance.asked_by = Some(asked_by);
    utterance.ask_reply = Some(reply.clone());
    utterance.source_tainted = source_tainted;
    utterance.taint_bypass = taint_bypass;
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

fn result_json(agent: &str, outcome: &AskOutcome, confirmations: Vec<Value>) -> Value {
    let mut value = json!({
        "agent": agent,
        "status": match outcome.status {
            AskStatus::Done => "done",
            AskStatus::NeedsConfirmation => "needs_confirmation",
            AskStatus::Failed => "failed",
        },
        "answer": outcome.answer,
    });
    if confirmations.len() == 1 {
        value["confirmation"] = confirmations[0].clone();
    } else if !confirmations.is_empty() {
        value["confirmation"] = confirmations[0].clone();
        value["confirmations"] = Value::Array(confirmations);
    }
    value
}

fn store_outcome(asking: Asking, outcome: AskOutcome) {
    let AskOutcome { status, answer, pending, tainted } = outcome;
    if tainted
        && let Some(episode) = asking.asking_episode.as_deref()
    {
        taint::mark_episode_tainted(&asking.svc, episode);
    }
    let mut confirmations = Vec::new();
    let mut confirmation_ids = Vec::new();
    {
        let mut state = lock_state(&asking.svc);
        ensure_confirmation_episode(&asking.svc, &mut state, asking.asking_episode.as_deref());
        for remote in pending {
            let forwarded = Forwarded {
                asked_agent: remote.asked_agent,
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
                asking.asking_turn_id.as_deref(),
                asking.asking_was_asked,
            );
            if !state.confirmation_order.contains(&id) {
                state.confirmation_order.push(id.clone());
            }
            confirmation_ids.push(id.clone());
            confirmations.push(json!({
                "id": id,
                "description": remote.description,
            }));
        }
    }
    let result = AskOutcome { status, answer, pending: Vec::new(), tainted };
    let value = result_json(&asking.target_id, &result, confirmations);
    {
        let mut state = lock_state(&asking.svc);
        if state.pending_results.len() >= MAX_LATE_RESULTS {
            state.pending_results.remove(0);
        }
        state.pending_results.push(LateResult {
            ask_id: asking.ask_id,
            json: value,
            episode_id: asking.asking_episode,
            target_id: asking.target_id,
            confirmation_ids,
            tainted,
        });
    }
    asking.svc.ask_notify.notify_waiters();
    if asking.promised.load(std::sync::atomic::Ordering::SeqCst) {
        tell_late(&asking.svc);
    }
}

/// A turn that gives the user a late answer on WhatsApp. It has no words of his, so it may inform and ask, not act.
fn tell_late(svc: &Arc<ManagerService>) {
    let mut utterance = Utterance::new(format!("mt_{}", nx_base::ids::token_hex(6)), String::new(), "late");
    utterance.audience = Audience::Owner;
    utterance.via = Some("whatsapp".into());
    let mut state = lock_state(svc);
    state.last_activity = (svc.clock)();
    if state.call.as_ref().is_none_or(|call| !call.active) {
        let call = svc.new_typed_call();
        state.worker = Some(svc.clone().spawn_worker(&call.call_id));
        state.call = Some(call);
    }
    state.queue.push_back(utterance);
    if let Some(worker) = &state.worker {
        worker.wake.notify_one();
    }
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
        let origin = match turn.source.as_str() {
            "forwarded" => "a forwarded message",
            "photo" => "a photo without words",
            _ => "a notification",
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
    let episode_id = turn.episode_id.clone().or_else(|| svc.current_episode().map(|episode| episode.id));
    let tainted = episode_id.as_deref().is_some_and(|id| taint::episode_tainted(svc, id));
    if tainted && taint::privileged_target(&target.toolboxes) {
        let ask = AskPending {
            target_id: target.id.clone(),
            target_name: target.name.clone(),
            request: request.clone(),
            user_words: turn.user_words.clone(),
            user_source: turn.user_source.clone(),
            user_via: turn.user_via.clone(),
        };
        let risk = Risk {
            kind: RiskKind::Permission,
            reason: "this asks a more capable agent after outside text was received".into(),
        };
        let (id, description) = {
            let mut state = lock_state(svc);
            ensure_confirmation_episode(svc, &mut state, episode_id.as_deref());
            let (id, description) = state.confirmations.request_ask(
                turn.utterance,
                Some(&turn.turn_id),
                &turn.chain,
                &turn.heard,
                ask,
                risk,
                turn.asked_by.is_some(),
            );
            if !state.confirmation_order.contains(&id) {
                state.confirmation_order.push(id.clone());
            }
            (id, description)
        };
        audit_ask(
            svc,
            &turn,
            Some(&target.id),
            false,
            &format!("needs confirmation: {description}"),
            None,
        );
        return Ok(json!({
            "agent": target.id,
            "status": "needs_confirmation",
            "answer": description,
            "confirmation": {"id": id, "description": description},
        })
        .to_string());
    }
    let wait_edge = match registry.begin_wait(svc.agent_id(), &target.id) {
        Ok(edge) => edge,
        Err(message) => return refused(svc, &turn, Some(&target.id), message, None),
    };
    let Some(svc_arc) = svc.self_arc() else {
        return Err(ToolError::new("the Manager is shutting down"));
    };
    let asking = Asking {
        promised: Arc::default(),
        svc: svc_arc,
        ask_id: String::new(),
        target_id: target.id.clone(),
        asking_utterance: turn.utterance,
        asking_episode: episode_id,
        asking_heard: turn.heard.clone(),
        asking_turn_id: Some(turn.turn_id.clone()),
        asking_was_asked: turn.asked_by.is_some(),
    };
    begin_and_wait(
        svc,
        &turn,
        &target.id,
        &target.name,
        request,
        target_service,
        turn.audience,
        turn.chain.clone(),
        turn.authority(),
        turn.user_words.clone(),
        turn.user_source.clone(),
        turn.user_via.clone(),
        asking,
        Some(wait_edge),
        tainted,
        tainted,
    )
    .await
}

/// `ask_agent` in a General agent routine run: the asked turn has no authority, and only agents without
/// `computer`, `sessions` or `connections` may be asked. Waits up to the normal ask timeout.
pub async fn routine_ask(
    svc: &ManagerService,
    session_id: &str,
    args: &Value,
) -> Result<String, ToolError> {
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
    let refused_json = |target: &str, message: String| {
        json!({"agent": target, "status": "refused", "answer": message}).to_string()
    };
    let Some(registry) = svc.registry_arc() else {
        return Ok(refused_json(raw_agent, "no agent registry is available; nothing was asked".into()));
    };
    let Some(target) = find_target(&registry, raw_agent) else {
        let reason = registry
            .problem_for(raw_agent)
            .unwrap_or_else(|| format!("no General agent is called {raw_agent:?}"));
        return Ok(refused_json(raw_agent, reason));
    };
    if target.id == svc.agent_id() || taint::privileged_target(&target.toolboxes) {
        return Ok(refused_json(
            &target.id,
            format!(
                "{} has tools this routine run may not use (computer, sessions or connections); nothing was asked",
                target.name
            ),
        ));
    }
    let Some(target_service) = registry.service(&target.id) else {
        return Ok(refused_json(&target.id, format!("{} is not available; nothing was asked", target.name)));
    };
    if let Err(reason) = target_service.agent_def() {
        return Ok(refused_json(
            &target.id,
            format!("{} is not available: {reason}", target.name),
        ));
    }
    let req = AskRequest {
        target_id: target.id.clone(),
        asker_id: svc.agent_id().to_owned(),
        asker_name: svc.agent_name(),
        request,
        audience: Some(Audience::Owner),
        chain: vec![svc.agent_id().to_owned()],
        authority: false,
        user_words: String::new(),
        user_source: "automation".into(),
        user_via: None,
        asking_utterance: 0,
    };
    let enqueued = match enqueue_ask(&target_service, req) {
        Ok(enqueued) => enqueued,
        Err(message) => return Ok(refused_json(&target.id, message)),
    };
    let timeout = *crate::retrieval::lock(&svc.ask_timeout_seconds);
    let reply = enqueued.reply.clone();
    let outcome = tokio::time::timeout(Duration::from_secs_f64(timeout.max(0.0)), reply.wait()).await;
    let value = match outcome {
        Err(_) => json!({
            "agent": target.id,
            "status": "still_working",
            "answer": format!("{} did not answer within {timeout}s; this check could not be completed", target.name),
        }),
        Ok(outcome) => match outcome.status {
            AskStatus::Done => json!({"agent": target.id, "status": "done", "answer": outcome.answer}),
            AskStatus::NeedsConfirmation => {
                let mut answer = if outcome.answer.trim().is_empty() {
                    format!("{} stopped for the user's confirmation", target.name)
                } else {
                    outcome.answer
                };
                if !answer.trim().is_empty() {
                    answer.push(' ');
                }
                answer.push_str("This routine run may not act or confirm, so the check could not be completed.");
                json!({"agent": target.id, "status": "failed", "answer": answer})
            }
            AskStatus::Failed => json!({
                "agent": target.id,
                "status": "failed",
                "answer": if outcome.answer.trim().is_empty() {
                    format!("{} could not complete the check", target.name)
                } else {
                    outcome.answer
                },
            }),
        },
    };
    let _ = session_id;
    Ok(value.to_string())
}

#[allow(clippy::too_many_arguments)]
async fn begin_and_wait(
    svc: &ManagerService,
    turn: &TurnState,
    target_id: &str,
    target_name: &str,
    request: String,
    target_service: Arc<ManagerService>,
    audience: Audience,
    chain: Vec<String>,
    authority: bool,
    user_words: String,
    user_source: String,
    user_via: Option<String>,
    mut asking: Asking,
    wait_edge: Option<crate::registry::WaitEdge>,
    source_tainted: bool,
    taint_bypass: bool,
) -> Result<String, ToolError> {
    let req = AskRequest {
        target_id: target_id.to_owned(),
        asker_id: svc.agent_id().to_owned(),
        asker_name: svc.agent_name(),
        request: request.clone(),
        audience: Some(audience),
        chain,
        authority,
        user_words,
        user_source,
        user_via,
        asking_utterance: turn.utterance,
    };
    let enqueued = match enqueue_ask_inner(&target_service, req, source_tainted, taint_bypass) {
        Ok(enqueued) => enqueued,
        Err(message) => {
            drop(wait_edge);
            return refused(svc, turn, Some(target_id), message, None);
        }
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
        turn,
        Some(target_id),
        true,
        &format!("asked {target_name} ({target_id}): {request}"),
        Some(&full_chain),
    );
    let Some(svc_arc) = svc.self_arc() else {
        drop(wait_edge);
        return Err(ToolError::new("the Manager is shutting down"));
    };
    asking.svc = svc_arc;
    asking.ask_id = enqueued.ask_id.clone();
    let promised = asking.promised.clone();
    let reply = enqueued.reply.clone();
    tokio::spawn(async move {
        let outcome = reply.wait().await;
        store_outcome(asking, outcome);
    });
    let whatsapp = turn.via.as_deref() == Some("whatsapp") && turn.asked_by.is_none();
    let mut timeout = *crate::retrieval::lock(&svc.ask_timeout_seconds);
    if whatsapp {
        timeout = timeout.min(WHATSAPP_ASK_SECONDS);
    }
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
            let mut answer =
                format!("{target_name} is still working on it; the result will be given to you at the start of your next turn.");
            if whatsapp {
                let promise = format!("{PROMISED}{}", enqueued.ask_id);
                let _ = svc.store.db().set_preference(&promise, Some(target_name));
                promised.store(true, std::sync::atomic::Ordering::SeqCst);
                // It may have come between the last look and the promise.
                if let Some(value) = take_pending(svc, &enqueued.ask_id) {
                    let _ = svc.store.db().set_preference(&promise, None);
                    return Ok(value.to_string());
                }
                answer = format!(
                    "{target_name} is still working on it. Tell the user in one short, natural sentence that you are on it and will \
                     get back to him, then end your turn. He can write other things meanwhile. When {target_name} is done, you \
                     get the result and can write to him by yourself."
                );
            }
            return Ok(json!({
                "agent": target_id,
                "status": "still_working",
                "answer": answer,
            })
            .to_string());
        }
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }
}

/// Run the ask stored on a tainted conversation's pending confirmation, on the user's clear yes.
pub async fn run_confirmed_ask(svc: &ManagerService, pending: &Pending) -> Result<ToolOutput, ToolError> {
    let Some(ask) = pending.ask.clone() else {
        return Err(ToolError::new("no stored ask is on this confirmation"));
    };
    let turn = lock_state(svc)
        .turn
        .clone()
        .ok_or_else(|| ToolError::new("there is no turn in progress"))?;
    let Some(registry) = svc.registry_arc() else {
        let value = refused(svc, &turn, Some(&ask.target_id), "no agent registry is available; nothing was asked", None)?;
        return Ok(ToolOutput::from(value));
    };
    let Some(target) = find_target(&registry, &ask.target_id) else {
        let reason = registry
            .problem_for(&ask.target_id)
            .unwrap_or_else(|| format!("agent {:?} is no longer available", ask.target_id));
        let value = refused(svc, &turn, Some(&ask.target_id), reason, None)?;
        return Ok(ToolOutput::from(value));
    };
    let Some(target_service) = registry.service(&target.id) else {
        let value = refused(
            svc,
            &turn,
            Some(&target.id),
            format!("{} is not available; nothing was asked", target.name),
            None,
        )?;
        return Ok(ToolOutput::from(value));
    };
    if let Err(reason) = target_service.agent_def() {
        let value = refused(
            svc,
            &turn,
            Some(&target.id),
            format!("{} is not available: {reason}", target.name),
            None,
        )?;
        return Ok(ToolOutput::from(value));
    }
    let wait_edge = match registry.begin_wait(svc.agent_id(), &target.id) {
        Ok(edge) => Some(edge),
        Err(message) => {
            let value = refused(svc, &turn, Some(&target.id), message, None)?;
            return Ok(ToolOutput::from(value));
        }
    };
    let Some(svc_arc) = svc.self_arc() else {
        return Err(ToolError::new("the Manager is shutting down"));
    };
    let asking = Asking {
        promised: Arc::default(),
        svc: svc_arc,
        ask_id: String::new(),
        target_id: target.id.clone(),
        asking_utterance: turn.utterance,
        asking_episode: turn.episode_id.clone().or_else(|| svc.current_episode().map(|episode| episode.id)),
        asking_heard: turn.heard.clone(),
        asking_turn_id: Some(turn.turn_id.clone()),
        asking_was_asked: turn.asked_by.is_some(),
    };
    let source_tainted = turn.episode_id.as_deref().is_some_and(|id| taint::episode_tainted(svc, id));
    let result = begin_and_wait(
        svc,
        &turn,
        &target.id,
        &target.name,
        ask.request,
        target_service,
        Audience::Owner,
        pending.chain.clone(),
        true,
        ask.user_words,
        ask.user_source,
        ask.user_via,
        asking,
        wait_edge,
        source_tainted,
        false,
    )
    .await?;
    Ok(ToolOutput::from(result))
}

/// Late ask results for the start of the asking agent's next turn, inside a fenced block.
pub fn late_results_block(items: &[LateResult]) -> String {
    let mut out = String::from("Late results from ask_agent (kept until now, given once):\n");
    for item in items.iter().take(MAX_LATE_RESULTS) {
        let raw = item.json.to_string();
        let body = clip_late_result(&raw);
        let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat((longest + 1).max(3));
        out.push_str(&format!("{fence}ask_result\n{body}\n{fence}\n"));
    }
    out.trim_end().to_owned()
}

fn clip_late_result(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_LATE_CHARS {
        return text.to_owned();
    }
    let notice_prefix = "\n[clipped: ";
    let notice_suffix = " more characters of this result are not shown]";
    // Reserve room so the whole result string stays within MAX_LATE_CHARS.
    let notice_len = notice_prefix.chars().count()
        + notice_suffix.chars().count()
        + count.to_string().chars().count();
    let keep = MAX_LATE_CHARS.saturating_sub(notice_len);
    let shown: String = text.chars().take(keep).collect();
    let omitted = count - keep;
    format!("{shown}{notice_prefix}{omitted}{notice_suffix}")
}

fn audit_dropped_late(svc: &ManagerService, item: &LateResult, reason: &str) {
    let _ = svc.store.db().add_audit_for_chain(
        svc.agent.id(),
        "ask_agent",
        Some(&item.target_id),
        None,
        false,
        &format!("late result dropped: {reason}"),
        item.episode_id.as_deref(),
        None,
        None,
    );
}

/// Drop late results that belong to another conversation (after a rollover), one audit line each.
pub fn drop_stale_late_results(svc: &ManagerService, keep_episode: &str) {
    let stale: Vec<LateResult> = {
        let mut state = lock_state(svc);
        let mut keep = Vec::new();
        let mut stale = Vec::new();
        for item in state.pending_results.drain(..) {
            if item.episode_id.as_deref() == Some(keep_episode) {
                keep.push(item);
            } else {
                stale.push(item);
            }
        }
        state.pending_results = keep;
        stale
    };
    for item in stale {
        audit_dropped_late(svc, &item, "the conversation that asked has rolled over");
    }
}

/// Take the late results for this conversation and mark their confirmations as now shown.
pub fn deliver_late_results(svc: &ManagerService, episode_id: &str, utterance: u64, heard: &str) -> Vec<LateResult> {
    let (keep, stale) = {
        let mut state = lock_state(svc);
        let mut keep = Vec::new();
        let mut stale = Vec::new();
        for item in state.pending_results.drain(..) {
            if item.episode_id.as_deref().is_none_or(|id| id == episode_id) {
                keep.push(item);
            } else {
                stale.push(item);
            }
        }
        for item in &keep {
            state.confirmations.refresh_delivery(&item.confirmation_ids, utterance, heard);
        }
        (keep, stale)
    };
    for item in stale {
        audit_dropped_late(svc, &item, "the conversation that asked has rolled over");
        let _ = svc.store.db().set_preference(&format!("{PROMISED}{}", item.ask_id), None);
    }
    lock_state(svc).promises_due.extend(keep.iter().map(|item| item.ask_id.clone()));
    if keep.iter().any(|item| item.tainted) {
        taint::mark_episode_tainted(svc, episode_id);
    }
    keep
}

/// A turn that had the late answers is over, and the user has his message: the promises are kept.
pub fn keep_promises(svc: &ManagerService) {
    let kept = std::mem::take(&mut lock_state(svc).promises_due);
    for id in kept {
        let _ = svc.store.db().set_preference(&format!("{PROMISED}{id}"), None);
    }
}

/// Record the end of an asked turn for the agent that asked it: pass on every stopped call in order.
pub fn complete_asked_turn(svc: &ManagerService, turn: &TurnState, call_error: Option<&serde_json::Map<String, Value>>) {
    let Some(reply) = &turn.ask_reply else { return };
    let (pendings, dropped_remote) = {
        let mut state = lock_state(svc);
        let items: Vec<(String, Pending)> = state
            .confirmation_order
            .iter()
            .filter_map(|id| {
                let pending = state.confirmations.get(id)?;
                (pending.created_turn.as_deref() == Some(turn.turn_id.as_str())).then(|| (id.clone(), pending.clone()))
            })
            .collect();
        let mut pendings = Vec::new();
        let mut dropped_remote = Vec::new();
        let mut dropped = 0usize;
        for (index, (id, pending)) in items.into_iter().enumerate() {
            let keep = index < MAX_PASSED_CONFIRMATIONS;
            if let Some(forwarded) = pending.forwarded.as_ref() {
                // The actual stored call is at the deeper agent; remove only this intermediate entry.
                state.confirmations.remove(&id);
                state.confirmation_order.retain(|key| key != &id);
                if keep {
                    pendings.push(RemotePending {
                        asked_agent: forwarded.asked_agent.clone(),
                        confirmation_id: forwarded.asked_confirmation.clone(),
                        description: forwarded.description.clone(),
                        tool: pending.tool.clone(),
                        risk: pending.risk.clone(),
                        chain: pending.chain.clone(),
                        turn_id: forwarded.turn_id.clone(),
                    });
                } else {
                    dropped += 1;
                    dropped_remote.push(forwarded.clone());
                }
            } else if let Some(ask) = pending.ask.as_ref() {
                if keep {
                    let description = format!(
                        "{} will be asked to: \"{}\"",
                        ask.target_name, ask.request
                    );
                    pendings.push(RemotePending {
                        asked_agent: svc.agent_id().to_owned(),
                        confirmation_id: id.clone(),
                        description,
                        tool: "ask_agent".to_owned(),
                        risk: pending.risk.clone(),
                        chain: pending.chain.clone(),
                        turn_id: pending.origin_turn.clone(),
                    });
                } else {
                    dropped += 1;
                    state.confirmations.remove(&id);
                    state.confirmation_order.retain(|key| key != &id);
                }
            } else if keep {
                let description = ManagerTools::describe_risky_call(&pending.tool, &pending.args);
                pendings.push(RemotePending {
                    asked_agent: svc.agent_id().to_owned(),
                    confirmation_id: id.clone(),
                    description,
                    tool: pending.tool.clone(),
                    risk: pending.risk.clone(),
                    chain: pending.chain.clone(),
                    turn_id: pending.origin_turn.clone(),
                });
            } else {
                dropped += 1;
                state.confirmations.remove(&id);
                state.confirmation_order.retain(|key| key != &id);
            }
        }
        (pendings, (dropped, dropped_remote))
    };
    let (dropped_count, dropped_remote) = dropped_remote;
    for forwarded in &dropped_remote {
        drop_remote_confirmation(svc, forwarded);
    }
    let mut answer = last_assistant_text(svc, turn.runtime_turn_id.as_deref()).unwrap_or_default();
    if dropped_count > 0 {
        if !answer.is_empty() {
            answer.push('\n');
        }
        answer.push_str(&format!(
            "Dropped {dropped_count} further stopped call{}: at most {MAX_PASSED_CONFIRMATIONS} are passed on.",
            if dropped_count == 1 { "" } else { "s" }
        ));
    }
    let episode = turn.episode_id.clone().or_else(|| svc.current_episode().map(|episode| episode.id));
    let tainted = episode.as_deref().is_some_and(|id| taint::episode_tainted(svc, id));
    let outcome = if !pendings.is_empty() {
        AskOutcome { status: AskStatus::NeedsConfirmation, answer, pending: pendings, tainted }
    } else if turn.cancelled {
        AskOutcome { status: AskStatus::Failed, answer: "the asked turn was interrupted".into(), pending: Vec::new(), tainted }
    } else if let Some(error) = call_error {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the asked turn failed")
            .to_owned();
        AskOutcome { status: AskStatus::Failed, answer: message, pending: Vec::new(), tainted }
    } else {
        AskOutcome { status: AskStatus::Done, answer, pending: Vec::new(), tainted }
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
) -> Result<ToolOutput, ToolError> {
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
    let timeout = *crate::retrieval::lock(&svc.ask_timeout_seconds);
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
    loop {
        let ready = {
            let state = lock_state(&asked);
            state.turn.is_none() && state.queue.is_empty()
        };
        if ready {
            match asked.tools.run_remote_confirmed(&asked, &forwarded.asked_confirmation).await {
                Err(error) if error.0.contains("busy with another turn") => {}
                other => return other,
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ToolError::new(format!(
                "{asked_name} is still busy with another turn; the stored call is still waiting, nothing ran"
            )));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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


#[cfg(test)]
mod late_result_tests {
    use super::*;

    fn item(answer: &str) -> LateResult {
        LateResult {
            ask_id: "a".into(),
            json: json!({"agent": "x", "status": "done", "answer": answer}),
            episode_id: Some("ep".into()),
            target_id: "x".into(),
            confirmation_ids: Vec::new(),
            tainted: false,
        }
    }

    #[test]
    fn late_results_are_at_most_five_and_clipped_at_4000_with_a_notice() {
        let many: Vec<LateResult> = (0..6).map(|i| item(&format!("answer {i}"))).collect();
        let block = late_results_block(&many);
        assert_eq!(block.matches("```ask_result").count(), 5, "{block}");
        let long = item(&"x".repeat(5000));
        let block = late_results_block(&[long]);
        assert!(block.contains("clipped:"), "{}", &block[..block.len().min(200)]);
        let start = block.find("ask_result\n").unwrap() + "ask_result\n".len();
        let end = block.rfind("\n```").unwrap();
        assert!(block[start..end].chars().count() <= MAX_LATE_CHARS, "length {}", block[start..end].chars().count());
    }
}
