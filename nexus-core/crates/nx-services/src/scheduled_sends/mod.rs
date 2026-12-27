//! Scheduled sends: user messages saved now and delivered to a new session at a future time (docs/scheduled-sends.md).

pub mod service;
pub mod store;

#[cfg(test)]
mod tests;
