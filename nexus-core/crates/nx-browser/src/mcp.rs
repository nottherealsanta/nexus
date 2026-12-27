//! What the browser code needs from an MCP stdio session (Python's `mcp.manager.Connection`). The caller
//! supplies the implementation.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

/// A stdio server to start.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Added to the child's environment, in order.
    pub env: Vec<(String, String)>,
    pub connect_timeout: Duration,
    pub call_timeout: Duration,
}

/// A tool result: MCP content blocks (`{"type": "text", "text": …}`, images).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpResult {
    pub content: Vec<Value>,
    pub is_error: bool,
}

#[async_trait]
pub trait Connection: Send + Sync {
    /// `"connected"`, `"failed"`, or anything else before and after.
    fn state(&self) -> String;
    /// Connect if needed, then call the tool. Dropping the future abandons the call.
    async fn call(&self, tool: &str, arguments: Value) -> Result<McpResult, String>;
    /// No further reconnects.
    fn retire(&self);
    async fn close(&self);
}

/// `(event kind starting `mcp.`, data)`.
pub type ServerPublish = Arc<dyn Fn(&str, Value) + Send + Sync>;

pub trait Connector: Send + Sync {
    /// A session that has not started its process yet. `log_file` receives the server's stderr.
    fn connection(&self, config: ServerConfig, publish: ServerPublish, log_file: PathBuf) -> Arc<dyn Connection>;
}
