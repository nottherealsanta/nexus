//! Tickets: Markdown files in `<home>/tickets/` that outlive sessions (plans/102-tickets.md, docs/tickets.md).

pub mod files;
pub mod service;
pub mod start;
pub mod tool;

#[cfg(test)]
mod tests;
