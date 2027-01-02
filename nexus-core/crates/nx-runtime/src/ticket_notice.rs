//! The forgotten-update notice of a ticket session (plans/102-tickets.md, "Forgotten update").

use nx_types::{CoreResult, Role, StoredMessage};
use serde_json::{Map, Value};

use crate::Runtime;

const TICKET_TOOL: &str = "ticket";
const MUTATING: [&str; 5] = ["edit", "write", "patch", "bash", "session"];
const LAUNCH: [&str; 2] = ["session", "fork"];
const TICKET_ACTIONS: [&str; 3] = ["take", "update", "ask"];
const TICKET_NOTICE_KIND: &str = "ticket_update";
const EVENTS_PAGE: usize = 5000;
const TOOL_LIMIT: usize = 1000;

/// Called at the end of a completed turn, once the turn is no longer running.
pub(crate) fn after_turn(runtime: &Runtime, session_id: &str) -> CoreResult<()> {
    let Some(notice) = due(runtime, session_id)? else { return Ok(()) };
    runtime.prompt_ticket_notice(session_id, &notice.text, vec![notice.metadata])?;
    Ok(())
}

/// The notice text and stored-message metadata, when one is due.
pub(crate) struct TicketNotice {
    pub text: String,
    pub metadata: Map<String, Value>,
}

/// Decides whether a forgotten-update notice is due for this session.
pub(crate) fn due(runtime: &Runtime, session_id: &str) -> CoreResult<Option<TicketNotice>> {
    // This is the one lookup for sessions without a ticket: everything else is read only when one matches.
    let Some(services) = runtime.services() else { return Ok(None) };
    let Some(linked) = services.ticket_for_session(session_id) else { return Ok(None) };
    let ticket_id = linked["id"].as_str().unwrap_or_default().to_owned();

    let Some(session) = runtime.store.db().session(session_id)? else { return Ok(None) };
    if session.kind != "user" || session.parent_id.is_some() || session.archived != 0 {
        return Ok(None);
    }
    if runtime.has_turn(session_id)
        || runtime.session_busy(&session)?
        || runtime.is_rate_held(session_id)
        || runtime.inputs.has_pending(session_id, None)?
        || !runtime.pending_questions(Some(session_id)).is_empty()
        || !runtime.pending_approvals(session_id).is_empty()
    {
        return Ok(None);
    }
    if !frozen_ticket_tool(runtime, session_id)? {
        return Ok(None);
    }
    let Some(facts) = services.ticket_notice(session_id) else { return Ok(None) };
    if facts["id"].as_str() != Some(ticket_id.as_str())
        || facts["status"].as_str() != Some("in_progress")
        || !facts["needs_you"].is_null()
        || !facts["archived"].is_null()
    {
        return Ok(None);
    }
    if running_job(runtime, &session)? {
        return Ok(None);
    }
    let updated = facts["updated"].as_f64().unwrap_or_default();
    let messages = runtime.store.db().messages(session_id)?;
    if notice_sent_since_user(&messages) {
        return Ok(None);
    }
    let events = activity(runtime, session_id)?;
    let marker = match events.last_action {
        Some(time) => time,
        None => updated.max(session.created),
    };
    if !events.changed_after(marker) {
        return Ok(None);
    }
    let time = if updated > 0.0 {
        nx_base::time::local_strftime("%Y-%m-%d %H:%M", updated)
    } else {
        "its last update".to_owned()
    };
    let text = format!(
        "[Nexus notice: update the ticket] {ticket_id} has no update for the work since {time}. Call `ticket` \
         with action `update` (now, and log or check what was done), or `ask` if you need the user. Then end \
         your turn."
    );
    let mut metadata = Map::new();
    metadata.insert("kind".into(), TICKET_NOTICE_KIND.into());
    metadata.insert("ticket_id".into(), ticket_id.into());
    Ok(Some(TicketNotice { text, metadata }))
}

