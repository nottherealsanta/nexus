//! Turn policy helpers ported from runtime.py (lines 3843–3999).

use nx_types::{CoreError, Session};

use crate::Runtime;

impl Runtime {
    /// Keep configured disabled tools which are available to this project. A project-only tool
    /// must not make unrelated disabled entries invalid in another project.
    pub fn default_disabled(
        &self,
        project_path: Option<&str>,
        names: &[String],
    ) -> Result<Vec<String>, CoreError> {
        let extra = self.switchable(project_path)?;
        let mut kept = Vec::new();
        for name in names {
            if Self::check_tool_names(std::slice::from_ref(name), &extra, &self.tool_names()).is_ok() {
                kept.push(name.clone());
            }
        }
        Ok(kept)
    }

    /// Validate disabled tool names while preserving input order and Python's user-facing errors.
    pub fn check_tool_names(
        names: &[String],
        extra: &[String],
        known: &[String],
    ) -> Result<Vec<String>, CoreError> {
        let mut all_known = known.to_vec();
        all_known.extend(extra.iter().cloned());
        let unknown: Vec<_> = names.iter().filter(|name| !all_known.contains(name)).cloned().collect();
        if !unknown.is_empty() {
            return Err(CoreError::Invalid(format!(
                "unknown tools: {}; known: {}",
                unknown.join(", "),
                all_known.join(", "),
            )));
        }
        Ok(names.to_vec())
    }

    pub(crate) fn root(&self, session: &Session) -> Result<Session, CoreError> {
        let mut root = session.clone();
        while let Some(parent_id) = root.parent_id.as_deref() {
            root = self.session(parent_id)?;
        }
        Ok(root)
    }

    pub(crate) async fn start_job(
        &self,
        session: &Session,
        root: &Session,
        args: &serde_json::Value,
        ctx: &nx_types::ToolContext,
    ) -> Result<String, CoreError> {
        self.start_job_impl(session, root, args, ctx).await
    }

    pub(crate) async fn job_finished(&self, job: &nx_tools::bash_jobs::Job) -> Result<(), CoreError> {
        self.job_finished_impl(job).await
    }

    /// Tell the session continuing the job's work, not the session which handed it off.
    /// Waking the old session would start a second copy of the task beside its continuation.
    pub(crate) fn deliver_job_notice(&self, job: &nx_tools::bash_jobs::Job) -> Result<(), CoreError> {
        self.deliver_job_notice_impl(job)
    }

    pub(crate) fn job_session(&self, job: &nx_tools::bash_jobs::Job) -> Result<Option<String>, CoreError> {
        self.job_session_impl(job)
    }

    /// File the job under its own root or a root which continues it after a handoff.
    pub(crate) fn job_root(&self, job_id: &str, root_id: &str) -> Result<String, CoreError> {
        self.job_root_impl(job_id, root_id)
    }

    /// Move notices and queued messages which reached a session during its handoff.
    pub(crate) fn move_to_continuation(
        &self,
        session_id: &str,
        leftover: &[String],
    ) -> Result<(), CoreError> {
        self.move_to_continuation_impl(session_id, leftover)
    }

    pub(crate) fn job_notice(job: &nx_tools::bash_jobs::Job) -> String {
        Self::job_notice_impl(job)
    }

    /// Rebind explicit session changes at dispatch boundaries, never during a running call.
    pub(crate) fn refresh_call(&self, active: &mut crate::assembly::Agent, session_id: &str) -> Result<(), CoreError> {
        self.refresh_call_impl(active, session_id)
    }
}
