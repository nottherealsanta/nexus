//! runtime.py 6736-6842: questions and shutdown helpers.

use std::collections::HashSet;

use crate::Runtime;

impl Runtime {
    pub fn close_questions(&self, session_ids: Option<&HashSet<String>>, reason: &str) {
        let closed: Vec<_> = {
            let mut state = self.state();
            let ids: Vec<String> = state
                .questions
                .iter()
                .filter(|(_, wait)| session_ids.is_none_or(|ids| ids.contains(&wait.question.session_id)))
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| state.questions.shift_remove(id)).collect()
        };
        for wait in closed {
            // A gone receiver means the asking tool was already cancelled.
            let _ = wait.reply.send(Err(reason.to_string()));
        }
    }
}
