//! Outgoing messages to the user's direct WhatsApp chat and delivery of a routine's message into the agent's
//! and Knuth's current conversations.
//!
//! Entries live in the existing preference table (`outbox.message.<id>`), so there is no schema migration.
//! The bridge fetches waiting entries oldest first, sends them and reports the outcome; a report is
//! idempotent and a message waiting more than three hours is marked failed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use nx_base::compat::py_strip;
use nx_services::automations::service::{Tell, Teller};
use nx_store::Store;
use nx_types::{CoreError, Message, Part, Role, Session, Text};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use crate::registry::Registry;
use crate::service::ManagerService;

pub const PREFIX: &str = "outbox.message.";
pub const EXPIRE_SECONDS: f64 = 3.0 * 3600.0;
pub const MAX_WAITING: usize = 20;

fn key_hash(key: &str) -> String {
    Sha256::digest(key.as_bytes()).iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

/// Who an outbox message goes to. Only the user's own direct chat is allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboxRecipient {
    Owner,
}

impl OutboxRecipient {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutboxMessage {
    pub id: String,
    pub to: OutboxRecipient,
    /// The General agent that sent it.
    pub agent: String,
    pub text: String,
    /// The channel the user asked through (`whatsapp`).
    pub origin: String,
    /// `waiting`, `sent` or `failed`.
    pub state: String,
    pub created: f64,
    pub message_id: Option<String>,
    pub error: Option<String>,
    /// How long a waiting message lasts; absent means `EXPIRE_SECONDS`.
    pub expire_seconds: Option<f64>,
}

impl OutboxMessage {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "to": self.to.as_str(),
            "agent": self.agent,
            "text": self.text,
            "origin": self.origin,
            "state": self.state,
            "created": self.created,
            "message_id": self.message_id,
            "error": self.error,
            "expire_seconds": self.expire_seconds,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_owned();
        let to = OutboxRecipient::parse(value.get("to").and_then(Value::as_str)?)?;
        Some(Self {
            id,
            to,
            agent: value.get("agent").and_then(Value::as_str).unwrap_or("").to_owned(),
            text: value.get("text").and_then(Value::as_str).unwrap_or("").to_owned(),
            origin: value.get("origin").and_then(Value::as_str).unwrap_or("whatsapp").to_owned(),
            state: value.get("state").and_then(Value::as_str).unwrap_or("waiting").to_owned(),
            created: value.get("created").and_then(Value::as_f64).unwrap_or(0.0),
            message_id: value.get("message_id").and_then(Value::as_str).map(str::to_owned),
            error: value.get("error").and_then(Value::as_str).map(str::to_owned),
            expire_seconds: value.get("expire_seconds").and_then(Value::as_f64),
        })
    }

    /// The `GET /api/channel/outbox` item.
    pub fn api_json(&self) -> Value {
        json!({"id": self.id, "to": self.to.as_str(), "text": self.text, "created": self.created})
    }

    pub fn report_json(&self) -> Value {
        json!({
            "id": self.id,
            "to": self.to.as_str(),
            "status": self.state,
            "state": self.state,
            "message_id": self.message_id,
            "error": self.error,
        })
    }
}

pub struct OutboxService {
    store: Store,
    registry: Arc<Registry>,
    lock: Mutex<()>,
    key_locks: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    notify: Notify,
}

