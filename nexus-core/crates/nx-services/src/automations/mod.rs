//! Automations: scheduled checks that start an agent session only when a condition holds (docs/automations.md).

pub mod condition;
pub mod files;
pub mod routine;
pub mod schedule;
pub mod service;
pub mod store;
pub mod tool;

#[cfg(test)]
mod tests;
