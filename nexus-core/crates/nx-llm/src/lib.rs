//! The LLM hub (`llmhub/`): every provider normalized to one conversation and stream shape, sign-ins, the
//! model catalog, retries, one-shot requests, context counting, cache warming, plan usage and the offline
//! mock.
//!
//! A provider is an `nx_types::Provider`: a name, `body(request)` (the JSON it would send) and
//! `stream(request)`. There is one module per wire dialect; `providers` says which provider speaks which, and
//! with what quirks. Adapters never read credentials: they take a header source from `auth`.

pub mod accounts;
pub mod anthropic;
pub mod anthropic_policy;
pub mod anthropic_schema;
pub mod auth;
pub mod cache_warmer;
pub mod catalog;
pub mod chat;
pub mod claude_usage;
pub mod counting;
pub mod http;
pub mod hub;
pub mod image_prep;
pub mod mock;
pub mod oneshot;
pub mod provider_usage;
pub mod providers;
pub mod responses;
pub mod retry;
pub mod sse;
mod util;

#[cfg(test)]
mod flow_tests;
