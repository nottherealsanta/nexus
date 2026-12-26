//! Bounded, incremental readback of Claude Code's untrusted JSONL transcript (`workers/claude_transcript.py`).
//! Raw entries precede interpretation. No credential files or transcript-provided paths are read here.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use nx_base::compat::py_repr;
use nx_base::json::{PyOptions, loads, py_dumps};
use serde_json::{Value, json};

use crate::base::{WorkerError, WorkerEvent, failed, head, py_str, truthy};

const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SUBAGENTS: usize = 16;
const MAX_SUBAGENT_ENTRIES: usize = 200;
const MAX_SUBAGENT_TEXT: usize = 4000;
const CHUNK: u64 = 1024 * 1024;

fn decode(raw: &[u8]) -> Option<Value> {
    loads(std::str::from_utf8(raw).ok()?).ok()
}

fn read_from(path: &Path, offset: u64, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut source = std::fs::File::open(path)?;
    source.seek(SeekFrom::Start(offset))?;
    let mut chunk = Vec::new();
    source.take(limit).read_to_end(&mut chunk)?;
    Ok(chunk)
}

/// Remove and return the first line, without its newline.
fn take_line(pending: &mut Vec<u8>) -> Option<Vec<u8>> {
    let cut = pending.iter().position(|&b| b == b'\n')?;
    let mut line: Vec<u8> = pending.drain(..=cut).collect();
    line.pop();
    Some(line)
}

pub struct TranscriptReader {
    pub path: PathBuf,
    pub session: String,
    pub offset: u64,
    pending: Vec<u8>,
    total: u64,
    identity: Option<(u64, u64)>,
    seen: HashSet<String>,
    /// True between a main-thread `api-request` entry and the next assistant/user/system entry: the CLI is
    /// waiting for the model. Only transcript lines are evidence; the PTY spinner keeps drawing while a request hangs.
    pub awaiting_model: bool,
}

impl TranscriptReader {
    pub fn new(path: impl Into<PathBuf>, session: &str, offset: u64) -> Self {
        Self {
            path: path.into(),
            session: session.to_owned(),
            offset,
            pending: Vec::new(),
            total: 0,
            identity: None,
            seen: HashSet::new(),
            awaiting_model: false,
        }
    }

