//! What the runtime needs from modules that are built on top of it (`nx-manager`, `nx-services`). The binary
//! implements this; a section that needs another method adds it here.

use async_trait::async_trait;

#[async_trait]
pub trait Service: Send + Sync {
    fn start(&self);
    async fn stop(&self);
}

#[async_trait]
pub trait Services: Send + Sync {
    /// Autoarchive, attention, automations and scheduled sends.
    fn start(&self);
    async fn stop(&self);
    /// The Manager stops first, before any turn is interrupted.
    async fn shutdown_manager(&self);
}
