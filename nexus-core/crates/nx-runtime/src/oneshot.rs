//! runtime.py 3320-3842: one-shot requests, titles, /btw, handoff.
//!
//! The handoff controller is separated from provider/session work so a stop can be
//! observed at the summary-to-session commit boundary without holding a lock.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// The in-memory state for one running handoff attempt.
///
/// Durable state remains in `nx_store`; this object coordinates the live request
/// and lets stop callers await the attempt's final result.
pub(crate) struct HandoffRun {
    pub(crate) id: String,
    pub(crate) session_id: String,
    pub(crate) reason: String,
    pub(crate) started_at: f64,
    pub(crate) stop_requested: AtomicBool,
    state: Mutex<HandoffRunState>,
    done: tokio::sync::Notify,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandoffRunState {
    Running,
    Stopping,
    Committing,
    Completed,
    Stopped,
    Failed,
}

impl HandoffRun {
    pub(crate) fn new(id: String, session_id: String, reason: String, started_at: f64) -> Self {
        Self {
            id,
            session_id,
            reason,
            started_at,
            stop_requested: AtomicBool::new(false),
            state: Mutex::new(HandoffRunState::Running),
            done: tokio::sync::Notify::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, HandoffRunState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn status(&self) -> HandoffRunState {
        self.state().clone()
    }

    pub(crate) fn request_stop(&self) -> bool {
        let mut state = self.state();
        match *state {
            HandoffRunState::Running => {
                self.stop_requested.store(true, Ordering::Release);
                *state = HandoffRunState::Stopping;
                true
            }
            HandoffRunState::Stopping => {
                self.stop_requested.store(true, Ordering::Release);
                true
            }
            HandoffRunState::Committing | HandoffRunState::Completed | HandoffRunState::Stopped
            | HandoffRunState::Failed => false,
        }
    }

    /// Atomically move to the commit phase unless a stop already won the race.
    pub(crate) fn begin_commit(&self) -> Result<(), HandoffStop> {
        let mut state = self.state();
        if self.stop_requested.load(Ordering::Acquire) || *state == HandoffRunState::Stopping {
            return Err(HandoffStop);
        }
        if *state != HandoffRunState::Running {
            return Err(HandoffStop);
        }
        *state = HandoffRunState::Committing;
        Ok(())
    }

    pub(crate) fn finish(&self, state: HandoffRunState) {
        debug_assert!(matches!(state, HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed));
        *self.state() = state;
        self.done.notify_waiters();
    }

    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.done.notified();
            if matches!(self.status(), HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed) {
                return;
            }
            notified.await;
        }
    }
}

/// Internal control-flow signal: a stop arrived before the new session committed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HandoffStop;

impl std::fmt::Display for HandoffStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("handoff was stopped")
    }
}

impl std::error::Error for HandoffStop {}

impl crate::Runtime {
    /// Record a one-shot exchange in the event stream, never in the agent's context.
    pub(crate) fn record_oneshot(&self, session_id: &str, kind: &str, result: &serde_json::Value) {
        self.bus.publish(
            "oneshot",
            serde_json::json!({
                "kind": kind,
                "request": result["body"],
                "text": result["text"],
                "usage": result["usage"],
                "model": result.get("model"),
            }),
            Some(session_id),
        );
    }

    /// Issue one independent provider request for an auxiliary task.
    pub async fn oneshot_request(
        &self,
        provider: &dyn nx_types::Provider,
        request: nx_types::Request,
    ) -> Result<serde_json::Value, nx_types::CoreError> {
        nx_llm::oneshot::ask(provider, request)
            .await
            .map_err(|error| nx_types::CoreError::Internal(error.to_string()))
    }

