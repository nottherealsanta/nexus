//! Normalized conversation and stream types shared by every provider (`llmhub/types.py`).
//!
//! Each part a provider produced keeps the exact wire item it came from (`raw`) and the provider that
//! made it (`origin`), so a replay to the same provider is lossless.

use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    pub text: String,
    pub origin: Option<String>,
    pub raw: Option<Value>,
    /// The user pasted this text and the clients show a marker. Providers still receive `text`.
    pub collapsed: bool,
    /// A short client label for a collapsed part; storage and UI only.
    pub label: Option<String>,
}

impl Text {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }
}

/// Visible reasoning summary; `raw` carries the opaque state to send back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reasoning {
    pub summary: String,
    pub origin: Option<String>,
    pub raw: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON text exactly as the model produced it.
    pub arguments: String,
    pub origin: Option<String>,
    pub raw: Option<Value>,
}

/// An image a tool returned, kept as a reference to a stored artifact. `data_url` is filled just before a
/// provider sees the message and is never stored or sent to clients.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Media {
    pub artifact: String,
    pub mime: String,
    pub name: String,
    pub data_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub output: String,
    pub is_error: bool,
    /// Images that come after `output`, in order.
    pub media: Vec<Media>,
    /// Source facts; an external-worker Agent call carries `sidechain` here.
    pub raw: Option<Value>,
    /// UI-only unified diff of a file edit; providers never read it.
    pub diff: Option<String>,
}

impl ToolResult {
    /// The images a provider should send: only those whose bytes were filled in.
    pub fn images(&self) -> impl Iterator<Item = &Media> {
        self.media.iter().filter(|m| m.data_url.as_deref().is_some_and(|u| !u.is_empty()))
    }
}

/// User image: its bytes (`data_url`) as sent, or a stored reference (`artifact`, `mime`).
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub data_url: Option<String>,
    pub name: String,
    pub artifact: Option<String>,
    pub mime: Option<String>,
}

impl Default for Image {
    fn default() -> Self {
        Self { data_url: None, name: "image.png".into(), artifact: None, mime: None }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(Text),
    Reasoning(Reasoning),
    ToolCall(ToolCall),
    ToolResult(ToolResult),
    Image(Image),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn new(role: Role, parts: Vec<Part>) -> Self {
        Self { role, parts }
    }
}

/// Whether a request carries any image, a user's or a tool's.
pub fn has_images(messages: &[Message]) -> bool {
    messages.iter().flat_map(|m| &m.parts).any(|p| match p {
        Part::Image(_) => true,
        Part::ToolResult(r) => r.images().next().is_some(),
        _ => false,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenTaskBudget {
    pub total: i64,
    pub remaining: Option<i64>,
}

/// The extra fields of Python's `anthropic.DirectRequest`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DirectOptions {
    pub cache_retention: Option<String>,
    pub prewarm: bool,
    pub tool_choice: Option<String>,
    pub forced_tool: Option<String>,
    pub stable_system_chars: Option<usize>,
    pub task_budget: Option<TokenTaskBudget>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    pub model: String,
    pub instructions: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub reasoning_effort: Option<String>,
    /// Stable per conversation; used for prompt caching.
    pub conversation_id: Option<String>,
    /// The session's own id; falls back to `conversation_id`.
    pub thread_id: Option<String>,
    /// `Some` where Python has a `DirectRequest`.
    pub direct: Option<DirectOptions>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    EndTurn,
    ToolCalls,
    MaxTokens,
    Other,
}

impl Stop {
    pub fn as_str(self) -> &'static str {
        match self {
            Stop::EndTurn => "end_turn",
            Stop::ToolCalls => "tool_calls",
            Stop::MaxTokens => "max_tokens",
            Stop::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The HTTP request as sent. Credential headers are redacted.
    WireRequest {
        method: String,
        url: String,
        headers: Map<String, Value>,
        body: Value,
    },
    WireResponse {
        status: u16,
        headers: Map<String, Value>,
    },
    /// One server-sent event exactly as received (data parsed as JSON).
    WireEvent {
        name: String,
        data: Value,
    },
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    ToolCallStarted {
        id: String,
        name: String,
    },
    ToolArgsDelta {
        id: String,
        delta: String,
    },
    /// A finished part, ready to append to the assistant message.
    PartDone(Part),
    Usage(Usage),
    Done {
        stop: Stop,
        response_id: Option<String>,
        detail: Option<String>,
    },
}

/// Where a provider failure happened; retries are allowed only before response stream events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    Transport,
    Response,
    #[default]
    Stream,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Transport => "transport",
            Phase::Response => "response",
            Phase::Stream => "stream",
        }
    }
}

/// A provider failure with a short, credential-free message.
#[derive(Clone, Debug, Default)]
pub struct ProviderError {
    pub message: String,
    pub status: Option<u16>,
    pub body: Option<String>,
    pub phase: Phase,
    /// The provider's requested wait in seconds.
    pub retry_after: Option<f64>,
    /// Python's `httpx.TransportError` class name (`ConnectError`, `ReadTimeout`, ...) when the connection
    /// itself failed.
    pub network_kind: Option<String>,
}

impl ProviderError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), ..Self::default() }
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}
