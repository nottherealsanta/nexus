//! Channel chats: restricted sessions for WhatsApp groups and approved direct chats.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use nx_store::NewSession;
use nx_types::{
    AgentSpec, CoreError, Message, Part, Publish, Role, Session, StoredMessage, Text, Tool, ToolContext, ToolError,
    ToolOutput, ToolSpec,
};

use crate::context::neutralize;
use crate::messages::{MessageKey, MessageRecord, MessageTracker, wait_message};
use crate::service::{AttachedImages, ManagerService, SayError, error_for, validated_images};

const CHAT_PROMPT: &str = include_str!("channel_prompt.txt");
const CHATS_PREF: &str = "channel.whatsapp.chats";
const MESSAGE_PREF_PREFIX: &str = "channel.whatsapp.message.";
const CHANNEL_TOOLS: [&str; 2] = ["web_search", "web_fetch"];
const DAILY_ANSWER_LIMIT: usize = 30;
const ROLLOVER_MESSAGES: usize = 400;
const ROLLOVER_TOKENS: usize = 60_000;
const ROLLOVER_KEEP: usize = 50;
const CHAT_MAX_STEPS: usize = 20;
const NAME_CHARS: usize = 60;
const QUOTED_CHARS: usize = 1000;
const DURABLE_MESSAGE_LIMIT: usize = 2000;
const DURABLE_MESSAGE_TTL: f64 = 30.0 * 24.0 * 3600.0;

#[derive(Clone, Debug)]
struct QuotedInbound {
    text: String,
    sender_name: String,
    from_nexus: bool,
}

#[derive(Clone, Debug)]
struct Inbound {
    chat_id: String,
    chat_name: String,
    chat_kind: String,
    message_id: String,
    sender_name: String,
    sender_role: String,
    text: String,
    quoted: Option<QuotedInbound>,
    at: f64,
    answer: bool,
    images: AttachedImages,
    images_quoted: bool,
    voice_note: bool,
}

#[derive(Clone, Debug)]
struct Queued {
    key: MessageKey,
    message: Inbound,
    fenced: String,
}

#[derive(Clone, Debug)]
struct DurableEntry {
    message_id: String,
    pref: String,
    created: f64,
}

struct Chat {
    chat_id: String,
    name: String,
    kind: String,
    session_id: Option<String>,
    last_at: f64,
    queue: VecDeque<Queued>,
    held: VecDeque<Queued>,
    durable: VecDeque<DurableEntry>,
    durable_ids: HashSet<String>,
    processing: bool,
}

#[derive(Clone)]
struct ChatInfo {
    chat_id: String,
    name: String,
    kind: String,
    session_id: Option<String>,
    last_at: f64,
}

struct ChatTaskGuard {
    service: Arc<ChannelService>,
    chat_id: String,
    item: Queued,
    armed: bool,
}

impl Drop for ChatTaskGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let service = self.service.clone();
        let chat_id = self.chat_id.clone();
        service.abort_item(&self.item, true);
        let more = {
            let mut state = lock(&service.state);
            let Some(chat) = state.chats.get_mut(&chat_id) else { return };
            let more = !chat.queue.is_empty();
            chat.processing = more;
            service.save_chats(&state);
            more
        };
        if more && tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move { service.run_chat(chat_id).await });
        }
    }
}

#[derive(Default)]
struct ChannelState {
    chats: HashMap<String, Chat>,
    records: MessageTracker,
}

/// The server's channel service, built over the Manager's provider, consent and web tools.
pub struct ChannelService {
    pub manager: Arc<ManagerService>,
    state: Mutex<ChannelState>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn store_error(error: nx_store::Error) -> CoreError {
    CoreError::Internal(error.to_string())
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Invalid(message.into())
}

fn say_to_core(error: SayError) -> CoreError {
    match error {
        SayError::Forbidden(error) => CoreError::Forbidden(error.0),
        SayError::Conflict(error) => {
            let payload: Map<String, Value> =
                error.extra.into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
            CoreError::Conflict {
                message: error.message,
                code: Some(error.code),
                payload: (!payload.is_empty()).then_some(payload),
            }
        }
        SayError::Value(message) => CoreError::Invalid(message),
    }
}

fn clean_name(raw: &str) -> String {
    let cleaned = strip_zero_width(raw);
    let one_line: String = cleaned.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let collapsed: String = one_line.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(NAME_CHARS).collect()
}

fn strip_zero_width(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{00ad}' | '\u{180e}' | '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}'))
        .collect()
}

fn channel_angles(text: &str) -> String {
    text.replace('<', "‹")
        .replace('>', "›")
        .replace('＜', "‹")
        .replace('＞', "›")
        .replace('〈', "‹")
        .replace('〉', "›")
}

fn defang_attributes(text: &str) -> String {
    static ATTRIBUTE: std::sync::LazyLock<Option<Regex>> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)\b(role|sender)\s*=\s*(["'])"#).ok()
    });
    let Some(regex) = ATTRIBUTE.as_ref() else { return text.to_owned() };
    regex
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let quote = if &caps[2] == "'" { "&apos;" } else { "&quot;" };
            format!("{}={quote}", caps[1].to_ascii_lowercase())
        })
        .into_owned()
}

fn attribute(text: &str) -> String {
    let cleaned = strip_zero_width(text);
    channel_angles(&neutralize(&cleaned))
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace(['\n', '\r'], " ")
}

fn neutralize_body(text: &str) -> String {
    let cleaned = strip_zero_width(text);
    defang_attributes(&channel_angles(&neutralize(&cleaned)))
}

fn format_time(at: f64) -> Option<String> {
    if !at.is_finite() || !(946_684_800.0..=4_102_444_800.0).contains(&at) {
        return None;
    }
    let formatted = nx_base::time::local_strftime("%Y-%m-%d %H:%M", at);
    (formatted.len() == 16 && !formatted.starts_with("0000")).then_some(formatted)
}

fn clip_quoted(text: &str) -> String {
    let count = text.chars().count();
    if count <= QUOTED_CHARS {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(QUOTED_CHARS).collect();
    clipped.push_str(&format!(
        "\n[quoted text clipped at {QUOTED_CHARS} characters; {} more omitted]",
        count - QUOTED_CHARS
    ));
    clipped
}

/// The group/friend prompt: Knuth's name and current character, frozen when the session starts, and nothing
/// else of him (no memory, peers or toolbox text).
fn chat_prompt() -> String {
    let home = nx_base::paths::home().unwrap_or_else(|_| nx_base::paths::user_home());
    let body = crate::general::load(&home)
        .find("knuth")
        .map(|agent| agent.body.clone())
        .or_else(|| crate::general::builtin_agent("knuth").map(|agent| agent.body))
        .unwrap_or_default();
    let character = crate::general::character_text(&body);
    CHAT_PROMPT.replace("{character}", &character)
}

fn decode_attribute(value: &str) -> String {
    value.replace("&quot;", "\"").replace("&amp;", "&")
}

fn fence_attribute(line: &str, name: &str) -> Option<String> {
    let marker = format!(" {name}=\"");
    let start = line.find(&marker)? + marker.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(decode_attribute(&rest[..end]))
}

/// One stored `<whatsapp_message>`: sender, role, displayed time and body text.
fn parse_fenced_message(text: &str, fallback_time: f64) -> Option<(String, String, String, String)> {
    let mut lines = text.lines();
    let first = lines.next()?;
    if !first.starts_with("<whatsapp_message") {
        return None;
    }
    let sender = fence_attribute(first, "sender").unwrap_or_default();
    let role = fence_attribute(first, "role").unwrap_or_default();
    let time = fence_attribute(first, "time")
        .or_else(|| format_time(fallback_time))
        .unwrap_or_else(|| "unknown".into());
    let mut body: Vec<&str> = lines.collect();
    while body.last().is_some_and(|line| line.trim().is_empty() || line.trim() == "</whatsapp_message>") {
        body.pop();
    }
    Some((sender, role, time, body.join("\n")))
}

#[derive(Clone, Copy)]
enum ReadBefore {
    Seq(i64),
    Time(f64),
}

fn parse_before(value: Option<&Value>, now: f64) -> Result<Option<ReadBefore>, String> {
    let value = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value,
    };
    let number = match value {
        Value::Number(number) => number.as_f64().filter(|n| n.is_finite()),
        Value::String(text) => {
            let trimmed = text.trim();
            if let Ok(number) = trimmed.parse::<f64>() {
                number.is_finite().then_some(number)
            } else {
                let cutoff = crate::tools::parse_since(Some(value), now)
                    .map_err(|_| "before must be a message number, a time such as 2h or 2026-11-01, or a Unix time".to_owned())?;
                return Ok(cutoff.map(ReadBefore::Time));
            }
        }
        _ => None,
    };
    let Some(number) = number else {
        return Err("before must be a message number, a time such as 2h or 2026-11-01, or a Unix time".into());
    };
    Ok(Some(if number >= 1_000_000_000.0 {
        ReadBefore::Time(number)
    } else {
        ReadBefore::Seq(number as i64)
    }))
}

