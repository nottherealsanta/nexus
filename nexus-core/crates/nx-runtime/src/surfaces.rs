//! Runtime browser and workspace/session surfaces ported from `runtime.py`.

use std::path::Path;
use nx_types::CoreError;

use crate::Runtime;

impl Runtime {
    /// Refuse a move into a worktree while Core is deleting it.
    pub(crate) fn check_removing_worktree(&self, directory: &Path) -> Result<(), CoreError> {
        let target = nx_types::resolve_path(directory);
        if self.state().removing_worktrees.iter().any(|root| target.starts_with(root)) {
            return Err(CoreError::bad_request(format!(
                "{target} is inside a worktree being deleted; wait for deletion to finish"
            )));
        }
        Ok(())
    }
}

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};

use nx_types::{Message, Part, Role, Text, ToolResult};
use serde_json::{Value, json};

const DATA_URL_CACHE_CHARS: usize = 64_000_000;
static DATA_URLS: LazyLock<Mutex<VecDeque<((String, String), String)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
static VISION: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let a = group[0];
        let b = group.get(1).copied().unwrap_or(0);
        let c = group.get(2).copied().unwrap_or(0);
        encoded.push(ALPHABET[(a >> 2) as usize] as char);
        encoded.push(ALPHABET[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
        encoded.push(if group.len() > 1 { ALPHABET[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char } else { '=' });
        encoded.push(if group.len() > 2 { ALPHABET[(c & 0x3f) as usize] as char } else { '=' });
    }
    encoded
}

impl Runtime {
    /// The request body for the next turn, without adding a user message.
    /// The provider request/body assembler is not exposed by this Rust runtime yet.
    pub fn context(&self, _session_id: &str) -> Result<Value, CoreError> {
        Err(CoreError::Internal("request context builder is unavailable in this runtime".into()))
    }

    /// The model's context window from the current catalog; catalog failures are unknown windows.
    pub async fn window_for(&self, model: &str) -> Option<i64> {
        let (provider, model_id) = nx_llm::hub::split_ref(model).ok()?;
        let (data, _) = nx_llm::catalog::load(false).await.ok()?;
        nx_llm::catalog::models_for(&data, &provider)
            .into_iter()
            .find(|item| item.id == model_id)
            .and_then(|item| item.context)
    }

    /// The cached catalog window only; this synchronous path never downloads the catalog.
    pub(crate) fn cached_window_for(model: &str) -> Option<i64> {
        let (provider, model_id) = nx_llm::hub::split_ref(model).ok()?;
        let path = nx_llm::catalog::cache_path()?;
        let data: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        nx_llm::catalog::models_for(&data, &provider)
            .into_iter()
            .find(|item| item.id == model_id)
            .and_then(|item| item.context)
    }

    /// Unknown, dynamic and unreadable catalogs do not positively exclude a model.
    pub(crate) fn in_catalog(reference: &str) -> bool {
        let Ok((provider, model_id)) = nx_llm::hub::split_ref(reference) else { return true };
        let Some(path) = nx_llm::catalog::cache_path() else { return true };
        let Ok(bytes) = std::fs::read(path) else { return true };
        let Ok(data) = serde_json::from_slice::<Value>(&bytes) else { return true };
        let models = nx_llm::catalog::models_for(&data, &provider);
        models.is_empty() || models.iter().any(|item| item.id == model_id)
    }

    /// Unknown catalog models are treated as image-capable; explicit external CLI backends are not.
    pub async fn image_input(&self, reference: &str) -> bool {
        if reference.split('/').next().is_some_and(|p| matches!(p, "claude-code" | "agy")) {
            return false;
        }
        let answer = nx_llm::catalog::image_input(reference).await;
        VISION.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(reference.to_owned(), answer);
        answer
    }

    /// Encode a content-addressed artifact as a cached data URL. Blobs are immutable; a removed blob misses.
    pub(crate) fn data_url(&self, sha: &str, mime: &str) -> Result<String, CoreError> {
        let key = (sha.to_owned(), mime.to_owned());
        let mut cache = DATA_URLS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = cache.iter().position(|(k, _)| k == &key).map(|index| cache.remove(index).map(|(_, v)| v)).flatten();
        if let Some(value) = found {
            if nx_store::artifacts::blob_path(sha).is_ok_and(|path| path.exists()) {
                cache.push_back((key, value.clone()));
                return Ok(value);
            }
        }
        drop(cache);

        let raw = nx_store::artifacts::read_blob(sha)?;
        let url = format!("data:{mime};base64,{}", base64_encode(&raw));
        let mut cache = DATA_URLS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.push_back((key, url.clone()));
        let mut total: usize = cache.iter().map(|(_, value)| value.chars().count()).sum();
        while total > DATA_URL_CACHE_CHARS && cache.len() > 1 {
            if let Some((_, removed)) = cache.pop_front() {
                total = total.saturating_sub(removed.chars().count());
            }
        }
        Ok(url)
    }

    /// Prepare a tool result's images for the provider without changing stored history.
    pub fn render_media(&self, message: &Message, model: &str) -> Result<Message, CoreError> {
        if message.role == Role::User {
            return self.render_user_images(message);
        }
        if message.role != Role::Tool || !message.parts.iter().any(|p| matches!(p, Part::ToolResult(r) if !r.media.is_empty())) {
            return Ok(message.clone());
        }
        let sendable = VISION.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(model).copied().unwrap_or(true);
        let mut parts = Vec::with_capacity(message.parts.len());
        for part in &message.parts {
            let Part::ToolResult(result) = part else {
                parts.push(part.clone());
                continue;
            };
            if result.media.is_empty() {
                parts.push(part.clone());
                continue;
            }
            let mut media = Vec::new();
            let mut missed = 0usize;
            for item in &result.media {
                let record = self.store.peek(|db| {
                    db.map("select sha, mime from artifact where id = ?", [&item.artifact], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                })?;
                let Some((sha, _stored_mime)) = record.filter(|_| sendable) else {
                    missed += 1;
                    continue;
                };
                match self.data_url(&sha, &item.mime) {
                    Ok(data_url) => {
                        let mut item = item.clone();
                        item.data_url = Some(data_url);
                        media.push(item);
                    }
                    Err(_) => missed += 1,
                }
            }
            let mut output = result.output.clone();
            if missed > 0 {
                let why = if sendable { "its bytes are no longer stored" } else { "this model takes no image input" };
                output.push_str(&format!("\n[{missed} image{} not sent: {why}]", if missed == 1 { "" } else { "s" }));
            }
            parts.push(Part::ToolResult(ToolResult { output, media, ..result.clone() }));
        }
        Ok(Message::new(message.role, parts))
    }

    fn render_user_images(&self, message: &Message) -> Result<Message, CoreError> {
        if !message.parts.iter().any(|part| matches!(part, Part::Image(image) if image.data_url.is_none())) {
            return Ok(message.clone());
        }
        let mut parts = Vec::with_capacity(message.parts.len());
        for part in &message.parts {
            let Part::Image(image) = part else {
                parts.push(part.clone());
                continue;
            };
            if image.data_url.is_some() {
                parts.push(part.clone());
                continue;
            }
            let record = if let Some(artifact) = image.artifact.as_deref() {
                self.store.peek(|db| db.map("select sha, mime from artifact where id = ?", [artifact], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                }))?
            } else {
                None
            };
            if let Some((sha, stored_mime)) = record {
                match self.data_url(&sha, image.mime.as_deref().unwrap_or(&stored_mime)) {
                    Ok(data_url) => {
                        let mut image = image.clone();
                        image.data_url = Some(data_url);
                        parts.push(Part::Image(image));
                    }
                    Err(_) => parts.push(Part::Text(Text { text: format!("[image {} not sent: its bytes are no longer stored]", image.name) })),
                }
            } else {
                parts.push(Part::Text(Text { text: format!("[image {} not sent: its bytes are no longer stored]", image.name) }));
            }
        }
        Ok(Message::new(message.role, parts))
    }

    /// Input token count from the newest request reporting usage, if it used this model.
    pub fn measured_input(&self, session_id: &str, model: &str) -> Result<Option<i64>, CoreError> {
        let row = self.store.peek(|db| db.one(
            "select model, input_tokens from turn_request where session_id = ? and input_tokens is not null order by started desc, rowid desc limit 1",
            [session_id],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<i64>>(1)?)),
        ))?;
        Ok(row.and_then(|(found_model, tokens)| (found_model.as_deref() == Some(model)).then_some(tokens).flatten()))
    }

    /// The effect of changing the selected model or agent on the provider's request-prefix cache.
    pub fn switch_cost(&self, session_id: &str, model: Option<&str>, agent: Option<&str>) -> Result<Value, CoreError> {
        let session = self.session(session_id)?;
        let current = self.session_json(&session, None);
        let current_model = current.get("model").and_then(Value::as_str).unwrap_or_default();
        let mut reasons = Vec::new();
        if let Some(model) = model {
            if !model.is_empty() {
                nx_llm::hub::split_ref(model).map_err(|error| CoreError::bad_request(error.to_string()))?;
            }
            let target = (!model.is_empty()).then_some(model);
            if let Some(target) = target.filter(|target| *target != current_model) {
                reasons.push(format!("model {current_model} -> {target}: the provider caches the prefix per model"));
            } else if target.is_none() && current.get("model_source").and_then(Value::as_str) == Some("session") {
                reasons.push("model returns to the agent's choice: the provider caches the prefix per model".to_owned());
            }
        }
        if let Some(agent) = agent.filter(|agent| *agent != session.agent.as_str()) {
            reasons.push(format!("agent {} -> {agent}: the system prompt and tool definitions come first in the request, so everything after them is a new prefix", session.agent));
        }
        let row = self.store.peek(|db| db.one(
            "select input_tokens, cached_input_tokens from turn_request where session_id = ? and input_tokens is not null order by started desc, rowid desc limit 1",
            [session_id],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
        ))?;
        let (input, cached) = row.map_or((None, None), |(input, cached)| (input, Some(cached.unwrap_or(0))));
        let lost = !reasons.is_empty() && cached.unwrap_or(0) != 0;
        Ok(json!({"session_id": session_id, "cache_lost": lost, "reasons": reasons,
            "cached_tokens": cached, "input_tokens": input}))
    }

    /// Add context-window usage and estimates to the next request body.
    /// Request assembly is not ported yet, so usage cannot be computed reliably.
    pub async fn context_usage(
        &self,
        _session_id: &str,
        _summary: bool,
        _breakdown: bool,
    ) -> Result<Value, CoreError> {
        Err(CoreError::Internal("context usage requires the unported request context builder".into()))
    }
}

// Last Python function ported in this range: switch_cost.
