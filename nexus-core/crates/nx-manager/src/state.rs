//! One unified state for a session (docs/manager.md section 7, M1).
//!
//! Precedence, highest first: `needs_approval`, `needs_answer`, `blocked` (an undelivered `escalate`), `failed`
//! (not an interruption), `working`, `archived` (outranks unread, so restoring a tree does not look like a new
//! finish), `finished_unread`, `idle`. `unknown` is returned only when a source that could outrank the answer is
//! unavailable, so callers cannot mistake "Core was not told" for "this session is idle". Every fact is therefore
//! tri-state: `None` means no source, zero/`false` means the source says there is nothing.

use std::collections::HashMap;

use nx_store::Store;
use nx_types::Session;
use serde_json::{Value, json};

pub const NEEDS_APPROVAL: &str = "needs_approval";
pub const NEEDS_ANSWER: &str = "needs_answer";
pub const BLOCKED: &str = "blocked";
pub const FAILED: &str = "failed";
pub const WORKING: &str = "working";
pub const ARCHIVED: &str = "archived";
pub const FINISHED_UNREAD: &str = "finished_unread";
pub const IDLE: &str = "idle";
pub const UNKNOWN: &str = "unknown";

pub const PRECEDENCE: [&str; 8] =
    [NEEDS_APPROVAL, NEEDS_ANSWER, BLOCKED, FAILED, WORKING, ARCHIVED, FINISHED_UNREAD, IDLE];
/// States that need the user.
pub const ATTENTION_STATES: [&str; 3] = [NEEDS_APPROVAL, NEEDS_ANSWER, BLOCKED];

/// The live per-session inputs. Counts are for this session as the caller wants it described.
#[derive(Clone, Copy, Debug, Default)]
pub struct SessionFacts {
    pub pending_approvals: Option<u64>,
    pub pending_questions: Option<u64>,
    pub escalations: Option<u64>,
    pub failed: Option<bool>,
    pub busy: Option<bool>,
    pub unread: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct SessionState {
    pub session_id: String,
    pub state: &'static str,
    pub archived: bool,
    pub facts: SessionFacts,
}

impl SessionState {
    pub fn exact(&self) -> bool {
        self.state != UNKNOWN
    }

    pub fn needs_attention(&self) -> bool {
        ATTENTION_STATES.contains(&self.state)
    }

    pub fn unavailable(&self) -> Vec<&'static str> {
        let f = &self.facts;
        [
            ("pending_approvals", f.pending_approvals.is_none()),
            ("pending_questions", f.pending_questions.is_none()),
            ("escalations", f.escalations.is_none()),
            ("failed", f.failed.is_none()),
            ("busy", f.busy.is_none()),
            ("unread", f.unread.is_none()),
        ]
        .into_iter()
        .filter_map(|(name, missing)| missing.then_some(name))
        .collect()
    }

    pub fn as_dict(&self) -> Value {
        let f = &self.facts;
        json!({
            "session_id": self.session_id,
            "state": self.state,
            "key": self.state,
            "exact": self.exact(),
            "needs_attention": self.needs_attention(),
            "archived": self.archived,
            "unavailable": self.unavailable(),
            "facts": {
                "pending_approvals": f.pending_approvals,
                "pending_questions": f.pending_questions,
                "escalations": f.escalations,
                "failed": f.failed,
                "busy": f.busy,
                "unread": f.unread,
            },
        })
    }
}

/// Combine one session's live facts into the unified state.
pub fn session_state(session: &Session, facts: Option<SessionFacts>) -> SessionState {
    let facts = facts.unwrap_or_default();
    let reading = |state| SessionState {
        session_id: session.id.clone(),
        state,
        archived: session.archived != 0,
        facts,
    };
    for (state, value) in [
        (NEEDS_APPROVAL, facts.pending_approvals.map(|n| n > 0)),
        (NEEDS_ANSWER, facts.pending_questions.map(|n| n > 0)),
        (BLOCKED, facts.escalations.map(|n| n > 0)),
        (FAILED, facts.failed),
        (WORKING, facts.busy),
    ] {
        match value {
            None => return reading(UNKNOWN),
            Some(true) => return reading(state),
            Some(false) => {}
        }
    }
    if session.archived != 0 {
        return reading(ARCHIVED);
    }
    match facts.unread {
        None => reading(UNKNOWN),
        Some(true) => reading(FINISHED_UNREAD),
        Some(false) => reading(IDLE),
    }
}

/// State for every session Store returns, in Store's order. `archived` is `include`, `exclude` or `only`.
pub fn session_states(
    store: &Store,
    facts: &HashMap<String, SessionFacts>,
    project_id: Option<&str>,
    archived: &str,
) -> nx_store::Result<Vec<SessionState>> {
    let sessions = store.db().sessions(project_id, archived, Some("user"))?;
    Ok(sessions.iter().map(|session| session_state(session, facts.get(&session.id).copied())).collect())
}

/// Session id to state, for `Retriever::find_sessions`. `unknown` never equals a requested state.
pub fn state_map(states: &[SessionState]) -> HashMap<String, String> {
    states.iter().map(|reading| (reading.session_id.clone(), reading.state.to_owned())).collect()
}