fn fenced_message(message: &Inbound) -> String {
    let time = format_time(message.at).map(|value| format!(" time=\"{value}\"")).unwrap_or_default();
    let voice_note = if message.voice_note { " voice_note=\"true\"" } else { "" };
    let mut out = format!(
        "<whatsapp_message sender=\"{}\" role=\"{}\"{} answer=\"{}\"{}>\n{}",
        attribute(&message.sender_name),
        attribute(&message.sender_role),
        time,
        message.answer,
        voice_note,
        neutralize_body(&message.text)
    );
    if message.voice_note {
        out.push_str(
            "\n[This was a voice note, transcribed by Nexus; it may contain mistakes. Ask when a name, an amount or an \
             instruction is unclear.]",
        );
    }
    if message.images_quoted {
        out.push_str("\n[The attached photo belongs to the quoted message.]");
    }
    if let Some(quoted) = &message.quoted {
        out.push_str(&format!(
            "\n<whatsapp_quoted sender=\"{}\" from_nexus=\"{}\">\n{}\n</whatsapp_quoted>",
            attribute(&quoted.sender_name),
            quoted.from_nexus,
            neutralize_body(&quoted.text)
        ));
    }
    out.push_str("\n</whatsapp_message>");
    out
}

fn required_string<'a>(object: &'a Map<String, Value>, key: &str, label: &str) -> Result<&'a str, CoreError> {
    let Some(Value::String(value)) = object.get(key) else {
        return Err(invalid(format!("{label} must be a string")));
    };
    Ok(value.as_str())
}

fn length_checked(value: &str, label: &str, max: usize) -> Result<(), CoreError> {
    let count = value.chars().count();
    if count == 0 || count > max {
        return Err(invalid(format!("{label} must be a string of 1-{max} characters")));
    }
    Ok(())
}

fn parse_message(body: &Value) -> Result<Inbound, CoreError> {
    let Some(body) = body.as_object() else {
        return Err(invalid("the request body must be a JSON object"));
    };
    let origin = required_string(body, "origin", "origin")?;
    if origin != "whatsapp" {
        return Err(invalid("origin must be 'whatsapp'"));
    }
    let Some(Value::Object(chat)) = body.get("chat") else {
        return Err(invalid("chat must be an object with id, name and kind"));
    };
    let chat_id = required_string(chat, "id", "chat.id")?;
    length_checked(chat_id, "chat.id", 200)?;
    let chat_name = clean_name(required_string(chat, "name", "chat.name")?);
    let chat_kind = required_string(chat, "kind", "chat.kind")?;
    if !matches!(chat_kind, "group" | "direct") {
        return Err(invalid("chat.kind must be 'group' or 'direct'"));
    }
    let message_id = required_string(body, "message_id", "message_id")?;
    length_checked(message_id, "message_id", 200)?;
    let Some(Value::Object(sender)) = body.get("sender") else {
        return Err(invalid("sender must be an object with id, name and role"));
    };
    let sender_id = required_string(sender, "id", "sender.id")?;
    length_checked(sender_id, "sender.id", 200)?;
    let sender_name = clean_name(required_string(sender, "name", "sender.name")?);
    let sender_role = required_string(sender, "role", "sender.role")?;
    if !matches!(sender_role, "owner" | "approved" | "other") {
        return Err(invalid("sender.role must be 'owner', 'approved' or 'other'"));
    }
    let voice_note = match body.get("voice_note") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(invalid("voice_note must be a boolean")),
    };
    let images_quoted = match body.get("images_quoted") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(invalid("images_quoted must be a boolean")),
    };
    let images = validated_images(body.get("images").unwrap_or(&Value::Null)).map_err(invalid)?;
    if images_quoted && images.is_empty() {
        return Err(invalid("images_quoted requires images"));
    }
    let Some(Value::String(text)) = body.get("text") else {
        return Err(invalid("text must be a string"));
    };
    if nx_base::compat::py_strip(text).is_empty() {
        return Err(invalid("text must not be blank"));
    }
    let max_text = if voice_note { crate::service::MAX_VOICE_NOTE_CHARS } else { 4000 };
    if text.chars().count() > max_text {
        return Err(invalid(format!("text must be at most {max_text} characters")));
    }
    let quoted = match body.get("quoted") {
        None | Some(Value::Null) => None,
        Some(Value::Object(quoted)) => {
            let text = required_string(quoted, "text", "quoted.text")?;
            let sender_name = clean_name(required_string(quoted, "sender_name", "quoted.sender_name")?);
            let Some(Value::Bool(from_nexus)) = quoted.get("from_nexus") else {
                return Err(invalid("quoted.from_nexus must be a boolean"));
            };
            Some(QuotedInbound { text: clip_quoted(text), sender_name, from_nexus: *from_nexus })
        }
        Some(_) => return Err(invalid("quoted must be an object with text, sender_name and from_nexus")),
    };
    let Some(Value::Number(number)) = body.get("at") else {
        return Err(invalid("at must be a number"));
    };
    let Some(at) = number.as_f64().filter(|value| value.is_finite()) else {
        return Err(invalid("at must be a number"));
    };
    let Some(Value::Bool(answer)) = body.get("answer") else {
        return Err(invalid("answer must be a boolean"));
    };
    if *answer && sender_role == "other" {
        return Err(CoreError::Status {
            status: 422,
            message: "an unapproved sender cannot ask Nexus to answer".into(),
            code: None,
        });
    }
    if !*answer && (!images.is_empty() || voice_note) {
        return Err(invalid("images and voice_note require answer: true"));
    }
    Ok(Inbound {
        chat_id: chat_id.to_owned(),
        chat_name,
        chat_kind: chat_kind.to_owned(),
        message_id: message_id.to_owned(),
        sender_name,
        sender_role: sender_role.to_owned(),
        text: nx_base::compat::py_strip(text).to_owned(),
        quoted,
        at,
        answer: *answer,
        images,
        images_quoted,
        voice_note,
    })
}

fn inbound_json(message: &Inbound) -> Value {
    json!({
        "chat_id": message.chat_id,
        "chat_name": message.chat_name,
        "chat_kind": message.chat_kind,
        "message_id": message.message_id,
        "sender_name": message.sender_name,
        "sender_role": message.sender_role,
        "text": message.text,
        "quoted": message.quoted.as_ref().map(|quoted| json!({
            "text": quoted.text,
            "sender_name": quoted.sender_name,
            "from_nexus": quoted.from_nexus,
        })),
        "at": message.at,
        "answer": message.answer,
    })
}