    pub fn poll(&mut self) -> Result<Vec<WorkerEvent>, WorkerError> {
        let stat = match std::fs::metadata(&self.path) {
            Ok(stat) => stat,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let identity = (stat.dev(), stat.ino());
        if self.identity.is_some_and(|known| known != identity) || stat.len() < self.offset {
            return Err(failed("Claude transcript was rewritten or truncated; refusing to replay it"));
        }
        self.identity = Some(identity);
        let chunk = read_from(&self.path, self.offset, CHUNK.min(MAX_TOTAL_BYTES - self.total + 1))?;
        self.offset += chunk.len() as u64;
        self.total += chunk.len() as u64;
        if self.total > MAX_TOTAL_BYTES {
            return Err(failed("Claude transcript size limit reached; later activity was not recorded"));
        }
        self.pending.extend_from_slice(&chunk);
        let mut events = Vec::new();
        while let Some(line) = take_line(&mut self.pending) {
            if line.len() > MAX_LINE_BYTES {
                return Err(failed("Claude transcript line limit reached"));
            }
            if !line.trim_ascii().is_empty() {
                events.extend(self.parse(&line));
            }
        }
        if self.pending.len() > MAX_LINE_BYTES {
            return Err(failed("Claude transcript line limit reached"));
        }
        Ok(events)
    }

    pub fn parse(&mut self, raw: &[u8]) -> Vec<WorkerEvent> {
        let mut events = vec![WorkerEvent::wire(raw)];
        let Some(entry) = decode(raw) else {
            events.push(WorkerEvent::notice("malformed Claude transcript line was not interpreted"));
            return events;
        };
        if !entry.is_object() {
            events.push(WorkerEvent::notice("unknown Claude transcript shape"));
            return events;
        }
        let session = &entry["sessionId"];
        if truthy(&entry["isSidechain"]) || !(session.is_null() || session.as_str() == Some(&self.session)) {
            return events;
        }
        if let Some(key) = entry["uuid"].as_str()
            && !self.seen.insert(key.to_owned())
        {
            return events;
        }
        let kind = entry["type"].as_str();
        if kind == Some("api-request") && entry["querySource"].as_str() == Some("repl_main_thread") {
            self.awaiting_model = true;
        } else if matches!(kind, Some("assistant" | "user" | "system")) {
            self.awaiting_model = false;
        }
        let message = &entry["message"];
        if matches!(kind, Some("assistant" | "user")) && message.is_object() {
            let content = match &message["content"] {
                Value::String(text) => vec![json!({"type": "text", "text": text})],
                Value::Array(items) => items.clone(),
                _ => {
                    events.push(WorkerEvent::notice("unknown Claude message content"));
                    return events;
                }
            };
            if kind == Some("assistant") {
                events.push(WorkerEvent::new(
                    "assistant",
                    json!({"message_id": message["id"], "parts": content, "usage": message["usage"], "raw": entry}),
                ));
                return events;
            }
            for part in content.iter().filter(|part| part.is_object()) {
                if part["type"].as_str() == Some("tool_result") {
                    let output = match part.get("content") {
                        None => String::new(),
                        Some(Value::String(text)) => text.clone(),
                        Some(other) => py_dumps(other, &PyOptions::default()),
                    };
                    events.push(WorkerEvent::new(
                        "tool.result",
                        json!({"id": part["tool_use_id"], "output": output, "is_error": truthy(&part["is_error"]), "raw": entry}),
                    ));
                } else if part["type"].as_str() == Some("text") {
                    let text = part.get("text").cloned().unwrap_or_else(|| json!(""));
                    events.push(WorkerEvent::new("context", json!({"text": text, "raw": entry})));
                }
            }
        } else if kind == Some("attachment") && entry["attachment"].is_object() {
            if let Some(rendered) = entry["attachment"]["rendered"].as_str() {
                events.push(WorkerEvent::new("context", json!({"text": rendered, "raw": entry})));
            }
        } else {
            let name = head(&py_str(&entry["type"]), 80);
            events.push(WorkerEvent::notice(format!(
                "Claude transcript entry {} is wire-only; CLI context is incomplete",
                py_repr(&name)
            )));
        }
        events
    }
}

fn clip_entry(text: &str, limit: usize) -> String {
    let length = text.chars().count();
    if length <= limit {
        text.to_owned()
    } else {
        format!("{}\n[clipped {} characters]", head(text, limit), length - limit)
    }
}

fn field(part: &Value, key: &str) -> String {
    part.get(key).map(py_str).unwrap_or_default()
}

/// The readable part of one subagent transcript entry: prompt, text, tool call, tool result. Wire noise is dropped.
pub fn sidechain_entries(entry: &Value) -> Vec<Value> {
    let kind = entry["type"].as_str();
    let message = &entry["message"];
    if !matches!(kind, Some("assistant" | "user")) || !message.is_object() {
        return Vec::new();
    }
    let content = match &message["content"] {
        Value::String(text) => vec![json!({"type": "text", "text": text})],
        Value::Array(items) => items.clone(),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for part in content.iter().filter(|part| part.is_object()) {
        match part["type"].as_str() {
            Some("text") => {
                if let Some(text) = part["text"].as_str()
                    && !text.trim_start().starts_with("<system-reminder>")
                {
                    let role = if kind == Some("user") { "prompt" } else { "text" };
                    out.push(json!({"kind": role, "text": clip_entry(text, MAX_SUBAGENT_TEXT)}));
                }
            }
            Some("tool_use") => {
                let input = part.get("input").cloned().unwrap_or_else(|| json!({}));
                let input = py_dumps(&input, &PyOptions::default().unicode());
                out.push(json!({"kind": "tool", "id": head(&field(part, "id"), 80),
                                "name": head(&field(part, "name"), 80), "input": clip_entry(&input, 1000)}));
            }
            Some("tool_result") => {
                let output = match part.get("content") {
                    None => String::new(),
                    Some(Value::Array(blocks)) => blocks
                        .iter()
                        .filter(|block| block.is_object())
                        .filter_map(|block| block["text"].as_str())
                        .collect(),
                    Some(other) => py_str(other),
                };
                out.push(json!({"kind": "result", "id": head(&field(part, "tool_use_id"), 80),
                                "output": clip_entry(&output, MAX_SUBAGENT_TEXT), "error": truthy(&part["is_error"])}));
            }
            _ => {}
        }
    }
    out
}

/// The agent id of `agent-<id>.jsonl`.
fn agent_id(name: &str) -> Option<&str> {
    let id = name.strip_prefix("agent-")?.strip_suffix(".jsonl")?;
    let valid = (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    valid.then_some(id)
}

fn regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|info| info.is_file())
}

/// Claude's own subagents: `<session>/subagents/agent-<id>.jsonl` plus `.meta.json`, read-only.
///
/// The meta file's `toolUseId` names the parent call (usually `Agent`) whose card shows the nested entries.
/// Files stay under the transcript's own directory; nothing here is taken from entry content.
pub struct SubagentReader {
    dir: PathBuf,
    offsets: HashMap<String, u64>,
    pending: HashMap<String, Vec<u8>>,
    entries: HashMap<String, Vec<Value>>,
    meta: HashMap<String, Value>,
    sent: HashMap<String, (usize, bool)>,
}

impl SubagentReader {
    pub fn new(transcript: &Path) -> Self {
        Self {
            dir: transcript.with_extension("").join("subagents"),
            offsets: HashMap::new(),
            pending: HashMap::new(),
            entries: HashMap::new(),
            meta: HashMap::new(),
            sent: HashMap::new(),
        }
    }

