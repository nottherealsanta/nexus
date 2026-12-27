//! Store rows that cross crate lines (`store.py` dataclasses). `nx-store` reads and writes them.

use serde_json::Value;

use crate::Message;

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: String,
    pub path: String,
    pub name: String,
    pub created: f64,
    pub updated: f64,
    pub revision: i64,
    pub hidden: i64,
    pub position: i64,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub directory: String,
    pub title: String,
    pub model: String,
    pub permission: String,
    pub created: f64,
    pub updated: f64,
    pub effort: Option<String>,
    pub agent: String,
    pub parent_id: Option<String>,
    pub parent_call_id: Option<String>,
    pub launched_by: String,
    /// A JSON list, as stored.
    pub disabled_tools: String,
    pub archived: i64,
    pub revision: i64,
    pub continued_from: Option<String>,
    pub kind: String,
    pub topic: Option<String>,
    pub topic_seq: i64,
    pub fork: Option<String>,
    pub report_to: Option<String>,
    pub report_pending: i64,
    pub carried_to: Option<String>,
    pub resume_marker: Option<String>,
    pub last_user_message_at: Option<f64>,
    pub run_started_at: Option<f64>,
}

impl Session {
    pub fn disabled(&self) -> Vec<String> {
        serde_json::from_str(if self.disabled_tools.is_empty() { "[]" } else { &self.disabled_tools })
            .unwrap_or_default()
    }

    /// `{"parent_id", "inherited"}` for a fork.
    pub fn fork_info(&self) -> Option<Value> {
        self.fork.as_deref().filter(|f| !f.is_empty()).and_then(|f| serde_json::from_str(f).ok())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StoredMessage {
    pub id: String,
    pub session_id: String,
    pub seq: i64,
    pub message: Message,
    pub created: f64,
    pub delivery: Option<String>,
    pub origin: Option<String>,
    pub notices: Vec<Value>,
}
