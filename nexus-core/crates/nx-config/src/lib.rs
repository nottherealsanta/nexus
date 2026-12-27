//! Configuration, permissions, shell syntax, hooks and agent files.

pub mod agent_overrides;
pub mod agents;
pub mod config;
pub mod hooks;
mod patch_paths;
pub mod permissions;
pub mod shell_syntax;
mod tomltext;
pub mod url;
mod yaml;

pub use config::{ConfigError, ConfigFile};
