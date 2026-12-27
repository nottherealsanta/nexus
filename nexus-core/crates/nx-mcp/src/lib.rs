//! MCP: servers configured in `config.toml`, reached through `mcp_tool_search` and `mcp_call`.
//!
//! See `manager` for the lifecycle, `bridge` for how server text becomes fenced context and `config`
//! for the entry dialects. PLAN.md item G.

pub mod bridge;
pub mod config;
pub mod manager;
pub mod oauth;
pub mod oauth_store;
pub mod project;
pub mod project_edit;
pub mod search;
mod transport;

pub use manager::{Connection, McpManager};
pub use project::ProjectMcp;

pub const MCP_SEARCH: &str = "mcp_tool_search";
pub const MCP_CALL: &str = "mcp_call";
pub const MCP_TOOLS: [&str; 2] = [MCP_SEARCH, MCP_CALL];
/// In a session's disabled list: `mcp:<server>`.
pub const DISABLED_PREFIX: &str = "mcp:";

/// The server is off, invalid, or could not be reached; the message says why.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct McpUnavailable(pub String);

impl From<McpUnavailable> for nx_types::CoreError {
    fn from(error: McpUnavailable) -> Self {
        Self::Tool(error.0)
    }
}
