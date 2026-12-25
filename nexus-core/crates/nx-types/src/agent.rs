//! Agent configuration records and what it takes to run an agent loop.

use std::path::PathBuf;
use std::sync::Arc;

use crate::{Message, Provider, Tool};

/// One agent file (`agents.AgentDef`); `nx-config` loads them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentDef {
    pub name: String,
    pub description: String,
    /// The Markdown body.
    pub prompt: String,
    /// `builtin`, `global` or `project`.
    pub source: String,
    pub path: String,
    pub mode: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `None` is every task tool.
    pub tools: Option<Vec<String>>,
    /// Control tools; never implied.
    pub control: Vec<String>,
    pub steps: Option<i64>,
    /// `(rule, "ask" | "deny")` in file order.
    pub permission: Vec<(String, String)>,
    pub color: Option<String>,
    pub delegates: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: f64,
    pub max_wait: f64,
    pub max_elapsed: f64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self { max_attempts: 3, base_delay: 1.0, max_wait: 30.0, max_elapsed: 60.0 }
    }
}

/// What a module hands the runtime to build a loop for a session it configures itself (the Manager's
/// `build_agent`); the runtime adds rendering, hooks and persistence.
#[derive(Clone)]
pub struct AgentSpec {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub model_ref: String,
    pub workspace: PathBuf,
    pub tools: Vec<Arc<dyn Tool>>,
    pub instructions: String,
    pub reasoning_effort: Option<String>,
    pub max_steps: usize,
    pub messages: Vec<Message>,
    pub conversation_id: String,
}
