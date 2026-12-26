//! Everything `nx-runtime`'s agent loop needs to run one Manager turn (`ManagerService.build_agent`).
//! `nx-manager` builds this; the runtime constructs its `Agent` from it and keeps its ordinary Host.

use std::path::PathBuf;
use std::sync::Arc;

use crate::{Message, Provider, RetryPolicy, Tool};

/// One Manager turn: the provider and model the frozen snapshot names, the exact prompt and tools frozen when
/// the episode started, the episode's stored messages, and the retry policy.
pub struct ManagerAgent {
    pub session_id: String,
    pub provider: Arc<dyn Provider>,
    /// The bare provider model id.
    pub model: String,
    /// The configured `provider/model` reference, for logs and errors.
    pub model_ref: String,
    pub workspace: PathBuf,
    /// Tools in the order the model sees them (the frozen definitions, or the catalog if none were frozen).
    pub tools: Vec<Arc<dyn Tool>>,
    pub instructions: String,
    pub reasoning_effort: Option<String>,
    pub max_steps: usize,
    pub messages: Vec<Message>,
    pub conversation_id: String,
    pub retry_policy: RetryPolicy,
}
