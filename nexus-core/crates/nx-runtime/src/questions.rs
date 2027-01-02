//! The `ask` lifecycle (`runtime.py`, "questions").

use std::collections::HashSet;

use serde_json::Value;

use nx_types::questions::{self as contract, PendingQuestion};
use nx_types::{CoreError, EventSink, Publish, ToolError};

use crate::{Runtime, State, state::PendingQuestionWait};

/// Tombstones, so a late or duplicate reply gets 409, not a second event.
const MAX_RESOLVED_QUESTIONS: usize = 256;
const INTERRUPTED: &str = "the turn or code cell was interrupted";

/// Closes the question if the waiting future is dropped (an interrupted turn or a finished code cell).
struct Waiting<'a> {
    runtime: &'a Runtime,
    id: String,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.runtime.close_question(&self.id, INTERRUPTED);
    }
}

impl Runtime {
    /// Publish `question.asked`, wait for a validated answer, and return the model-visible result. No timeout
    /// of its own.
    pub async fn ask_user(
        &self,
        session_id: &str,
        call_id: Option<&str>,
        questions: Vec<Value>,
    ) -> Result<String, ToolError> {
        if self
            .store
            .peek(|db| db.session(session_id))
            .ok()
            .flatten()
            .is_some_and(|session| matches!(session.kind.as_str(), "manager" | "chat"))
        {
            return Err(ToolError::new("this session asks the user in its reply, not with the ask tool"));
        }
        let request = PendingQuestion {
            id: nx_base::ids::new_id("qst"),
            session_id: session_id.to_owned(),
            call_id: call_id.map(str::to_owned),
            questions: questions.clone(),
            created: nx_base::time::now(),
            closed: false,
        };
        let asked = request.json();
        let id = request.id.clone();
        let (reply, receive) = tokio::sync::oneshot::channel();
        self.state().questions.insert(id.clone(), PendingQuestionWait { question: request, reply });
        let _waiting = Waiting { runtime: self, id };
        self.bus
            .publish("question.asked", asked, Publish::session(session_id))
            .map_err(|error| ToolError::new(error.to_string()))?;
        match receive.await {
            // The validated limits bound this result; text clipping would corrupt its JSON.
            Ok(Ok(Value::Array(answers))) => Ok(contract::result_text(&questions, &answers)),
            Ok(Err(reason)) => Err(ToolError::new(reason)),
            Ok(Ok(_)) | Err(_) => Err(ToolError::new(INTERRUPTED)),
        }
    }

    /// Pending question requests, for one session or every session.
    pub fn pending_questions(&self, session_id: Option<&str>) -> Vec<Value> {
        self.state()
            .questions
            .values()
            .filter(|wait| session_id.is_none_or(|id| wait.question.session_id == id))
            .map(|wait| wait.question.json())
            .collect()
    }

    /// Validate and resolve one question request exactly once.
    pub fn reply_question(
        &self,
        session_id: &str,
        question_id: &str,
        answers: &Value,
        via: Option<&str>,
        heard: Option<&str>,
    ) -> Result<(), CoreError> {
        let missing = || CoreError::NotFound(format!("no pending question {question_id}"));
        let (validated, wait) = {
            let mut state = self.state();
            let Some(wait) = state.questions.get(question_id) else {
                return Err(match state.resolved_questions.iter().find(|(id, _)| id == question_id) {
                    Some((_, outcome)) => CoreError::conflict(format!(
                        "question {question_id} is already {outcome}; a question request resolves once"
                    )),
                    None => missing(),
                });
            };
            if wait.question.session_id != session_id {
                return Err(missing());
            }
            if wait.reply.is_closed() {
                drop(state);
                self.close_question(question_id, INTERRUPTED);
                return Err(CoreError::conflict(format!("question {question_id} is already cancelled")));
            }
            let validated = contract::validate_answers(&wait.question.questions, answers)?;
            let wait = state.questions.shift_remove(question_id).ok_or_else(missing)?;
            remember(&mut state, question_id, "answered");
            (validated, wait)
        };
        let mut event = contract::replied_event(&wait.question, "answered", validated.clone(), None);
        if let Some(origin) = via.filter(|origin| !origin.is_empty()) {
            event["origin"] = origin.into();
            if let Some(heard) = heard.filter(|heard| !heard.is_empty()) {
                event["heard"] = heard.chars().take(500).collect::<String>().into();
            }
        }
        let published = self.bus.publish("question.replied", event, Publish::session(session_id));
        // The waiter may have gone meanwhile; the answer is recorded either way.
        let _ = wait.reply.send(Ok(Value::Array(validated)));
        published.map(|_| ()).map_err(|error| CoreError::Internal(error.to_string()))
    }

    fn close_question(&self, question_id: &str, reason: &str) {
        let wait = {
            let mut state = self.state();
            let Some(wait) = state.questions.shift_remove(question_id) else {
                return;
            };
            remember(&mut state, question_id, "cancelled");
            wait
        };
        let event = contract::replied_event(&wait.question, "cancelled", Vec::new(), Some(reason));
        let to = Publish::session(wait.question.session_id.clone());
        if let Err(error) = self.bus.publish("question.replied", event, to) {
            // Startup recovery closes a question whose outcome was never stored.
            tracing::warn!("closing question {question_id}: {error}");
        }
        let _ = wait.reply.send(Err(reason.to_owned()));
    }

    /// Close pending questions (all of them when `session_ids` is `None`) with an explicit outcome.
    pub fn close_questions(&self, session_ids: Option<&HashSet<String>>, reason: &str) {
        let ids: Vec<String> = self
            .state()
            .questions
            .iter()
            .filter(|(_, wait)| session_ids.is_none_or(|ids| ids.contains(&wait.question.session_id)))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.close_question(&id, reason);
        }
    }

    /// Record a tombstone, so a late reply gets 409 (`CoreApi::mark_question_resolved`).
    pub fn mark_question_resolved(&self, question_id: &str, outcome: &str) {
        remember(&mut self.state(), question_id, outcome);
    }
}

fn remember(state: &mut State, question_id: &str, outcome: &str) {
    match state.resolved_questions.iter_mut().find(|(id, _)| id == question_id) {
        Some(entry) => entry.1 = outcome.to_owned(),
        None => state.resolved_questions.push_back((question_id.to_owned(), outcome.to_owned())),
    }
    while state.resolved_questions.len() > MAX_RESOLVED_QUESTIONS {
        state.resolved_questions.pop_front();
    }
}