fn frozen_ticket_tool(runtime: &Runtime, session_id: &str) -> CoreResult<bool> {
    let Some(snapshot) = runtime.store.db().snapshot(session_id)? else { return Ok(false) };
    Ok(snapshot["tools"].as_array().is_some_and(|tools| tools.iter().any(|t| t.as_str() == Some(TICKET_TOOL))))
}

fn running_job(runtime: &Runtime, session: &nx_types::Session) -> CoreResult<bool> {
    let db = runtime.store.db();
    if !db.unfinished_bash_jobs(&session.id)?.is_empty() {
        return Ok(true);
    }
    for child in db.descendants(&session.id)? {
        if !db.unfinished_bash_jobs(&child.id)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn text_of(message: &StoredMessage) -> String {
    message
        .message
        .parts
        .iter()
        .filter_map(|part| match part {
            nx_types::Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<String>()
}

fn is_real_user(message: &StoredMessage) -> bool {
    if message.message.role != Role::User || !message.notices.is_empty() {
        return false;
    }
    if message.delivery.as_deref() == Some("handoff") {
        return false;
    }
    let text = text_of(message);
    let trimmed = text.trim_start();
    !trimmed.starts_with("[Nexus notice:") && !trimmed.starts_with("[Notification:")
}

fn notice_sent_since_user(messages: &[StoredMessage]) -> bool {
    let start = messages.iter().rposition(is_real_user).map_or(0, |i| i + 1);
    messages[start..].iter().any(|message| {
        message
            .notices
            .iter()
            .any(|notice| notice["kind"].as_str() == Some(TICKET_NOTICE_KIND))
    })
}

struct Activity {
    last_action: Option<f64>,
    mutations: Vec<f64>,
}

impl Activity {
    fn changed_after(&self, marker: f64) -> bool {
        self.mutations.iter().any(|time| *time > marker)
    }
}

fn arguments(value: &Value) -> Value {
    match value {
        Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
        other => other.clone(),
    }
}

fn ticket_action(name: &str, raw: &Value) -> bool {
    if name != TICKET_TOOL {
        return false;
    }
    let args = arguments(raw);
    args["action"].as_str().is_some_and(|action| TICKET_ACTIONS.contains(&action))
}

fn mutating(name: &str) -> bool {
    MUTATING.contains(&name) || LAUNCH.contains(&name)
}

fn activity(runtime: &Runtime, session_id: &str) -> CoreResult<Activity> {
    let db = runtime.store.db();
    let mut last_action: Option<f64> = None;
    let mut mutations = Vec::new();
    let mut consider_action = |time: f64| {
        last_action = Some(last_action.map_or(time, |old| old.max(time)));
    };
    for tool in db.recent_tools(session_id, TOOL_LIMIT)? {
        let name = tool["name"].as_str().unwrap_or_default();
        let state = tool["state"].as_str().unwrap_or_default();
        if state == "saved" {
            continue;
        }
        let started = tool["started"].as_f64();
        let finished = tool["finished"].as_f64();
        let args = arguments(&tool["arguments"]);
        if ticket_action(name, &args)
            && !tool["is_error"].as_bool().unwrap_or(false)
            && matches!(state, "finished" | "inserted")
            && let Some(time) = finished.or(started)
        {
            consider_action(time);
        }
        if mutating(name) && let Some(time) = started.or(finished) {
            mutations.push(time);
        }
    }
    let mut after = 0i64;
    loop {
        let page = db.events(session_id, after, EVENTS_PAGE, Some(&["code.call"]))?;
        if page.is_empty() {
            break;
        }
        for event in &page {
            if let Some(id) = event["id"].as_i64() {
                after = after.max(id);
            }
            let data = &event["data"];
            let name = data["tool"].as_str().unwrap_or_default();
            let args = arguments(&data["arguments"]);
            let time = event["time"].as_f64().unwrap_or_default();
            if ticket_action(name, &args) && data["error"].is_null() {
                consider_action(time);
            }
            if mutating(name) {
                mutations.push(time);
            }
        }
        if page.len() < EVENTS_PAGE {
            break;
        }
    }
    Ok(Activity { last_action, mutations })
}

#[cfg(test)]
#[path = "ticket_notice_tests.rs"]
mod tests;
