//! Language servers: the client, the server table, the shared manager and code lookups.

mod adapters;
mod client;
mod lookup;
mod manager;
mod servers;
#[cfg(test)]
mod tests;

pub use adapters::{manager_with_watches, shared_watches};
pub use client::{
    BoundedLog, Callbacks, ClientOptions, Document, LspClient, LspError, default_client_capabilities, file_uri,
    offset_from_position, position_from_offset, range_from_offsets, resolve, uri_to_path,
};
pub use lookup::{ReadAction, lookup};
pub use manager::{AcquireResult, Clock, LspManager, ManagerOptions, MemoryProbe, Watches, retry_delay};
pub use servers::{
    LanguageTable, LspConfig, RUST_ANALYZER_INSTALL, ServerSpec, TY_INSTALL, find_root, install_command_for,
    language_for_path, load_table, main_checkout_venv, resolve_executable, rust_analyzer_options,
};
