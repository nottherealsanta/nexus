//! Everything `Runtime.__init__` keeps in memory. A section adds fields here when it needs more.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// One running turn. Cancelling asks the owned task to stop; `done` turns true when the task, bookkeeping
/// included, has ended.
#[derive(Clone)]
pub struct TurnHandle {
    pub cancel: CancellationToken,
    pub done: tokio::sync::watch::Receiver<bool>,
}

#[derive(Default)]
pub struct State {
    pub turns: HashMap<String, TurnHandle>,
    /// Session id -> its prompt-cache refresh scheduler.
    pub warmers: HashMap<String, Arc<nx_llm::cache_warmer::CacheWarmer>>,
    /// Session id -> its turn is inside a tool call.
    pub cache_blocked: HashMap<String, bool>,
    /// Approval id -> waiting request.
    pub approvals: indexmap::IndexMap<String, PendingApproval>,
    /// Session -> grant keys from "allow for this session" (K7); lost on restart.
    pub grants: HashMap<String, HashSet<String>>,
    pub questions: indexmap::IndexMap<String, PendingQuestionWait>,
    /// Question id -> "answered" or "cancelled" (bounded tombstones, oldest first).
    pub resolved_questions: VecDeque<(String, String)>,
    pub project_mcps: HashMap<String, Arc<nx_mcp::ProjectMcp>>,
    /// Session id -> notices waiting for its next model call.
    pub inboxes: HashMap<String, Vec<InboxItem>>,
    /// Child id -> parent id, for children started with `wait: false`.
    pub notify: indexmap::IndexMap<String, String>,
    /// Parent id -> resumed children whose report is still pending.
    pub resume_waiting: HashMap<String, HashSet<String>>,
    /// Parent handing off -> child ids whose delivery waits.
    pub deferred_reports: HashMap<String, Vec<String>>,
    /// Session handing off -> finished shells whose notice waits.
    pub deferred_jobs: HashMap<String, Vec<Arc<nx_tools::bash_jobs::Job>>>,
    /// Child id -> blocks it reported, until its parent's report carries them.
    pub escalations: indexmap::IndexMap<String, Vec<String>>,
    /// Session id -> how its last turn failed.
    pub errors: HashMap<String, String>,
    /// Session id -> that failure's full error (status, body).
    pub error_details: HashMap<String, Value>,
    /// Turns a full disk may have left unclosed.
    pub disk_full_turns: HashSet<String>,
    /// Accepted prompts not yet saved.
    pub disk_full_prompts: HashMap<String, (nx_types::Message, Option<String>)>,
    /// Session id -> parent id (never changes).
    pub parents: HashMap<String, Option<String>>,
    pub removing_worktrees: HashSet<PathBuf>,
    pub closing_sessions: HashSet<String>,
    pub closing_projects: HashSet<String>,
    /// Sessions whose handoff summary is being written.
    pub handoffs: HashSet<String>,
    /// Titles and automatic handoffs.
    pub background: Vec<tokio::task::JoinHandle<()>>,
    pub maintenance: Option<(CancellationToken, tokio::task::JoinHandle<()>)>,
    /// Model id -> takes image input; set when a turn starts, absent means yes.
    pub vision: HashMap<String, bool>,
    /// Session id -> a validated, not-yet-applied move.
    pub pending_directories: HashMap<String, Value>,
    /// Idempotency key -> its lock and owner/waiter count.
    pub mutation_locks: HashMap<String, (Arc<tokio::sync::Mutex<()>>, usize)>,
    /// Session id -> what its current model request has streamed so far.
    pub live_partials: HashMap<String, nx_store::live::LivePartial>,
    /// Handoff id -> live control.
    pub handoff_runs: HashMap<String, HandoffRun>,
    /// `(blob sha, mime)` -> data URL, least recently used first.
    pub data_urls: indexmap::IndexMap<(String, String), String>,
    /// What startup recovery did.
    pub recovered: Vec<Value>,
}

/// The live control for one handoff attempt; the durable row is the truth after restart.
pub struct HandoffRun {
    pub id: String,
    pub session_id: String,
    pub reason: String,
    pub started_at: f64,
    pub status: String,
    pub stop_requested: bool,
    /// Stops the provider request writing the summary.
    pub provider: CancellationToken,
    pub done: tokio::sync::watch::Sender<bool>,
    pub result: Option<Value>,
}

/// A tool call waiting for the user's answer.
pub struct PendingApproval {
    pub session_id: String,
    pub reply: tokio::sync::oneshot::Sender<bool>,
    pub request: Value,
}

/// An `ask` call waiting for answers.
pub struct PendingQuestionWait {
    pub question: nx_types::questions::PendingQuestion,
    /// The answers, or why the question was closed.
    pub reply: tokio::sync::oneshot::Sender<Result<Value, String>>,
}

pub enum InboxItem {
    Text(String),
    Notice(Box<crate::agent_loop::Notice>),
}