fn inbound_from_json(value: &Value) -> Option<Inbound> {
    let object = value.as_object()?;
    let string = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    let quoted = match object.get("quoted") {
        None | Some(Value::Null) => None,
        Some(Value::Object(quoted)) => Some(QuotedInbound {
            text: quoted.get("text").and_then(Value::as_str)?.to_owned(),
            sender_name: quoted.get("sender_name").and_then(Value::as_str)?.to_owned(),
            from_nexus: quoted.get("from_nexus").and_then(Value::as_bool)?,
        }),
        Some(_) => return None,
    };
    Some(Inbound {
        chat_id: string("chat_id")?,
        chat_name: string("chat_name")?,
        chat_kind: string("chat_kind")?,
        message_id: string("message_id")?,
        sender_name: string("sender_name")?,
        sender_role: string("sender_role")?,
        text: string("text")?,
        quoted,
        at: object.get("at").and_then(Value::as_f64)?,
        answer: object.get("answer").and_then(Value::as_bool)?,
        images: AttachedImages::default(),
        images_quoted: false,
        voice_note: false,
    })
}

fn queued_json(item: &Queued) -> Value {
    json!({"message": inbound_json(&item.message), "fenced": item.fenced})
}

fn queued_from_json(value: &Value) -> Option<Queued> {
    let message = inbound_from_json(value.get("message")?)?;
    let fenced = value.get("fenced").and_then(Value::as_str)?.to_owned();
    let key = MessageKey::channel(&message.chat_id, &message.message_id);
    Some(Queued { key, message, fenced })
}

fn parse_fenced_time(text: &str) -> Option<f64> {
    let first = text.lines().next()?;
    let rest = first.split_once(" time=\"")?.1;
    let value = rest.split_once('"')?.0;
    if let Ok(epoch) = value.parse::<f64>() {
        return epoch.is_finite().then_some(epoch);
    }
    let iso = value.replace(' ', "T");
    nx_base::time::parse_iso(&iso)
}

fn message_pref(chat_id: &str, message_id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"whatsapp");
    hash.update([0]);
    hash.update(chat_id.as_bytes());
    hash.update([0]);
    hash.update(message_id.as_bytes());
    let digest = hash.finalize();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{MESSAGE_PREF_PREFIX}{hex}")
}

fn remember_durable(chat: &mut Chat, chat_id: &str, message_id: &str, created: f64) {
    if chat.durable_ids.insert(message_id.to_owned()) {
        chat.durable.push_back(DurableEntry {
            message_id: message_id.to_owned(),
            pref: message_pref(chat_id, message_id),
            created,
        });
    }
}

