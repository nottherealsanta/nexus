//! External workers (CLI-owned agent loops) and Core-owned terminals.

mod access;
pub mod acp;
pub mod agent;
pub mod antigravity;
pub mod base;
pub mod claude_code;
mod labels;
pub mod records;
pub mod registry;
mod screen;
mod terminals;
#[cfg(test)]
mod tests;
pub mod transcript;

pub use access::{MAX_BODY, access_denial, input_request, parse_body, request_text};
pub use labels::{AGY_LABEL, CLAUDE_LABEL, LEGACY_LABEL, display_label, display_worker, label};
pub use terminals::{LeaseClock, 
    ExtraEnv, MAX_ATTACHMENTS, MAX_INPUT, MAX_RETAINED_TERMINALS, MAX_TERMINALS, RING_BYTES, Terminal,
    TerminalError, TerminalService, TerminalStream, dimensions, resolve_workspace,
};
