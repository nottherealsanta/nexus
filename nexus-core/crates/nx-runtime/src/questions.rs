//! runtime.py 6736-6842: questions and shutdown helpers.

use std::collections::HashSet;

use nx_types::{CoreError, EventSink, Publish, questions as question_contract};
use serde_json::Value;

use crate::{Runtime, common, state::PendingQuestionWait};

const MAX_RESOLVED_QUESTIONS: usize = 256;
const INTERRUPTED: &str = "the turn or code cell was interrupted";

impl Runtime {
    /// Publish `question.asked`, wait for a validated answer, then return the model-visible result.
    pub async fn ask_user(
        &self,
        session_id: &str,
        call_id: Option<String>,
        questions: Vec<Value>,
    ) -> Result<String, CoreError> {
        let question = question_contract::PendingQuestion {
            id: nx_base::ids::new_id("qst"),
            session_id: session_id.to_owned(),
            call_id,
            questions: questions.clone(),
            created: nx_base::time::now(),
            closed: false,
        };
        let (reply, receive) = tokio::sync::oneshot::channel();
        {
            let mut state = self.state();
            state.questions.insert(
                question.id.clone(),
                PendingQuestionWait { question: question.clone(), reply },
            );
        }
        let _ = self.bus.publish(
            "question.asked",
            question.json(),
            Publish::session(session_id),
        );

        let answers = match receive.await {
            Ok(Ok(answers)) => answers,
            Ok(Err(reason)) => return Err(common::conflict(reason)),
            Err(_) => {
                self._close_question(&question, INTERRUPTED);
                return Err(common::conflict(INTERRUPTED));
            }
        };
        Ok(question_contract::result_text(&questions, &answers))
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
        answers: Value,
        via: Option<&str>,
        heard: Option<&str>,
    ) -> Result<(), CoreError> {
        let request = {
            let state = self.state();
            if let Some(wait) = state.questions.get(question_id) {
                if wait.question.session_id != session_id {
                    return Err(common::not_found(format!("no pending question {question_id}")));
                }
                wait.question.clone()
            } else if let Some((_, outcome)) = state
                .resolved_questions
                .iter()
                .find(|(id, _)| id == question_id)
            {
                return Err(common::conflict(format!(
                    "question {question_id} is already {outcome}; a question request resolves once"
                )));
            } else {
                return Err(common::not_found(format!("no pending question {question_id}")));
            }
        };

        let validated = question_contract::validate_answers(&request.questions, &answers)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
        let wait = {
            let mut state = self.state();
            let Some(wait) = state.questions.shift_remove(question_id) else {
                return Err(question_resolved_error(&state, question_id));
            };
            remember_question(&mut state, question_id, "answered");
            wait
        };

        let mut event = question_contract::replied_event(&request, "answered", validated.clone(), None);
        if let Some(origin) = via {
            event["origin"] = Value::String(origin.to_owned());
            if let Some(heard) = heard.filter(|value| !value.is_empty()) {
                event["heard"] = Value::String(heard.chars().take(500).collect());
            }
        }
        let _ = self.bus.publish(
            "question.replied",
            event,
            Publish::session(session_id),
        );
        let _ = wait.reply.send(Ok(validated));
        Ok(())
    }

    fn _close_question(&self, request: &question_contract::PendingQuestion, reason: &str) {
        let wait = {
            let mut state = self.state();
            let Some(wait) = state.questions.shift_remove(&request.id) else {
                return;
            };
            remember_question(&mut state, &request.id, "cancelled");
            wait
        };
        let _ = self.bus.publish(
            "question.replied",
            question_contract::replied_event(request, "cancelled", Vec::new(), Some(reason)),
            Publish::session(request.session_id.clone()),
        );
        let _ = wait.reply.send(Err(reason.to_owned()));
    }

    /// Close pending questions (all of them when `session_ids` is `None`) with an explicit outcome.
    pub fn close_questions(&self, session_ids: Option<&HashSet<String>>, reason: &str) {
        let closed: Vec<_> = {
            let mut state = self.state();
            let ids: Vec<_> = state
                .questions
                .iter()
                .filter(|(_, wait)| {
                    session_ids.is_none_or(|ids| ids.contains(&wait.question.session_id))
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter()
                .filter_map(|id| {
                    let wait = state.questions.shift_remove(id)?;
                    remember_question(&mut state, id, "cancelled");
                    Some(wait)
                })
                .collect()
        };
        for wait in closed {
            let _ = self.bus.publish(
                "question.replied",
                question_contract::replied_event(
                    &wait.question,
                    "cancelled",
                    Vec::new(),
                    Some(reason),
                ),
                Publish::session(wait.question.session_id.clone()),
            );
            let _ = wait.reply.send(Err(reason.to_owned()));
        }
    }
}

fn remember_question(state: &mut crate::State, question_id: &str, outcome: &str) {
    state.resolved_questions.push_back((question_id.to_owned(), outcome.to_owned()));
    while state.resolved_questions.len() > MAX_RESOLVED_QUESTIONS {
        state.resolved_questions.pop_front();
    }
}

fn question_resolved_error(state: &crate::State, question_id: &str) -> CoreError {
    if let Some((_, outcome)) = state.resolved_questions.iter().find(|(id, _)| id == question_id) {
        common::conflict(format!(
            "question {question_id} is already {outcome}; a question request resolves once"
        ))
    } else {
        common::not_found(format!("no pending question {question_id}"))
    }
}