fn message_text(stored: &StoredMessage) -> String {
    stored
        .message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn stored_fenced(stored: &StoredMessage, fenced: &str) -> bool {
    stored.message.parts.iter().find_map(|part| match part {
        Part::Text(text) => Some(text.text.as_str()),
        _ => None,
    }) == Some(fenced)
}

fn is_answer_message(text: &str) -> bool {
    let first = text.lines().next().unwrap_or("");
    first.starts_with("<whatsapp_message") && first.contains(" answer=\"true\"")
}

fn turn_last_text(store: &nx_store::Store, turn_id: &str) -> Option<String> {
    let turn = store.db().turn(turn_id).ok().flatten()?;
    let session_id = turn.get("session_id").and_then(Value::as_str)?;
    let start_seq = turn.get("start_seq").and_then(Value::as_i64)?;
    let started = turn.get("started").and_then(Value::as_f64).unwrap_or(0.0);
    let through = store
        .db()
        .turns_for_session(session_id)
        .ok()?
        .into_iter()
        .filter_map(|other| {
            let id = other.get("id").and_then(Value::as_str)?;
            let at = other.get("started").and_then(Value::as_f64).unwrap_or(0.0);
            (at > started || (at == started && id > turn_id)).then(|| other.get("start_seq").and_then(Value::as_i64))?
        })
        .min();
    let messages = store.db().messages(session_id).ok()?;
    for stored in messages.into_iter().rev() {
        if stored.message.role != Role::Assistant {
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
                Part::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        if !nx_base::compat::py_strip(&joined).is_empty() {
            return Some(joined);
        }
    }
    None
}

impl ChannelService {
    pub fn new(manager: Arc<ManagerService>) -> Arc<Self> {
        let mut chats = HashMap::new();
        if let Ok(Some(raw)) = manager.store.db().preference(CHATS_PREF)
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw)
        {
            for (chat_id, value) in map {
                let Some(object) = value.as_object() else { continue };
                let name = object.get("name").and_then(Value::as_str).map(clean_name).unwrap_or_default();
                let kind = object.get("kind").and_then(Value::as_str).unwrap_or("group").to_owned();
                let session_id = object.get("session_id").and_then(Value::as_str).map(str::to_owned);
                let last_at = object.get("last_at").and_then(Value::as_f64).unwrap_or(0.0);
                let held = object
                    .get("held")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(queued_from_json).collect::<VecDeque<_>>())
                    .unwrap_or_default();
                chats.insert(
                    chat_id.clone(),
                    Chat {
                        chat_id,
                        name,
                        kind,
                        session_id,
                        last_at,
                        queue: VecDeque::new(),
                        held,
                        durable: VecDeque::new(),
                        durable_ids: HashSet::new(),
                        processing: false,
                    },
                );
            }
        }
        let service =
            Arc::new(Self { manager, state: Mutex::new(ChannelState { chats, records: MessageTracker::default() }) });
        service.init_durable_index();
        service.recover();
        service
    }

    fn init_durable_index(&self) {
        let rows = self.manager.store.db().preferences_with_prefix(MESSAGE_PREF_PREFIX).unwrap_or_default();
        let mut state = lock(&self.state);
        let mut session_chats = HashMap::new();
        let chat_ids: Vec<String> = state.chats.keys().cloned().collect();
        for chat_id in &chat_ids {
            let mut next = state.chats.get(chat_id).and_then(|chat| chat.session_id.clone());
            let mut seen = HashSet::new();
            while let Some(id) = next.filter(|id| seen.insert(id.clone())) {
                session_chats.insert(id.clone(), chat_id.clone());
                next = self.manager.store.db().session(&id).ok().flatten().and_then(|session| session.continued_from);
            }
        }
        let now = nx_base::time::now();
        let mut per_chat: HashMap<String, Vec<DurableEntry>> = HashMap::new();
        for (pref, raw) in rows {
            let Ok(value) = serde_json::from_str::<Value>(&raw) else { continue };
            let Some(message_id) = value["message_id"].as_str().map(str::to_owned) else { continue };
            let chat_id = value["chat_id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| value["session_id"].as_str().and_then(|id| session_chats.get(id).cloned()));
            let Some(chat_id) = chat_id else { continue };
            if !state.chats.contains_key(&chat_id) {
                continue;
            }
            let created = value["created"].as_f64().unwrap_or_else(|| {
                value["session_id"]
                    .as_str()
                    .and_then(|id| self.manager.store.db().session(id).ok().flatten())
                    .map_or(now, |session| session.created)
            });
            per_chat.entry(chat_id).or_default().push(DurableEntry { message_id, pref, created });
        }
        for (chat_id, entries) in per_chat {
            if let Some(chat) = state.chats.get_mut(&chat_id) {
                chat.durable.clear();
                chat.durable_ids.clear();
                for entry in entries {
                    chat.durable_ids.insert(entry.message_id.clone());
                    chat.durable.push_back(entry);
                }
            }
            self.prune_chat_durable_locked(&mut state, &chat_id);
        }
    }

    fn is_durable_protected(&self, state: &ChannelState, chat_id: &str, message_id: &str) -> bool {
        let Some(chat) = state.chats.get(chat_id) else { return false };
        if chat.held.iter().any(|item| item.message.message_id == message_id) {
            return true;
        }
        let key = MessageKey::channel(chat_id, message_id);
        if state.records.record(&key).is_some_and(|record| !record.is_final()) {
            return true;
        }
        self.durable_result(chat_id, message_id)
            .and_then(|value| value["status"].as_str().map(str::to_owned))
            .is_some_and(|status| matches!(status.as_str(), "queued" | "running" | "held"))
    }

    fn prune_chat_durable_locked(&self, state: &mut ChannelState, chat_id: &str) {
        let now = nx_base::time::now();
        let mut deletions = Vec::new();
        loop {
            let candidate = {
                let Some(chat) = state.chats.get(chat_id) else { break };
                let over = chat.durable.len() > DURABLE_MESSAGE_LIMIT;
                let mut candidate = None;
                for (index, entry) in chat.durable.iter().enumerate() {
                    let expired = now - entry.created > DURABLE_MESSAGE_TTL;
                    if !over && !expired {
                        break;
                    }
                    if self.is_durable_protected(state, chat_id, &entry.message_id) {
                        continue;
                    }
                    candidate = Some(index);
                    break;
                }
                candidate
            };
            let Some(index) = candidate else { break };
            let Some(chat) = state.chats.get_mut(chat_id) else { break };
            if let Some(entry) = chat.durable.remove(index) {
                chat.durable_ids.remove(&entry.message_id);
                deletions.push(entry.pref);
            }
        }
        for pref in deletions {
            let _ = self.manager.store.db().set_preference(&pref, None);
        }
    }

    fn recover(&self) {
        let mut state = lock(&self.state);
        let chat_ids: Vec<String> = state.chats.keys().cloned().collect();
        for chat_id in chat_ids {
            let Some((name, kind, held)) = state
                .chats
                .get(&chat_id)
                .filter(|chat| !chat.held.is_empty())
                .map(|chat| (chat.name.clone(), chat.kind.clone(), chat.held.clone()))
            else {
                continue;
            };
            let session = match self.ensure_session(&mut state, &chat_id, &name, &kind) {
                Ok(session) => session,
                Err(error) => {
                    tracing::warn!(%chat_id, %error, "channel recovery could not open the chat session");
                    continue;
                }
            };
            let mut stored_texts: Vec<String> = self
                .manager
                .store
                .db()
                .messages(&session.id)
                .unwrap_or_default()
                .iter()
                .filter(|stored| {
                    stored.origin.as_deref() == Some("whatsapp")
                        && stored.message.role == Role::User
                        && !message_text(stored).is_empty()
                })
                .map(message_text)
                .collect();
            let mut claimed = vec![false; stored_texts.len()];
            let mut kept = VecDeque::new();
            for item in held {
                let mut present = false;
                for (index, text) in stored_texts.iter().enumerate() {
                    if !claimed[index] && *text == item.fenced {
                        claimed[index] = true;
                        present = true;
                        break;
                    }
                }
                if !present {
                    let message = Message::new(Role::User, vec![Part::Text(Text::new(item.fenced.clone()))]);
                    match self.manager.store.db().append_message(&session.id, &message, Some("whatsapp"), &[]) {
                        Ok(stored) => {
                            let _ = self.manager.runtime.publish_message(&session.id, &stored);
                            stored_texts.push(item.fenced.clone());
                            claimed.push(true);
                        }
                        Err(error) => {
                            tracing::warn!(%chat_id, %error, "channel recovery could not store a held message");
                            kept.push_back(item);
                            continue;
                        }
                    }
                }
                if item.message.answer {
                    self.save_durable(
                        &item.message.chat_id,
                        &item.message.message_id,
                        &session.id,
                        "interrupted",
                        None,
                        None,
                    );
                } else {
                    self.save_durable(
                        &item.message.chat_id,
                        &item.message.message_id,
                        &session.id,
                        "stored",
                        None,
                        None,
                    );
                    state.records.insert(MessageRecord::channel(item.key.clone(), session.id.clone(), "stored"));
                }
                if let Some(chat) = state.chats.get_mut(&chat_id) {
                    remember_durable(chat, &chat_id, &item.message.message_id, nx_base::time::now());
                }
            }
            if let Some(chat) = state.chats.get_mut(&chat_id) {
                chat.held = kept;
            }
            self.save_chats(&state);
        }
    }

    fn save_chats(&self, state: &ChannelState) {
        let map: Map<String, Value> = state
            .chats
            .values()
            .map(|chat| {
                (
                    chat.chat_id.clone(),
                    json!({
                        "name": chat.name,
                        "kind": chat.kind,
                        "session_id": chat.session_id,
                        "last_at": chat.last_at,
                        "held": chat.held.iter().map(queued_json).collect::<Vec<_>>(),
                    }),
                )
            })
            .collect();
        let _ = self.manager.store.db().set_preference(CHATS_PREF, Some(&Value::Object(map).to_string()));
    }

    fn durable_result(&self, chat_id: &str, message_id: &str) -> Option<Value> {
        let raw = self.manager.store.db().preference(&message_pref(chat_id, message_id)).ok().flatten()?;
        serde_json::from_str(&raw).ok()
    }

    fn durable_session(&self, message: &Inbound) -> Option<String> {
        self.durable_result(&message.chat_id, &message.message_id)
            .and_then(|value| value["session_id"].as_str().map(str::to_owned))
    }

    fn save_durable(
        &self,
        chat_id: &str,
        message_id: &str,
        session_id: &str,
        status: &str,
        text: Option<&str>,
        error: Option<&Value>,
    ) {
        let created = self
            .durable_result(chat_id, message_id)
            .and_then(|value| value["created"].as_f64())
            .unwrap_or_else(nx_base::time::now);
        let value = json!({
            "message_id": message_id,
            "chat_id": chat_id,
            "session_id": session_id,
            "status": status,
            "text": text,
            "error": error,
            "created": created,
        });
        let _ = self.manager.store.db().set_preference(&message_pref(chat_id, message_id), Some(&value.to_string()));
    }

    fn clear_held(&self, chat_id: &str, key: &MessageKey) {
        let mut state = lock(&self.state);
        let changed = if let Some(chat) = state.chats.get_mut(chat_id) {
            let before = chat.held.len();
            chat.held.retain(|item| item.key != *key);
            before != chat.held.len()
        } else {
            false
        };
        if changed {
            self.save_chats(&state);
            self.prune_chat_durable_locked(&mut state, chat_id);
        }
    }

    fn ensure_fenced_stored(&self, session_id: &str, fenced: &str) {
        if session_id.is_empty() {
            return;
        }
        let Ok(messages) = self.manager.store.db().messages(session_id) else { return };
        if messages.iter().any(|stored| {
            stored.origin.as_deref() == Some("whatsapp")
                && stored.message.role == Role::User
                && stored_fenced(stored, fenced)
        }) {
            return;
        }
        let message = Message::new(Role::User, vec![Part::Text(Text::new(fenced.to_owned()))]);
        if let Ok(stored) = self.manager.store.db().append_message(session_id, &message, Some("whatsapp"), &[]) {
            let _ = self.manager.runtime.publish_message(session_id, &stored);
        }
    }

    fn build_snapshot(&self, reference: &str, effort: &str, directory: &str) -> Value {
        let mut definitions = Map::new();
        for name in CHANNEL_TOOLS {
            if let Some(spec) = nx_tools::spec(name) {
                definitions.insert(name.to_owned(), nx_types::snapshot::tool_record(&spec));
            }
        }
        let prompt = chat_prompt();
        let mut snapshot = json!({
            "version": nx_types::snapshot::SNAPSHOT_VERSION,
            "origin": "chat",
            "created": nx_base::time::now(),
            "kind": "chat",
            "notice": Value::Null,
            "directory": directory,
            "agent": {
                "name": "chat",
                "description": "Restricted WhatsApp chat assistant",
                "model": reference,
                "effort": effort,
                "steps": CHAT_MAX_STEPS,
                "source": "builtin",
                "path": Value::Null,
                "fingerprint": "builtin",
            },
            "tools": CHANNEL_TOOLS,
            "tool_order": CHANNEL_TOOLS,
            "tool_definitions": definitions,
            "granted_tools": CHANNEL_TOOLS,
            "control": [],
            "delegation": false,
            "workspace": {"entry": false, "activated": false},
            "messaging": {"activated": false, "listing": false, "inspect": false},
            "escalation": false,
            "automation": Value::Null,
            "mcp": {"servers": [], "unavailable": {}, "off": [], "scopes": {}, "listing": ""},
            "skills": {"items": {}, "off": {}},
            "extensions": {},
            "instruction_file": Value::Null,
            "current_instruction_file": Value::Null,
            "child_agents": [],
            "directory_changes": [],
            "agent_prompt": prompt.clone(),
            "system_prompt": prompt,
        });
        if let Some(record) = self.manager.fallback_snapshot_record(reference) {
            snapshot["model_fallbacks"] = record;
        }
        snapshot
    }

    fn new_chat_session(
        &self,
        title: &str,
        continued_from: Option<&str>,
        inherit: Vec<StoredMessage>,
    ) -> Result<Session, CoreError> {
        let home = nx_base::paths::home().unwrap_or_else(|_| nx_base::paths::user_home());
        let channels = home.join("channels");
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&channels)
            .map_err(|error| CoreError::Internal(error.to_string()))?;
        let project = self
            .manager
            .store
            .db()
            .project_for_path(&channels.to_string_lossy(), Some("Channels"), true)
            .map_err(store_error)?
            .0;
        let directory = channels.join(format!("chat-{}", nx_base::ids::token_hex(6)));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(|error| CoreError::Internal(error.to_string()))?;
        let settings = self.manager.settings();
        let reference = settings.model.clone();
        let snapshot = self.build_snapshot(&reference, &settings.effort, &directory.to_string_lossy());
        let mut new = NewSession::new(if title.is_empty() { "WhatsApp chat" } else { title }, "chat");
        new.model = reference;
        new.permission = "allow".into();
        new.effort = Some(settings.effort.clone()).filter(|effort| !effort.is_empty());
        new.kind = "chat".into();
        new.snapshot = Some(snapshot);
        new.directory = Some(directory.to_string_lossy().into_owned());
        new.continued_from = continued_from.map(str::to_owned);
        new.inherit = inherit;
        let session = self.manager.store.db().create_session(&project, new).map_err(store_error)?;
        if let Ok(value) = self.manager.runtime.session_json(&session, None) {
            let _ = self.manager.events.publish("session.created", value, Publish::session(session.id.clone()));
        }
        Ok(session)
    }

    fn ensure_session(
        &self,
        state: &mut ChannelState,
        chat_id: &str,
        name: &str,
        kind: &str,
    ) -> Result<Session, CoreError> {
        let chat = state.chats.entry(chat_id.to_owned()).or_insert_with(|| Chat {
            chat_id: chat_id.to_owned(),
            name: name.to_owned(),
            kind: kind.to_owned(),
            session_id: None,
            last_at: 0.0,
            queue: VecDeque::new(),
            held: VecDeque::new(),
            durable: VecDeque::new(),
            durable_ids: HashSet::new(),
            processing: false,
        });
        let existing = match chat.session_id.as_deref() {
            Some(id) => {
                self.manager.store.db().session(id).map_err(store_error)?.filter(|session| session.kind == "chat")
            }
            None => None,
        };
        if let Some(mut session) = existing {
            if session.title != name && !name.is_empty() {
                let update = nx_store::SessionUpdate { title: Some(name.to_owned()), ..Default::default() };
                if let Some(updated) =
                    self.manager.store.db().update_session(&session.id, update).map_err(store_error)?
                {
                    session = updated;
                }
            }
            chat.name = name.to_owned();
            chat.kind = kind.to_owned();
            return Ok(session);
        }
        let session = self.new_chat_session(name, None, Vec::new())?;
        chat.session_id = Some(session.id.clone());
        chat.name = name.to_owned();
        chat.kind = kind.to_owned();
        Ok(session)
    }

    fn current_session(&self, chat_id: &str) -> Result<Session, CoreError> {
        let mut state = lock(&self.state);
        let (name, kind) = {
            let Some(chat) = state.chats.get(chat_id) else {
                return Err(CoreError::NotFound(format!("no chat {chat_id}")));
            };
            (chat.name.clone(), chat.kind.clone())
        };
        let session = self.ensure_session(&mut state, chat_id, &name, &kind)?;
        self.save_chats(&state);
        Ok(session)
    }

    fn refresh_settings(&self, session_id: &str) -> Result<Session, CoreError> {
        let session = self
            .manager
            .store
            .db()
            .session(session_id)
            .map_err(store_error)?
            .ok_or_else(|| CoreError::NotFound(format!("no session {session_id}")))?;
        let settings = self.manager.settings();
        let wanted_effort = Some(settings.effort.clone()).filter(|effort| !effort.is_empty());
        let mut update = nx_store::SessionUpdate::default();
        if session.model != settings.model {
            update.model = Some(settings.model.clone());
        }
        if session.effort != wanted_effort {
            update.effort = Some(settings.effort.clone());
        }
        let session = if update.model.is_some() || update.effort.is_some() {
            self.manager.store.db().update_session(session_id, update).map_err(store_error)?.unwrap_or(session)
        } else {
            session
        };
        self.manager.refresh_fallbacks(session_id, &settings.model).map_err(store_error)?;
        Ok(session)
    }

    fn count_answers_today(&self, session_id: &str) -> usize {
        let today = nx_base::time::local_strftime("%Y-%m-%d", nx_base::time::now());
        let mut count = 0;
        let mut next = Some(session_id.to_owned());
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = next.filter(|id| seen.insert(id.clone())) {
            next = None;
            let Ok(Some(session)) = self.manager.store.db().session(&id) else { continue };
            next = session.continued_from.clone();
            let Ok(messages) = self.manager.store.db().messages(&id) else { continue };
            for stored in messages {
                if stored.delivery.as_deref() == Some("handoff") || stored.message.role != Role::User {
                    continue;
                }
                if !is_answer_message(&message_text(&stored)) {
                    continue;
                }
                let text = message_text(&stored);
                let at_day = parse_fenced_time(&text)
                    .map(|at| nx_base::time::local_strftime("%Y-%m-%d", at))
                    .unwrap_or_else(|| nx_base::time::local_strftime("%Y-%m-%d", stored.created));
                let stored_day = nx_base::time::local_strftime("%Y-%m-%d", stored.created);
                if at_day == today && stored_day == today {
                    count += 1;
                }
            }
        }
        count
    }

    fn maybe_rollover(&self, chat_id: &str) -> Result<(), CoreError> {
        let mut state = lock(&self.state);
        let (name, kind) = {
            let Some(chat) = state.chats.get(chat_id) else { return Ok(()) };
            (chat.name.clone(), chat.kind.clone())
        };
        let session = self.ensure_session(&mut state, chat_id, &name, &kind)?;
        if self.manager.runtime.is_running(&session.id) {
            return Ok(());
        }
        let messages = self.manager.store.db().messages(&session.id).map_err(store_error)?;
        let tokens: usize = messages.iter().map(|stored| crate::context::estimate_tokens(&message_text(stored))).sum();
        if messages.len() <= ROLLOVER_MESSAGES && tokens <= ROLLOVER_TOKENS {
            return Ok(());
        }
        let keep_from = messages.len().saturating_sub(ROLLOVER_KEEP);
        let left_out = keep_from;
        let latest: Vec<StoredMessage> = messages[keep_from..]
            .iter()
            .cloned()
            .map(|mut stored| {
                stored.delivery = Some("handoff".into());
                stored
            })
            .collect();
        let note_text = format!(
            "[Nexus notice: WhatsApp chat continued]\nThis session continues an earlier conversation with this \
             WhatsApp chat. {left_out} earlier messages were left out; the latest {} messages follow.",
            latest.len()
        );
        let note = StoredMessage {
            id: String::new(),
            session_id: String::new(),
            seq: 0,
            message: Message::new(Role::User, vec![Part::Text(Text::new(note_text))]),
            created: nx_base::time::now(),
            delivery: Some("handoff".into()),
            origin: None,
            notices: Vec::new(),
        };
        let mut inherit = vec![note];
        inherit.extend(latest);
        let title = if name.is_empty() { "WhatsApp chat".to_owned() } else { name };
        let new_session = self.new_chat_session(&title, Some(&session.id), inherit)?;
        if let Some(chat) = state.chats.get_mut(chat_id) {
            chat.session_id = Some(new_session.id.clone());
        }
        self.save_chats(&state);
        drop(state);
        if let Ok(messages) = self.manager.store.db().messages(&new_session.id) {
            for stored in messages {
                let _ = self.manager.runtime.publish_message(&new_session.id, &stored);
            }
        }
        Ok(())
    }

    pub async fn send_message(self: &Arc<Self>, body: &Value) -> Result<Value, CoreError> {
        let message = parse_message(body)?;
        if message.answer {
            self.manager.require_message_gate().map_err(say_to_core)?;
        }
        let key = MessageKey::channel(&message.chat_id, &message.message_id);
        let mut spawn = None;
        let mut immediate = None;
        let chat_id = message.chat_id.clone();
        let fenced = fenced_message(&message);
        let mut view;
        {
            let mut state = lock(&self.state);
            if let Some(record) = state.records.record(&key) {
                let mut accepted = record.accepted_view();
                if accepted["status"] != "stored" {
                    accepted["status"] = json!("queued");
                }
                return Ok(accepted);
            }
            if let Some(durable) = self
                .durable_result(&message.chat_id, &message.message_id)
            {
                let status = if durable["status"] == "stored" { "stored" } else { "queued" };
                return Ok(json!({
                    "message_id": durable["message_id"],
                    "session_id": durable["session_id"],
                    "status": status,
                }));
            }
            let session = self.ensure_session(&mut state, &message.chat_id, &message.chat_name, &message.chat_kind)?;
            let queued = Queued { key: key.clone(), message: message.clone(), fenced };
            let (status, should_spawn, store_now) = {
                let chat = state.chats.get_mut(&chat_id).expect("chat was ensured");
                chat.name = queued.message.chat_name.clone();
                chat.kind = queued.message.chat_kind.clone();
                chat.last_at = queued.message.at;
                chat.held.push_back(queued.clone());
                remember_durable(chat, &chat_id, &queued.message.message_id, nx_base::time::now());
                if !queued.message.answer && !chat.processing {
                    ("stored", false, true)
                } else {
                    let spawn = !chat.processing;
                    if spawn {
                        chat.processing = true;
                    }
                    chat.queue.push_back(queued.clone());
                    ("queued", spawn, false)
                }
            };
            // Immediate stores finish their record below; held messages stay queued until they are stored.
            let initial = if store_now { "queued" } else { status };
            let record = MessageRecord::channel(key.clone(), session.id.clone(), initial);
            view = record.accepted_view();
            if store_now {
                view["status"] = json!(status);
            }
            state.records.insert(record);
            self.save_chats(&state);
            self.save_durable(&message.chat_id, &message.message_id, &session.id, initial, None, None);
            self.prune_chat_durable_locked(&mut state, &chat_id);
            if should_spawn {
                spawn = Some(chat_id.clone());
            }
            if store_now {
                immediate = Some(queued);
            }
        }
        if let Some(queued) = immediate {
            if let Err(error) = self.store_plain(&queued) {
                let error = json!({"code": "store_failed", "message": error.message()});
                let session_id = self.durable_session(&queued.message).unwrap_or_default();
                lock(&self.state).records.finish(&queued.key, "failed", None, Some(error.clone()));
                self.save_durable(
                    &queued.message.chat_id,
                    &queued.message.message_id,
                    &session_id,
                    "failed",
                    None,
                    Some(&error),
                );
                self.clear_held(&queued.message.chat_id, &queued.key);
                view["status"] = json!("failed");
            } else {
                let session_id = self.durable_session(&queued.message).unwrap_or_default();
                lock(&self.state).records.finish(&queued.key, "stored", None, None);
                self.save_durable(
                    &queued.message.chat_id,
                    &queued.message.message_id,
                    &session_id,
                    "stored",
                    None,
                    None,
                );
                self.clear_held(&queued.message.chat_id, &queued.key);
            }
            if let Err(error) = self.maybe_rollover(&chat_id) {
                tracing::warn!(%chat_id, %error, "channel rollover failed");
            }
        } else if let Some(chat_id) = spawn {
            let this = self.clone();
            tokio::spawn(async move { this.run_chat(chat_id).await });
        }
        Ok(view)
    }

    async fn run_chat(self: Arc<Self>, chat_id: String) {
        loop {
            let next = {
                let mut state = lock(&self.state);
                let Some(chat) = state.chats.get_mut(&chat_id) else { return };
                if let Some(item) = chat.queue.pop_front() {
                    Some(item)
                } else {
                    chat.processing = false;
                    None
                }
            };
            let Some(item) = next else { break };
            let mut guard =
                ChatTaskGuard { service: self.clone(), chat_id: chat_id.clone(), item: item.clone(), armed: true };
            let outcome = AssertUnwindSafe(self.process(item.clone())).catch_unwind().await;
            if outcome.is_err() {
                self.abort_item(&item, true);
            } else {
                let finished = lock(&self.state).records.record(&item.key).is_some_and(MessageRecord::is_final);
                if !finished {
                    self.abort_item(&item, false);
                }
            }
            guard.armed = false;
            drop(guard);
            if let Err(error) = self.maybe_rollover(&chat_id) {
                tracing::warn!(%chat_id, %error, "channel rollover failed");
            }
        }
    }

    fn abort_item(&self, item: &Queued, panicked: bool) {
        let status = if item.message.answer || panicked { "failed" } else { "interrupted" };
        let error = panicked.then(|| json!({"code": "internal", "message": "the channel worker panicked"}));
        let session_id = {
            let mut state = lock(&self.state);
            let session_id = state
                .records
                .record(&item.key)
                .and_then(|record| record.session_id.clone())
                .or_else(|| state.chats.get(&item.message.chat_id).and_then(|chat| chat.session_id.clone()))
                .unwrap_or_default();
            state.records.finish(&item.key, status, None, error.clone());
            session_id
        };
        if !session_id.is_empty() {
            self.ensure_fenced_stored(&session_id, &item.fenced);
        }
        self.save_durable(
            &item.message.chat_id,
            &item.message.message_id,
            &session_id,
            status,
            None,
            error.as_ref(),
        );
        self.clear_held(&item.message.chat_id, &item.key);
    }

    async fn process(&self, item: Queued) {
        if item.message.answer {
            self.process_answer(item).await;
            return;
        }
        match self.store_plain(&item) {
            Ok(_) => {
                let session_id = self.durable_session(&item.message).unwrap_or_default();
                lock(&self.state).records.finish(&item.key, "stored", None, None);
                self.save_durable(&item.message.chat_id, &item.message.message_id, &session_id, "stored", None, None);
                self.clear_held(&item.message.chat_id, &item.key);
            }
            Err(error) => {
                let error = json!({"code": "store_failed", "message": error.message()});
                let session_id = self.durable_session(&item.message).unwrap_or_default();
                lock(&self.state).records.finish(&item.key, "failed", None, Some(error.clone()));
                self.save_durable(
                    &item.message.chat_id,
                    &item.message.message_id,
                    &session_id,
                    "failed",
                    None,
                    Some(&error),
                );
                self.clear_held(&item.message.chat_id, &item.key);
            }
        }
    }

    fn store_plain(&self, item: &Queued) -> Result<StoredMessage, CoreError> {
        let session = self.current_session(&item.message.chat_id)?;
        let message = Message::new(Role::User, vec![Part::Text(Text::new(item.fenced.clone()))]);
        let stored = self
            .manager
            .store
            .db()
            .append_message(&session.id, &message, Some("whatsapp"), &[])
            .map_err(store_error)?;
        self.manager
            .runtime
            .publish_message(&session.id, &stored)
            .map_err(|error| CoreError::Internal(error.message().to_owned()))?;
        Ok(stored)
    }

    async fn process_answer(&self, item: Queued) {
        let key = &item.key;
        {
            let mut state = lock(&self.state);
            state.records.set_running(key);
        }
        let session = match self.current_session(&item.message.chat_id) {
            Ok(session) => session,
            Err(error) => {
                self.finish_answer(
                    &item,
                    "failed",
                    None,
                    Some(json!({"code": "model_unavailable", "message": error.message()})),
                );
                return;
            }
        };
        if let Err(error) = self.refresh_settings(&session.id) {
            self.finish_answer(
                &item,
                "failed",
                None,
                Some(json!({"code": "model_unavailable", "message": error.message()})),
            );
            return;
        }
        if let Err(error) = self.maybe_rollover(&item.message.chat_id) {
            self.finish_answer(
                &item,
                "failed",
                None,
                Some(json!({"code": "model_unavailable", "message": error.message()})),
            );
            return;
        }
        let session = match self.current_session(&item.message.chat_id) {
            Ok(session) => session,
            Err(error) => {
                self.finish_answer(
                    &item,
                    "failed",
                    None,
                    Some(json!({"code": "model_unavailable", "message": error.message()})),
                );
                return;
            }
        };
        if self.count_answers_today(&session.id) >= DAILY_ANSWER_LIMIT {
            let _ = self.store_plain(&item);
            let error = json!({
                "code": "daily_limit",
                "message": "This WhatsApp chat has reached its limit of 30 answers today. Try again tomorrow.",
            });
            self.finish_answer(&item, "failed", None, Some(error));
            return;
        }
        let before_seq = self.manager.store.db().last_message_seq(&session.id).unwrap_or(0);
        let started = self.manager.runtime.prompt(
            &session.id,
            &item.fenced,
            nx_types::PromptOptions {
                via: Some("whatsapp".into()),
                images: item.message.images.as_values(),
                ..Default::default()
            },
        );
        let turn_id = match started {
            Ok(value) => value.get("turn_id").and_then(Value::as_str).map(str::to_owned),
            Err(error) => {
                self.ensure_answer_stored(&session.id, before_seq, &item.fenced);
                self.finish_answer(
                    &item,
                    "failed",
                    None,
                    Some(json!({"code": "model_unavailable", "message": error.message()})),
                );
                return;
            }
        };
        self.manager.runtime.wait_turn(&session.id).await;
        self.ensure_answer_stored(&session.id, before_seq, &item.fenced);
        let record = turn_id.as_deref().and_then(|id| self.manager.store.db().turn(id).ok().flatten());
        match record.as_ref().and_then(|value| value.get("status").and_then(Value::as_str)) {
            Some("completed") => {
                let text = turn_id.as_deref().and_then(|id| turn_last_text(&self.manager.store, id));
                self.finish_answer(&item, "completed", text, None);
            }
            Some("failed") => {
                let raw = record.as_ref().and_then(|value| value.get("error")).cloned().unwrap_or(Value::Null);
                let (code, message, fix) = error_for(&raw);
                let error = json!({"code": code, "message": message, "fix": fix});
                self.finish_answer(&item, "failed", None, Some(error));
            }
            Some("interrupted") => self.finish_answer(&item, "interrupted", None, None),
            _ => self.finish_answer(
                &item,
                "failed",
                None,
                Some(json!({"code": "model_unavailable", "message": "the turn ended without a recorded outcome"})),
            ),
        }
    }

    fn ensure_answer_stored(&self, session_id: &str, before_seq: i64, fenced: &str) {
        let Ok(messages) = self.manager.store.db().messages(session_id) else { return };
        let present = messages.iter().any(|stored| {
            stored.seq > before_seq && stored.message.role == Role::User && stored_fenced(stored, fenced)
        });
        if present {
            return;
        }
        let message = Message::new(Role::User, vec![Part::Text(Text::new(fenced.to_owned()))]);
        if let Ok(stored) = self.manager.store.db().append_message(session_id, &message, Some("whatsapp"), &[]) {
            let _ = self.manager.runtime.publish_message(session_id, &stored);
        }
    }

    fn finish_answer(&self, item: &Queued, status: &str, text: Option<String>, error: Option<Value>) {
        let session_id = {
            let mut state = lock(&self.state);
            state.records.finish(&item.key, status, text.clone(), error.clone());
            state
                .records
                .record(&item.key)
                .and_then(|record| record.session_id.clone())
                .or_else(|| state.chats.get(&item.message.chat_id).and_then(|chat| chat.session_id.clone()))
                .unwrap_or_default()
        };
        if !session_id.is_empty() {
            self.ensure_fenced_stored(&session_id, &item.fenced);
        }
        self.save_durable(
            &item.message.chat_id,
            &item.message.message_id,
            &session_id,
            status,
            text.as_deref(),
            error.as_ref(),
        );
        self.clear_held(&item.message.chat_id, &item.key);
    }

    pub async fn message_status(&self, chat_id: &str, message_id: &str, wait: f64) -> Option<Value> {
        let key = MessageKey::channel(chat_id, message_id);
        let found = wait_message(&key, wait, |key| lock(&self.state).records.lookup(key)).await;
        if found.is_some() {
            return found;
        }
        let durable = self.durable_result(chat_id, message_id)?;
        if durable.get("status").and_then(Value::as_str) != Some("stored") {
            return None;
        }
        Some(json!({
            "message_id": durable["message_id"],
            "session_id": durable["session_id"],
            "status": durable["status"],
            "text": durable["text"],
            "error": durable["error"],
        }))
    }

    fn chat_infos(&self) -> Vec<ChatInfo> {
        let state = lock(&self.state);
        state
            .chats
            .values()
            .map(|chat| ChatInfo {
                chat_id: chat.chat_id.clone(),
                name: chat.name.clone(),
                kind: chat.kind.clone(),
                session_id: chat.session_id.clone(),
                last_at: chat.last_at,
            })
            .collect()
    }

    fn handle_for_chat(&self, info: &ChatInfo) -> Option<String> {
        let session_id = info.session_id.as_deref()?;
        let session = self.manager.store.db().session(session_id).ok().flatten()?;
        Some(self.manager.retriever.handle_for(&session))
    }

    fn session_chain_has(&self, session_id: Option<&str>, wanted: &str) -> bool {
        let mut next = session_id.map(str::to_owned);
        let mut seen = HashSet::new();
        while let Some(id) = next.filter(|id| seen.insert(id.clone())) {
            if id == wanted {
                return true;
            }
            next = self.manager.store.db().session(&id).ok().flatten().and_then(|session| session.continued_from);
        }
        false
    }

    fn resolve_chat(&self, reference: &str) -> Result<ChatInfo, String> {
        let reference = nx_base::compat::py_strip(reference);
        if reference.is_empty() {
            return Err("chat must be a non-empty chat name or handle".into());
        }
        let infos = self.chat_infos();
        let lowered = reference.to_lowercase();
        let by_name: Vec<&ChatInfo> = infos.iter().filter(|info| info.name.to_lowercase() == lowered).collect();
        if by_name.len() > 1 {
            let candidates: Vec<String> = by_name
                .iter()
                .map(|info| {
                    let handle = self.handle_for_chat(info).unwrap_or_else(|| info.chat_id.clone());
                    format!(
                        "- {handle}: {} ({}, chat_id {})",
                        crate::context::quoted(&info.name, 80),
                        info.kind,
                        info.chat_id
                    )
                })
                .collect();
            return Err(format!(
                "the chat name {} is ambiguous; use its handle or chat id:\n{}",
                crate::context::quoted(reference, 80),
                candidates.join("\n")
            ));
        }
        if let Some(session_id) = self.manager.handles.resolve(reference) {
            let matched: Vec<&ChatInfo> = infos
                .iter()
                .filter(|info| self.session_chain_has(info.session_id.as_deref(), &session_id))
                .collect();
            if let [only] = matched.as_slice() {
                return Ok((*only).clone());
            }
        }
        if let Some(only) = infos.iter().find(|info| info.chat_id == reference) {
            return Ok(only.clone());
        }
        match by_name.as_slice() {
            [only] => Ok((*only).clone()),
            _ => Err(format!(
                "no WhatsApp chat is called {}; use whatsapp_chats to list chats",
                crate::context::quoted(reference, 80)
            )),
        }
    }

    /// `whatsapp_chats`: every chat (or those matching `query`) as one line with name, kind, message count, last
    /// message time and whether someone asked something today.
    pub fn whatsapp_chats(&self, query: Option<&str>) -> String {
        let needle = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
        let mut infos: Vec<ChatInfo> = self
            .chat_infos()
            .into_iter()
            .filter(|info| {
                needle.as_ref().is_none_or(|needle| {
                    info.name.to_lowercase().contains(needle) || info.chat_id.to_lowercase().contains(needle)
                })
            })
            .collect();
        infos.sort_by(|a, b| b.last_at.total_cmp(&a.last_at).then_with(|| a.chat_id.cmp(&b.chat_id)));
        if infos.is_empty() {
            return "No WhatsApp chats found.".into();
        }
        let mut lines = vec!["WhatsApp chats (newest first):".to_owned()];
        for info in infos {
            let messages = info
                .session_id
                .as_deref()
                .and_then(|id| self.manager.store.db().messages(id).ok().map(|items| items.len()))
                .unwrap_or(0);
            let asked_today = info
                .session_id
                .as_deref()
                .is_some_and(|id| self.count_answers_today(id) > 0);
            let handle = self.handle_for_chat(&info).unwrap_or_else(|| info.chat_id.clone());
            let last = format_time(info.last_at).unwrap_or_else(|| "unknown".into());
            lines.push(format!(
                "- {handle}: {} ({}), {messages} messages, last {last}, someone asked today: {}",
                crate::context::quoted(&info.name, 80),
                info.kind,
                if asked_today { "yes" } else { "no" }
            ));
        }
        lines.join("\n")
    }

    /// `read_whatsapp`: the newest messages of one chat, fenced as session data.
    pub fn read_whatsapp(&self, chat: &str, limit: usize, before: Option<&Value>) -> Result<String, String> {
        let info = self.resolve_chat(chat)?;
        let Some(session_id) = info.session_id.as_deref() else {
            return Ok(format!("{} has no messages yet.", crate::context::quoted(&info.name, 80)));
        };
        let session = self
            .manager
            .store
            .db()
            .session(session_id)
            .ok()
            .flatten()
            .ok_or_else(|| format!("the chat {} has no session", crate::context::quoted(&info.name, 80)))?;
        let handle = self.manager.retriever.handle_for(&session);
        let limit = limit.clamp(1, 100);
        let before = parse_before(before, nx_base::time::now())?;
        let messages = self.manager.store.db().messages(&session.id).unwrap_or_default();
        let mut rows: Vec<(i64, f64, String)> = Vec::new();
        for stored in messages {
            let text = message_text(&stored);
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.starts_with("[Nexus notice:") {
                continue;
            }
            match stored.message.role {
                Role::User => {
                    if let Some((sender, role, time, body)) = parse_fenced_message(trimmed, stored.created) {
                        let body = body.trim();
                        if body.is_empty() {
                            continue;
                        }
                        rows.push((
                            stored.seq,
                            stored.created,
                            format!("[{time}] #{} {sender} ({role}): {body}", stored.seq),
                        ));
                    }
                }
                Role::Assistant => {
                    let time = format_time(stored.created).unwrap_or_else(|| "unknown".into());
                    rows.push((
                        stored.seq,
                        stored.created,
                        format!("[{time}] #{} Knuth (assistant): {trimmed}", stored.seq),
                    ));
                }
                _ => {}
            }
        }
        if let Some(before) = before {
            rows.retain(|(seq, created, _)| match before {
                ReadBefore::Seq(number) => *seq < number,
                ReadBefore::Time(time) => *created < time,
            });
        }
        if rows.len() > limit {
            rows.drain(..rows.len() - limit);
        }
        if rows.is_empty() {
            return Ok(format!("{} has no messages yet.", crate::context::quoted(&info.name, 80)));
        }
        let body: Vec<String> = rows.into_iter().map(|(_, _, line)| line).collect();
        Ok(crate::context::data_block(&handle, &body.join("\n"), "messages"))
    }

    pub fn chats(&self) -> Value {
        let state = lock(&self.state);
        let mut rows: Vec<(f64, Value)> = state
            .chats
            .values()
            .map(|chat| {
                let session_id = chat.session_id.clone().unwrap_or_default();
                let messages = if session_id.is_empty() {
                    0
                } else {
                    self.manager.store.db().messages(&session_id).map(|items| items.len()).unwrap_or(0)
                };
                let answers_today = if session_id.is_empty() { 0 } else { self.count_answers_today(&session_id) };
                (
                    chat.last_at,
                    json!({
                        "chat_id": chat.chat_id,
                        "name": chat.name,
                        "kind": chat.kind,
                        "session_id": session_id,
                        "messages": messages,
                        "answers_today": answers_today,
                        "last_at": chat.last_at,
                    }),
                )
            })
            .collect();
        rows.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1["chat_id"].as_str().cmp(&b.1["chat_id"].as_str())));
        Value::Object(Map::from_iter([(
            "chats".to_owned(),
            Value::Array(rows.into_iter().map(|(_, row)| row).collect()),
        )]))
    }

    pub fn build_agent(&self, session: &Session) -> Result<AgentSpec, CoreError> {
        let reference = session.model.clone();
        if reference.is_empty() {
            return Err(invalid("no model selected; set [manager] model"));
        }
        let (provider, model) = self.manager.provider_for(&reference).map_err(CoreError::Invalid)?;
        let snapshot = self.manager.store.db().snapshot(&session.id).map_err(store_error)?.unwrap_or_else(|| json!({}));
        let frozen = snapshot.get("tool_definitions").and_then(Value::as_object);
        let external = self
            .manager
            .external_tools()
            .ok_or_else(|| CoreError::Internal("channel web tools are not wired".into()))?;
        let mut tools: Vec<Arc<dyn Tool>> = Vec::with_capacity(CHANNEL_TOOLS.len());
        for name in CHANNEL_TOOLS {
            let definition = frozen.and_then(|map| map.get(name)).cloned().unwrap_or(Value::Null);
            let spec = ToolSpec {
                name: name.to_owned(),
                description: definition.get("description").and_then(Value::as_str).unwrap_or("").to_owned(),
                parameters: definition.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"})),
            };
            let external = external.clone();
            let run = Box::new(move |args: Value, _ctx: ToolContext| {
                let external = external.clone();
                let request = name == "web_search";
                Box::pin(async move {
                    if request { external.web_search(args).await } else { external.web_fetch(args).await }
                }) as Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send>>
            });
            tools.push(Arc::new(nx_types::FnTool { spec, run }) as Arc<dyn Tool>);
        }
        let messages = self
            .manager
            .store
            .db()
            .messages(&session.id)
            .unwrap_or_default()
            .into_iter()
            .map(|stored| stored.message)
            .collect();
        Ok(AgentSpec {
            provider,
            model,
            model_ref: reference,
            workspace: std::path::PathBuf::from(&session.directory),
            tools,
            instructions: snapshot.get("system_prompt").and_then(Value::as_str).unwrap_or(CHAT_PROMPT).to_owned(),
            reasoning_effort: session.effort.clone(),
            max_steps: CHAT_MAX_STEPS,
            messages,
            conversation_id: session.id.clone(),
        })
    }
}
