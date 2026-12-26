//! Shared conversation types, codec, tool shape and the traits between crates.
//!
//! # Cancellation
//!
//! Python cancels a task and lets `CancelledError` unwind. Here:
//!
//! - **Dropping a future or stream must be safe** at every await point: no held state is left half
//!   written, child processes are killed (`kill_on_drop` or a guard), and writes that must finish are
//!   spawned or done on a blocking thread. This is how a tool call, provider stream or `CoreApi` call is
//!   abandoned.
//! - **Explicit cancellation** (work the caller does not own as a future: spawned tasks, services,
//!   background loops) takes a [`CancellationToken`]; select on `token.cancelled()` and clean up.
//!   Hand children a `token.child_token()`.

mod agent;
pub mod codec;
mod core_api;
mod error;
pub mod manager_agent;
mod events;
mod provider;
pub mod questions;
mod records;
pub mod snapshot;
mod tool;
pub mod transcribe;
mod types;

pub use agent::{AgentDef, AgentSpec, RetryPolicy};
pub use core_api::*;
pub use error::CoreError;
pub use events::{EventSink, Observer, Publish};
pub use manager_agent::ManagerAgent;
pub use provider::{EventStream, Provider, redact_headers};
pub use records::{Project, Session, StoredMessage};
pub use tokio_util::sync::CancellationToken;
pub use tool::*;
pub use transcribe::*;
pub use types::*;
