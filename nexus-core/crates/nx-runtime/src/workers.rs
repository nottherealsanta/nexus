//! External-worker runtime hooks (`runtime.py` worker lines and `_worker_attention_why`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use nx_services::automations::service::{AutomationService, Options as AutomationOptions};
use nx_types::{CoreError, CoreResult, Session, ToolError, ToolOutput};
use serde_json::{Value, json};

use crate::Runtime;

/// Why an external worker child needs attention, without claiming Nexus cannot answer ACP prompts.
pub(crate) fn attention_why(worker: &Value) -> String {
    if worker["transport"] == nx_workers::antigravity::ACP_TRANSPORT {
        if worker["denied_actions"].as_array().is_some_and(|actions| !actions.is_empty()) {
            return "Nexus denied the ACP permission request; no approval was given, and the CLI may have continued \
                    without the tool."
                .into();
        }
        return "The Antigravity ACP session needs attention; no ACP permission was bypassed.".into();
    }
    "The CLI prompt cannot be answered by Nexus; Nexus approved nothing".into()
}

fn services() -> &'static Mutex<HashMap<usize, Weak<AutomationService>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, Weak<AutomationService>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

impl Runtime {
    /// Save one worker state row; a `needs_attention` state escalates to the parent (runtime.py 5795).
    pub(crate) fn save_worker_state(&self, session_id: &str, worker: &Value) -> CoreResult<()> {
        self.save_worker(session_id, worker.clone())?;
        if worker["status"] == "needs_attention" {
            let session = self.session(session_id)?;
            let needed = worker["error"].as_str().filter(|text| !text.is_empty()).unwrap_or("CLI attention required");
            self.escalate(&session, &json!({"needed": needed, "why": attention_why(worker)}))
                .map_err(|error| CoreError::Tool(error.0))?;
        }
        Ok(())
    }

    /// The automation service backing the `automation` and `notify` tools.
    fn automation_service(&self) -> Arc<AutomationService> {
        let key = self as *const Runtime as usize;
        if let Some(service) = services().lock().unwrap_or_else(|p| p.into_inner()).get(&key).and_then(Weak::upgrade) {
            return service;
        }
        let core: Arc<dyn nx_types::CoreApi> = self.shared();
        let service = Arc::new(AutomationService::new(core, self.store.clone(), AutomationOptions::default()));
        let mut table = services().lock().unwrap_or_else(|p| p.into_inner());
        table.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = table.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        table.insert(key, Arc::downgrade(&service));
        service
    }

    /// The `automation` tool (`run_automation` in `_agent`).
    pub(crate) async fn automation_tool(&self, session: &Session, args: &Value) -> Result<ToolOutput, ToolError> {
        if session.launched_by == "automation" {
            return Err(ToolError::new("an automation's run cannot manage automations; only a person can start one"));
        }
        let service = self.automation_service();
        let text = nx_services::automations::tool::run(&service, args, &session.project_id).await?;
        Ok(ToolOutput::from(text))
    }

    /// The `notify` tool (`run_notify` in `_agent`).
    pub(crate) fn notify_tool(&self, session_id: &str, args: &Value) -> Result<String, ToolError> {
        let service = self.automation_service();
        service
            .notify(session_id, args)
            .map_err(|error| ToolError::new(error.message().trim_matches(['\'', '"']).to_owned()))
    }

    /// The `ticket` tool (plans/102-tickets.md): ticket files backed by the attached services.
    pub(crate) async fn ticket_tool(&self, session: &Session, args: &Value) -> Result<ToolOutput, ToolError> {
        let Some(services) = self.services() else {
            return Err(ToolError::new("tickets are not available"));
        };
        let text = services.ticket_tool(session, args).await?;
        Ok(ToolOutput::from(text))
    }
}
