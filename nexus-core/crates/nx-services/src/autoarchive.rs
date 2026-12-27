//! Automatic archive of session trees idle longer than the configured threshold.
//!
//! `[sessions] auto_archive_idle_seconds` (default one hour, `0` disables) is re-read on every sweep, so a config edit
//! applies without restarting the daemon. A sweep archives whole root trees through the ordinary archive transition:
//! one `session.archived` event per tree and no interruption, stopped job or lost context. Idleness is the newest
//! `session.updated` in the tree, which message inserts and configuration changes set; reads, listings and status polls
//! never advance it.
//!
//! Manager episodes are ordinary root sessions and roll over the same way; the next Manager turn after an archive
//! starts a new episode.
//!
//! A tree stays unarchived while any session in it is running a turn, waiting for an approval or question, holding
//! pending input or running a background job. Those are work in progress, not idleness. The runtime decides that.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use nx_config::ConfigFile;
use nx_types::{CoreApi, CoreError};
use tokio::task::JoinHandle;

use crate::util::{Clock, lock, system_clock};

pub const DEFAULT_IDLE_SECONDS: f64 = 3600.0;
pub const SWEEP_INTERVAL_SECONDS: f64 = 60.0;

/// The live `[sessions] auto_archive_idle_seconds`; an invalid file keeps the default.
pub fn configured_idle_seconds(config: Option<&ConfigFile>) -> f64 {
    let values = match config {
        Some(config) => config.read(),
        None => ConfigFile::user().and_then(|c| c.read()),
    };
    values
        .ok()
        .and_then(|v| v["values"]["sessions"]["auto_archive_idle_seconds"].as_u64())
        .map_or(DEFAULT_IDLE_SECONDS, |v| v as f64)
}

/// The last sweep, for diagnostics.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub last_sweep: Option<f64>,
    pub last_archived: Vec<String>,
    pub last_error: Option<String>,
}

struct Inner {
    core: Arc<dyn CoreApi>,
    interval_seconds: f64,
    clock: Clock,
    status: Mutex<Status>,
    task: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct AutoArchive(Arc<Inner>);

impl AutoArchive {
    pub fn new(core: Arc<dyn CoreApi>) -> Self {
        Self::with(core, SWEEP_INTERVAL_SECONDS, system_clock())
    }

    pub fn with(core: Arc<dyn CoreApi>, interval_seconds: f64, clock: Clock) -> Self {
        Self(Arc::new(Inner {
            core,
            interval_seconds: interval_seconds.max(1.0),
            clock,
            status: Mutex::default(),
            task: Mutex::default(),
        }))
    }

    pub fn status(&self) -> Status {
        lock(&self.0.status).clone()
    }

    fn record(&self, now: Option<f64>, archived: &[String]) {
        if !archived.is_empty() {
            tracing::info!("auto-archived {} idle session tree(s)", archived.len());
        }
        let mut status = lock(&self.0.status);
        status.last_sweep = Some(now.unwrap_or_else(|| (self.0.clock)()));
        status.last_archived = archived.to_vec();
    }

    /// Run one bounded sweep.
    pub fn sweep(&self, now: Option<f64>, older_than: Option<f64>) -> Result<Vec<String>, CoreError> {
        let threshold = older_than.unwrap_or_else(|| configured_idle_seconds(None));
        let archived = self.0.core.archive_stale_sessions(threshold, now)?;
        self.record(now, &archived);
        Ok(archived)
    }

    pub async fn sweep_async(&self, now: Option<f64>, older_than: Option<f64>) -> Result<Vec<String>, CoreError> {
        let threshold = match older_than {
            Some(threshold) => threshold,
            None => tokio::task::spawn_blocking(|| configured_idle_seconds(None))
                .await
                .map_err(|e| CoreError::Internal(e.to_string()))?,
        };
        let archived = self.0.core.archive_stale_sessions_async(threshold, now).await?;
        self.record(now, &archived);
        Ok(archived)
    }

    pub fn start(&self) {
        let mut task = lock(&self.0.task);
        if task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let this = self.clone();
        *task = Some(tokio::spawn(async move {
            loop {
                // Cleanup must never block the daemon.
                let failed = this.sweep_async(None, None).await.err().map(|e| e.to_string());
                if let Some(error) = &failed {
                    tracing::error!("automatic session archive sweep failed: {error}");
                }
                lock(&this.0.status).last_error = failed;
                tokio::time::sleep(Duration::from_secs_f64(this.0.interval_seconds)).await;
            }
        }));
    }

    pub async fn stop(&self) {
        let task = lock(&self.0.task).take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }
}