    /// Make a short title for a stopped voice recording; unusable configured models are skipped.
    pub async fn recording_title(&self, transcript: &str) -> Result<Option<String>, nx_types::CoreError> {
        let config = nx_config::config::ConfigFile::default()
            .read()
            .map_err(|error| nx_types::CoreError::Internal(error.to_string()))?;
        let refs = config["values"]["context"]["title_models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str);
        let transcript: String = transcript.chars().take(4000).collect();
        let prompt = nx_types::Message::new(
            nx_types::Role::User,
            vec![nx_types::Part::Text(nx_types::Text::new(format!(
                "{}\n\nTranscript:\n{}",
                nx_llm::oneshot::RECORDING_TITLE_INSTRUCTION,
                transcript
            )))],
        );
        for model_ref in refs {
            if model_ref.starts_with("mock/") {
                continue;
            }
            let Ok((provider, model)) = nx_llm::hub::provider_for(model_ref, &|_| None) else {
                continue;
            };
            let request = nx_types::Request {
                model,
                instructions: "You write short titles.".into(),
                messages: vec![prompt.clone()],
                tools: Vec::new(),
                reasoning_effort: None,
                conversation_id: None,
                thread_id: None,
                direct: None,
            };
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                nx_llm::oneshot::ask(provider.as_ref(), request),
            )
            .await;
            let Ok(Ok(result)) = result else { continue };
            let Some(text) = result["text"].as_str() else { continue };
            let title = nx_llm::oneshot::clean_title(text);
            if !title.is_empty() {
                return Ok(Some(title));
            }
        }
        Ok(None)
    }
}

// Handoff settlement/report helpers are kept on Runtime so every exit path makes
// the durable row, event stream, deferred reports and live controller agree.
impl crate::Runtime {
    /// Record a stop that won before the new session entered its commit phase.
    pub(crate) async fn settle_handoff_stopped(
        &self,
        controller: &HandoffRun,
    ) -> Result<(), nx_types::CoreError> {
        if matches!(controller.status(), HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed) {
            return Ok(());
        }
        let stopped_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| nx_types::CoreError::Internal(error.to_string()))?
            .as_secs_f64();
        self.store.update_handoff(
            &controller.id, "stopped", Some(stopped_at), Some(stopped_at), None, None,
        )?;
        self.bus.publish(
            "session.handoff_stopped",
            serde_json::json!({"handoff_id": controller.id, "started_at": controller.started_at, "stopped_at": stopped_at}),
            Some(&controller.session_id),
        )?;
        self.flush_deferred_reports(&controller.session_id).await?;
        controller.finish(HandoffRunState::Stopped);
        Ok(())
    }

    /// Persist and publish a failed handoff once; repeated cleanup is harmless.
    pub(crate) async fn fail_handoff(
        &self,
        controller: &HandoffRun,
        error: &str,
        to_session_id: Option<&str>,
    ) -> Result<(), nx_types::CoreError> {
        if matches!(controller.status(), HandoffRunState::Completed | HandoffRunState::Stopped | HandoffRunState::Failed) {
            return Ok(());
        }
        let error = if error.is_empty() { "error" } else { error };
        let finished_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|cause| nx_types::CoreError::Internal(cause.to_string()))?
            .as_secs_f64();
        self.store.update_handoff(
            &controller.id, "failed", None, Some(finished_at), to_session_id, Some(error),
        )?;
        self.bus.publish(
            "session.handoff_failed",
            serde_json::json!({"session_id": controller.session_id, "reason": controller.reason,
                "error": error, "handoff_id": controller.id}),
            Some(&controller.session_id),
        )?;
        self.flush_deferred_reports(&controller.session_id).await?;
        controller.finish(HandoffRunState::Failed);
        Ok(())
    }

    /// Return the public representation of a persisted handoff row.
    pub(crate) fn handoff_truth(
        &self,
        row: &serde_json::Value,
    ) -> Result<serde_json::Value, nx_types::CoreError> {
        let status = row.get("status").and_then(serde_json::Value::as_str).unwrap_or_default();
        match status {
            "completed" => {
                let mut payload = serde_json::json!({"id": row.get("id"), "status": "completed"});
                if let Some(to_session) = row.get("to_session_id").and_then(serde_json::Value::as_str) {
                    if let Some(session) = self.store.session(to_session)? {
                        payload["session"] = self.session_json(&session, None);
                    }
                }
                Ok(payload)
            }
            "failed" => {
                let mut payload = serde_json::json!({"id": row.get("id"), "status": "failed"});
                if let Some(error) = row.get("error").filter(|value| !value.is_null() && value.as_str() != Some("")) {
                    payload["error"] = error.clone();
                }
                Ok(payload)
            }
            _ => Ok(serde_json::json!({"id": row.get("id"), "status": "stopped"})),
        }
    }
}

// Last Python function ported: _handoff_truth.
