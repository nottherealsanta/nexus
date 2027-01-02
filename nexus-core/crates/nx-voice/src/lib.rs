// Style lints left in the compact ports of the live voice modules.
#![allow(
    dead_code,
    clippy::collapsible_else_if,
    clippy::collapsible_if,
    clippy::possible_missing_else,
    clippy::type_complexity,
    clippy::too_many_arguments,
    clippy::chunks_exact_to_as_chunks
)]

//! Voice, including the Manager live voice.

pub mod audio;
pub mod benchmark;
pub mod download;
pub mod engine;
pub mod hf_cache;
pub mod install;
pub mod live;
pub mod live_sim;
pub mod manager;
pub mod model;
pub mod ogg;
pub mod speech;
pub mod status;
pub mod store;
pub mod voices;
