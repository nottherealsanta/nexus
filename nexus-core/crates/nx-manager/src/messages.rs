//! In-memory result records for accepted channel and Manager messages, and how a client waits for one.

use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};
use tokio::sync::watch;

pub const MESSAGE_RECORD_LIMIT: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MessageKey {
    pub origin: String,
    /// The chat a channel message belongs to; `None` for the Manager's single conversation.
    pub chat_id: Option<String>,
    pub message_id: String,
}

impl MessageKey {
    pub fn manager(origin: &str, message_id: &str) -> Self {
        Self { origin: origin.to_owned(), chat_id: None, message_id: message_id.to_owned() }
    }

    pub fn channel(chat_id: &str, message_id: &str) -> Self {
        Self { origin: "whatsapp".into(), chat_id: Some(chat_id.to_owned()), message_id: message_id.to_owned() }
    }
}

#[derive(Debug)]
pub struct MessageRecord {
    pub origin: String,
    pub chat_id: Option<String>,
    pub message_id: String,
    pub turn_id: Option<String>,
    pub session_id: Option<String>,
    pub status: String,
    pub text: Option<String>,
    pub error: Option<Value>,
    changed: watch::Sender<Value>,
}

impl MessageRecord {
    fn new(key: MessageKey, turn_id: Option<String>, session_id: Option<String>, status: &str) -> Self {
        let (changed, _) = watch::channel(Value::Null);
        let record = Self {
            origin: key.origin,
            chat_id: key.chat_id,
            message_id: key.message_id,
            turn_id,
            session_id,
            status: status.into(),
            text: None,
            error: None,
            changed,
        };
        record.publish();
        record
    }

    pub fn manager(key: MessageKey, turn_id: String) -> Self {
        Self::new(key, Some(turn_id), None, "queued")
    }

    pub fn channel(key: MessageKey, session_id: String, status: &str) -> Self {
        Self::new(key, None, Some(session_id), status)
    }

    pub fn view(&self) -> Value {
        if let Some(session_id) = &self.session_id {
            json!({
                "message_id": self.message_id,
                "session_id": session_id,
                "status": self.status,
                "text": self.text,
                "error": self.error,
            })
        } else {
            json!({
                "message_id": self.message_id,
                "turn_id": self.turn_id,
                "status": self.status,
                "text": self.text,
                "error": self.error,
            })
        }
    }

    pub fn accepted_view(&self) -> Value {
        if let Some(session_id) = &self.session_id {
            json!({
                "message_id": self.message_id,
                "session_id": session_id,
                "status": self.status,
            })
        } else {
            json!({
                "message_id": self.message_id,
                "turn_id": self.turn_id,
                "status": self.status,
            })
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Value> {
        self.changed.subscribe()
    }

    fn publish(&self) {
        self.changed.send_replace(self.view());
    }

    pub fn is_final(&self) -> bool {
        is_final_status(&self.status)
    }
}

pub fn is_final_status(status: &str) -> bool {
    matches!(status, "stored" | "completed" | "failed" | "interrupted")
}

/// Bounded message records: finished ones are dropped oldest first beyond the limit.
#[derive(Default)]
pub struct MessageTracker {
    records: HashMap<MessageKey, MessageRecord>,
    finished: HashMap<Option<String>, VecDeque<MessageKey>>,
}

impl MessageTracker {
    pub fn insert(&mut self, record: MessageRecord) {
        let key = MessageKey { origin: record.origin.clone(), chat_id: record.chat_id.clone(), message_id: record.message_id.clone() };
        let chat = record.chat_id.clone();
        if record.is_final() {
            self.finished.entry(chat.clone()).or_default().push_back(key.clone());
            self.records.insert(key, record);
            self.trim(chat.as_deref());
        } else {
            self.records.insert(key, record);
        }
    }

    fn trim(&mut self, chat: Option<&str>) {
        let chat = chat.map(str::to_owned);
        let mut dropped = Vec::new();
        if let Some(finished) = self.finished.get_mut(&chat) {
            while finished.len() > MESSAGE_RECORD_LIMIT {
                let Some(old) = finished.pop_front() else { break };
                dropped.push(old);
            }
        }
        for old in dropped {
            if self.records.get(&old).is_some_and(MessageRecord::is_final) {
                self.records.remove(&old);
            }
        }
    }

    pub fn record(&self, key: &MessageKey) -> Option<&MessageRecord> {
        self.records.get(key)
    }

    pub fn get_view(&self, key: &MessageKey) -> Option<Value> {
        self.records.get(key).map(MessageRecord::view)
    }

    pub fn lookup(&self, key: &MessageKey) -> Option<(Value, watch::Receiver<Value>)> {
        let record = self.records.get(key)?;
        Some((record.view(), record.subscribe()))
    }

    pub fn set_running(&mut self, key: &MessageKey) {
        if let Some(record) = self.records.get_mut(key)
            && record.status == "queued"
        {
            record.status = "running".into();
            record.publish();
        }
    }

    pub fn finish(&mut self, key: &MessageKey, status: &str, text: Option<String>, error: Option<Value>) {
        {
            let Some(record) = self.records.get_mut(key) else { return };
            if record.is_final() {
                return;
            }
            record.status = status.to_owned();
            record.text = text;
            record.error = error;
            record.publish();
        }
        if !is_final_status(status) {
            return;
        }
        let chat = key.chat_id.clone();
        self.finished.entry(chat.clone()).or_default().push_back(key.clone());
        self.trim(chat.as_deref());
    }
}

/// Wait for a record to become final, up to `wait` seconds.
pub async fn wait_message<F>(key: &MessageKey, wait: f64, lookup: F) -> Option<Value>
where
    F: Fn(&MessageKey) -> Option<(Value, watch::Receiver<Value>)>,
{
    let (mut view, mut changed) = lookup(key)?;
    if wait <= 0.0 || view["status"].as_str().is_some_and(is_final_status) {
        return Some(view);
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs_f64(wait);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return lookup(key).map(|(view, _)| view).or(Some(view));
        }
        tokio::select! {
            result = changed.changed() => {
                if result.is_err() {
                    return lookup(key).map(|(view, _)| view).or(Some(view));
                }
                let next = changed.borrow_and_update().clone();
                if next.is_null() {
                    return Some(view);
                }
                if next["status"].as_str().is_some_and(is_final_status) {
                    return Some(next);
                }
                view = next;
            }
            () = tokio::time::sleep(remaining) => {
                return lookup(key).map(|(view, _)| view).or(Some(view));
            }
        }
    }
}