impl OutboxService {
    pub fn new(store: Store, registry: Arc<Registry>) -> Arc<Self> {
        Arc::new(Self {
            store,
            registry,
            lock: Mutex::new(()),
            key_locks: Mutex::new(HashMap::new()),
            notify: Notify::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn key_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.key_locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lock) = locks.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, weak| weak.strong_count() > 0);
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key.to_owned(), Arc::downgrade(&lock));
        lock
    }

    fn load(&self, id: &str) -> Result<Option<OutboxMessage>, CoreError> {
        let raw = self
            .store
            .db()
            .preference(&format!("{PREFIX}{id}"))
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        Ok(raw.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()).as_ref().and_then(OutboxMessage::from_json))
    }

    fn save(&self, message: &OutboxMessage) -> Result<(), CoreError> {
        self.store
            .db()
            .set_preference(&format!("{PREFIX}{}", message.id), Some(&message.to_json().to_string()))
            .map_err(|e| CoreError::Internal(e.to_string()))
    }

    fn all(&self) -> Result<Vec<OutboxMessage>, CoreError> {
        let rows = self
            .store
            .db()
            .preferences_with_prefix(PREFIX)
            .map_err(|e| CoreError::Internal(e.to_string()))?;
        Ok(rows
            .into_iter()
            .filter_map(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
            .filter_map(|value| OutboxMessage::from_json(&value))
            .collect())
    }

    /// Mark waiting messages older than their record's expiry failed.
    fn expire_locked(&self) -> Result<(), CoreError> {
        let now = nx_base::time::now();
        for mut message in self.all()? {
            let expire_seconds = message.expire_seconds.unwrap_or(EXPIRE_SECONDS);
            if message.state == "waiting" && now - message.created > expire_seconds {
                let hours = expire_seconds / 3600.0;
                let named = if hours.fract() == 0.0 { format!("{}", hours as i64) } else { format!("{hours}") };
                message.state = "failed".into();
                message.error = Some(format!("expired after {named} hours"));
                self.save(&message)?;
            }
        }
        Ok(())
    }

    fn waiting_locked(&self, origin: &str) -> Result<Vec<OutboxMessage>, CoreError> {
        self.expire_locked()?;
        let mut messages: Vec<OutboxMessage> = self
            .all()?
            .into_iter()
            .filter(|message| message.state == "waiting" && message.origin == origin)
            .collect();
        messages.sort_by(|a, b| a.created.total_cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
        messages.truncate(MAX_WAITING);
        Ok(messages)
    }

    /// Whether the bridge reported the keyed message sent.
    pub fn sent(&self, key: &str) -> Result<bool, CoreError> {
        Ok(self.load(&format!("outbox_{}", key_hash(key)))?.is_some_and(|message| message.state == "sent"))
    }

    pub fn list_waiting(&self, origin: &str) -> Result<Vec<OutboxMessage>, CoreError> {
        let _guard = self.lock();
        self.waiting_locked(origin)
    }

    /// Waiting messages for `origin`, oldest first (at most 20), waiting up to `wait` seconds when empty.
    pub async fn wait_messages(&self, origin: &str, wait: f64) -> Result<Vec<OutboxMessage>, CoreError> {
        let first = self.list_waiting(origin)?;
        if !first.is_empty() || wait <= 0.0 {
            return Ok(first);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(wait);
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            let messages = self.list_waiting(origin)?;
            if !messages.is_empty() {
                return Ok(messages);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(Vec::new());
            }
            let next_check = (now + Duration::from_millis(100)).min(deadline);
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(next_check) => {
                    if deadline <= next_check {
                        return self.list_waiting(origin);
                    }
                }
            }
        }
    }

    /// Report a message sent or failed. Repeating the same report returns the stored record; a different one
    /// conflicts. Unknown ids are 404.
    pub fn report(&self, id: &str, body: &Value) -> Result<OutboxMessage, CoreError> {
        let status = body
            .get("status")
            .and_then(Value::as_str)
            .filter(|status| matches!(*status, "sent" | "failed"))
            .ok_or_else(|| CoreError::Invalid("status must be 'sent' or 'failed'".into()))?;
        let message_id = match body.get("message_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => {
                let len = text.chars().count();
                if !(1..=200).contains(&len) {
                    return Err(CoreError::Invalid("message_id must be a string of 1-200 characters".into()));
                }
                Some(text.clone())
            }
            Some(_) => return Err(CoreError::Invalid("message_id must be a string of 1-200 characters".into())),
        };
        let error = match body.get("error") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => return Err(CoreError::Invalid("error must be a string".into())),
        };
        let _guard = self.lock();
        self.expire_locked()?;
        let Some(mut entry) =
            self.load(id).map_err(|e| CoreError::Internal(e.to_string()))?
        else {
            return Err(CoreError::NotFound("no outbox message with that id".into()));
        };
        if entry.state == "waiting" {
            entry.state = status.to_owned();
            entry.message_id = (status == "sent").then(|| message_id.clone()).flatten();
            entry.error = (status == "failed").then(|| error.clone()).flatten();
            self.save(&entry)?;
            return Ok(entry);
        }
        if entry.state == status && entry.message_id == message_id && entry.error == error {
            return Ok(entry);
        }
        Err(CoreError::conflict(format!("outbox message {id} was already reported as {}", entry.state)))
    }

    fn agent_name(&self, agent_id: &str) -> String {
        self.registry
            .agents()
            .find(agent_id)
            .map(|agent| agent.name.clone())
            .or_else(|| self.registry.service(agent_id).map(|service| service.agent_name()))
            .unwrap_or_else(|| agent_id.to_owned())
    }

    /// What the user reads on WhatsApp. Knuth is the contact he texts with, so only the others say who they are.
    fn signed(&self, agent_id: &str, text: &str) -> String {
        let text = py_strip(text);
        if agent_id == "knuth" { text.to_owned() } else { format!("{}: {text}", self.agent_name(agent_id)) }
    }

    /// Send a message that already stands in Knuth's conversation, once per key.
    pub fn send_once(&self, key: &str, text: &str, expire_seconds: f64) -> Result<(), CoreError> {
        let id = format!("outbox_{}", key_hash(key));
        self.enqueue_once(&id, "knuth", &self.signed("knuth", text), "whatsapp", expire_seconds).map(|_| ())
    }

    fn enqueue(&self, agent_id: &str, text: &str, origin: &str) -> Result<OutboxMessage, CoreError> {
        let _guard = self.lock();
        let now = nx_base::time::now();
        let message = OutboxMessage {
            id: format!("outbox_{}", nx_base::ids::token_hex(8)),
            to: OutboxRecipient::Owner,
            agent: agent_id.to_owned(),
            text: text.to_owned(),
            origin: origin.to_owned(),
            state: "waiting".into(),
            created: now,
            message_id: None,
            error: None,
            expire_seconds: None,
        };
        self.save(&message)?;
        self.notify.notify_one();
        Ok(message)
    }

    fn enqueue_once(
        &self,
        id: &str,
        agent_id: &str,
        text: &str,
        origin: &str,
        expire_seconds: f64,
    ) -> Result<(), CoreError> {
        let _guard = self.lock();
        if self.load(id)?.is_some() {
            return Ok(());
        }
        let message = OutboxMessage {
            id: id.to_owned(),
            to: OutboxRecipient::Owner,
            agent: agent_id.to_owned(),
            text: text.to_owned(),
            origin: origin.to_owned(),
            state: "waiting".into(),
            created: nx_base::time::now(),
            message_id: None,
            error: None,
            expire_seconds: Some(expire_seconds),
        };
        self.save(&message)?;
        self.notify.notify_one();
        Ok(())
    }

    fn dangling_tool_call(session: &Session, store: &Store) -> bool {
        let Ok(messages) = store.db().messages(&session.id) else { return false };
        let Some(last) = messages.last() else { return false };
        last.message.role == Role::Assistant
            && matches!(last.message.parts.last(), Some(Part::ToolCall(_)))
    }

    fn conversation_busy(&self, svc: &ManagerService, session: &Session) -> bool {
        svc.runtime.is_running(&session.id)
            || svc.is_working()
            || svc.queue_len() > 0
            || Self::dangling_tool_call(session, &self.store)
    }

    /// Append an assistant message to the service's current unarchived conversation, creating one when there
    /// is none, but only while no turn is working and not between a tool call and its result.
    async fn deliver(
        &self,
        svc: &Arc<ManagerService>,
        text: String,
        origin: String,
        tainted: bool,
    ) -> Result<(), CoreError> {
        loop {
            svc.require_available().map_err(CoreError::conflict)?;
            if svc.current_episode().filter(|session| session.archived == 0).is_none() {
                let session = svc.ensure_conversation().await.map_err(|e| CoreError::Internal(e.to_string()))?;
                if self.conversation_busy(svc, &session) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            }
            let _admission = svc.lock.lock().await;
            let Some(session) = svc.current_episode().filter(|session| session.archived == 0) else {
                continue;
            };
            if self.conversation_busy(svc, &session) {
                drop(_admission);
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            let message = Message::new(Role::Assistant, vec![Part::Text(Text::new(text))]);
            let stored = svc
                .store
                .db()
                .append_message(&session.id, &message, Some(&origin), &[])
                .map_err(|e| CoreError::Internal(e.to_string()))?;
            let _ = svc.runtime.publish_message(&session.id, &stored);
            if tainted {
                crate::taint::mark_episode_tainted(svc, &session.id);
            }
            return Ok(());
        }
    }

    fn session_holding_message(&self, message_id: &str) -> Option<String> {
        for session in self.store.db().sessions(None, "include", Some("manager")).ok().unwrap_or_default() {
            let Ok(messages) = self.store.db().messages(&session.id) else { continue };
            if messages.iter().any(|stored| stored.id == message_id) {
                return Some(session.id);
            }
        }
        None
    }

    fn mark_holding_tainted(&self, svc: &ManagerService, key: &str) {
        let Ok(Some(message_id)) = self.store.db().preference(key) else { return };
        if let Some(session_id) = self.session_holding_message(&message_id) {
            crate::taint::mark_episode_tainted(svc, &session_id);
        }
    }

    /// Append an assistant message once per key, waiting for the conversation like `deliver`.
    async fn deliver_once(
        &self,
        svc: &Arc<ManagerService>,
        text: String,
        origin: String,
        tainted: bool,
        key: &str,
    ) -> Result<(), CoreError> {
        if self.store.db().preference(key).map_err(|e| CoreError::Internal(e.to_string()))?.is_some() {
            if tainted {
                self.mark_holding_tainted(svc, key);
            }
            return Ok(());
        }
        loop {
            svc.require_available().map_err(CoreError::conflict)?;
            if svc.current_episode().filter(|session| session.archived == 0).is_none() {
                let session = svc.ensure_conversation().await.map_err(|e| CoreError::Internal(e.to_string()))?;
                if self.conversation_busy(svc, &session) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            }
            let _admission = svc.lock.lock().await;
            let Some(session) = svc.current_episode().filter(|session| session.archived == 0) else {
                continue;
            };
            if self.conversation_busy(svc, &session) {
                drop(_admission);
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            let message = Message::new(Role::Assistant, vec![Part::Text(Text::new(text.clone()))]);
            let stored = svc
                .store
                .db()
                .append_message_once(&session.id, &message, Some(&origin), key)
                .map_err(|e| CoreError::Internal(e.to_string()))?;
            match stored {
                Some(stored) => {
                    let _ = svc.runtime.publish_message(&session.id, &stored);
                    if tainted {
                        crate::taint::mark_episode_tainted(svc, &session.id);
                    }
                }
                None => {
                    if tainted {
                        self.mark_holding_tainted(svc, key);
                    }
                }
            }
            return Ok(());
        }
    }
}

#[async_trait]
impl Teller for OutboxService {
    async fn tell(
        &self,
        agent_id: &str,
        _routine_name: &str,
        text: &str,
        whatsapp: bool,
        tainted: bool,
    ) -> Result<(), CoreError> {
        let prefixed = self.signed(agent_id, text);
        if whatsapp {
            self.enqueue(agent_id, &prefixed, "whatsapp")?;
        }
        let Some(agent_service) = self.registry.service(agent_id) else {
            return Err(CoreError::conflict(format!("General agent {:?} is not available", agent_id)));
        };
        self.deliver(&agent_service, text.to_owned(), "automation".into(), tainted).await?;
        if whatsapp
            && let Some(knuth) = self.registry.service("knuth")
        {
            self.deliver(&knuth, prefixed, agent_id.to_owned(), tainted).await?;
        }
        Ok(())
    }

    async fn tell_once(&self, tell: Tell) -> Result<(), CoreError> {
        let hash = key_hash(&tell.key);
        let lock = self.key_lock(&tell.key);
        let _guard = lock.lock().await;
        let prefixed = self.signed(&tell.agent_id, &tell.text);
        if tell.whatsapp {
            self.enqueue_once(&format!("outbox_{hash}"), &tell.agent_id, &prefixed, "whatsapp", tell.expire_seconds)?;
        }
        let Some(agent_service) = self.registry.service(&tell.agent_id) else {
            return Err(CoreError::conflict(format!("General agent {:?} is not available", tell.agent_id)));
        };
        let agent_key = format!("outbox.told.{hash}.{}", tell.agent_id);
        let to_agent =
            self.deliver_once(&agent_service, tell.text.clone(), "automation".into(), tell.tainted, &agent_key);
        let knuth = self.registry.service("knuth").filter(|_| tell.whatsapp && tell.agent_id != "knuth");
        let to_knuth = async {
            let Some(knuth) = &knuth else { return Ok(()) };
            let key = format!("outbox.told.{hash}.knuth");
            self.deliver_once(knuth, prefixed, tell.agent_id.clone(), tell.tainted, &key).await
        };
        // Together: a busy agent must not keep Knuth from knowing a message the user can already answer.
        let (to_agent, to_knuth) = tokio::join!(to_agent, to_knuth);
        to_agent.and(to_knuth)
    }
}
