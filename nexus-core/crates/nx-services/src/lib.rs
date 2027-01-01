//! Automations, scheduled sends, attention, push, pairing, wake and auto-archive.
//!
//! The runtime is reached only through [`nx_types::CoreApi`].

use std::sync::Arc;

use nx_types::{Provider, ProviderError};

pub use nx_types::CoreError;

pub mod attention;
#[cfg(test)]
mod attention_tests;
pub mod autoarchive;
#[cfg(test)]
mod autoarchive_tests;
pub mod automations;
mod db;
pub mod pair;
#[cfg(test)]
mod pair_tests;
pub mod push;
#[cfg(test)]
mod push_tests;
pub mod scheduled_sends;
pub mod tickets;
mod util;
pub mod wake;
#[cfg(test)]
mod wake_tests;
mod yaml;

#[cfg(test)]
mod testing;

pub use util::{Clock, system_clock};

/// `llmhub`'s `provider_for`: the provider of a model ref and the bare model id.
pub type ProviderLookup = Arc<dyn Fn(&str) -> Result<(Arc<dyn Provider>, String), ProviderError> + Send + Sync>;

/// Without external workers: pass a lookup that has them where `claude-code` and `agy` models must work.
pub fn default_providers() -> ProviderLookup {
    Arc::new(|model| nx_llm::hub::provider_for(model, &|_| None))
}