    pub fn poll(&mut self) -> Vec<WorkerEvent> {
        let Ok(listing) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut names: Vec<String> = listing
            .filter_map(Result::ok)
            .filter_map(|item| item.file_name().into_string().ok())
            .filter(|name| agent_id(name).is_some() && regular_file(&self.dir.join(name)))
            .collect();
        names.sort();
        let mut events = Vec::new();
        for name in names.into_iter().take(MAX_SUBAGENTS) {
            let Some(agent) = agent_id(&name).map(str::to_owned) else { continue };
            let meta_path = self.dir.join(format!("agent-{agent}.meta.json"));
            if regular_file(&meta_path) {
                let Ok(raw) = read_from(&meta_path, 0, 65536) else { continue };
                let Some(value) = decode(&raw) else { continue };
                if value.is_object() {
                    self.meta.insert(agent.clone(), value);
                }
            }
            let offset = self.offsets.get(&agent).copied().unwrap_or(0);
            let Ok(chunk) = read_from(&self.dir.join(&name), offset, CHUNK) else { continue };
            self.offsets.insert(agent.clone(), offset + chunk.len() as u64);
            let pending = self.pending.entry(agent.clone()).or_default();
            pending.extend_from_slice(&chunk);
            let items = self.entries.entry(agent.clone()).or_default();
            while let Some(line) = take_line(pending) {
                if let Some(entry) = decode(&line)
                    && entry.is_object()
                    && items.len() < MAX_SUBAGENT_ENTRIES
                {
                    items.extend(sidechain_entries(&entry));
                }
            }
            let meta = self.meta.get(&agent).cloned().unwrap_or_else(|| json!({}));
            let finished = truthy(&meta["finished"]);
            let state = (items.len(), finished);
            if self.sent.get(&agent) != Some(&state)
                && let Some(tool_use) = meta["toolUseId"].as_str()
            {
                self.sent.insert(agent.clone(), state);
                events.push(WorkerEvent::new(
                    "subagent",
                    json!({"tool_use_id": head(tool_use, 80), "agent_id": agent,
                           "agent_type": head(&field(&meta, "agentType"), 80),
                           "description": head(&field(&meta, "description"), 300), "finished": finished,
                           "entries": items.iter().take(MAX_SUBAGENT_ENTRIES).cloned().collect::<Vec<_>>(),
                           "clipped": items.len() >= MAX_SUBAGENT_ENTRIES}),
                ));
            }
        }
        events
    }
}
