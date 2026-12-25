//! External workers (CLI-owned agent loops) and Core-owned terminals.

mod access;
mod labels;
mod screen;
mod terminals;

pub use access::{MAX_BODY, access_denial, input_request, parse_body, request_text};
pub use labels::{AGY_LABEL, CLAUDE_LABEL, LEGACY_LABEL, display_label, display_worker, label};
pub use terminals::{
    ExtraEnv, MAX_ATTACHMENTS, MAX_INPUT, MAX_RETAINED_TERMINALS, MAX_TERMINALS, RING_BYTES, Terminal,
    TerminalError, TerminalService, TerminalStream, dimensions, resolve_workspace,
};
