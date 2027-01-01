//! The server's Manager wiring: the service, its view source over `ClientViews`, the shared web/browser/MCP
//! tools and the runtime's provider lookup.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use nx_manager::registry::Registry;
use nx_manager::service::{ExternalTools, ManagerService, ProviderLookup, SharedManager};
use nx_manager::view::ViewSource;
use nx_runtime::Runtime;
use nx_types::{CoreApi, CoreError, ToolError, ToolOutput};
use serde_json::Value;

use crate::client_views::ClientViews;

type DetachListener = Arc<dyn Fn(&str) + Send + Sync>;

/// `ClientViews` reached through a late `attach`, so the service can be built before the app holds its
/// stream table; every Manager route calls [`attach`] before using the service.
#[derive(Default)]
pub(crate) struct SharedViews {
    inner: OnceLock<Arc<ClientViews>>,
    listeners: std::sync::Mutex<Vec<DetachListener>>,
}

impl SharedViews {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn attach(&self, views: &Arc<ClientViews>) {
        if self.inner.set(views.clone()).is_ok() {
            let listeners = std::mem::take(&mut *self.listeners.lock().unwrap_or_else(|e| e.into_inner()));
            for listener in listeners {
                views.on_detach(listener);
            }
        }
    }
}

impl ViewSource for SharedViews {
    fn view_for(&self, stream_id: &str) -> Option<Value> {
        self.inner.get()?.view_for(stream_id)
    }

    fn has_stream(&self, stream_id: &str) -> bool {
        self.inner.get().is_some_and(|views| views.has_stream(stream_id))
    }

    fn on_detach(&self, callback: DetachListener) {
        if let Some(views) = self.inner.get() {
            views.on_detach(callback);
        } else {
            self.listeners.lock().unwrap_or_else(|e| e.into_inner()).push(callback);
        }
    }
}

/// The server's stream store attached to the runtime's Manager (idempotent).
pub(crate) fn attach(runtime: &Arc<Runtime>, views: &Arc<ClientViews>) {
    if let Some(services) = crate::services::of(runtime) {
        services.views.attach(views);
    }
}

struct WebSettings;

fn web_value(key: &str) -> Value {
    nx_config::ConfigFile::user()
        .ok()
        .and_then(|file| file.read().ok())
        .map(|values| values["values"]["web"][key].clone())
        .unwrap_or(Value::Null)
}

impl nx_tools::Settings for WebSettings {
    fn web_fetch_timeout_s(&self) -> f64 {
        web_value("fetch_timeout_s").as_f64().unwrap_or(20.0)
    }

    fn web_search_url(&self) -> String {
        web_value("search_url").as_str().map_or_else(|| nx_tools::DefaultSettings.web_search_url(), str::to_owned)
    }

    fn cargo_env(&self, _workspace: &Path) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// The Manager's shared web, browser and MCP tools (`nx-tools` and the runtime).
struct RuntimeTools {
    runtime: Arc<Runtime>,
}

fn tool_error(error: CoreError) -> ToolError {
    ToolError::new(error.message().to_owned())
}

#[async_trait]
impl ExternalTools for RuntimeTools {
    async fn web_search(&self, args: Value) -> Result<ToolOutput, ToolError> {
        nx_tools::web_search::run(args, &WebSettings).await
    }

    async fn web_fetch(&self, args: Value) -> Result<ToolOutput, ToolError> {
        nx_tools::web_fetch::run(args, &WebSettings).await
    }

    async fn workspace(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        ctx: nx_types::ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        self.runtime.manager_workspace_tool(session_id, tool, args, ctx).await
    }

    async fn code(
        &self,
        session_id: &str,
        args: Value,
        ctx: nx_types::ToolContext,
        tools: Vec<Arc<dyn nx_types::Tool>>,
    ) -> Result<ToolOutput, ToolError> {
        let spec = nx_tools::spec("code").unwrap_or(nx_types::ToolSpec {
            name: "code".into(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object"}),
        });
        self.runtime.manager_code_tool(session_id, spec, tools).run(args, ctx).await
    }

    async fn browser(
        &self,
        session_id: &str,
        tool: &str,
        args: Value,
        call_id: Option<&str>,
    ) -> Result<ToolOutput, ToolError> {
        CoreApi::browser_call(self.runtime.as_ref(), session_id, tool, args, call_id).await.map_err(tool_error)
    }

    async fn mcp_search(&self, session_id: &str, args: &Value) -> Result<ToolOutput, ToolError> {
        CoreApi::mcp_search(self.runtime.as_ref(), session_id, args).await.map_err(tool_error)
    }

    async fn mcp_call(&self, session_id: &str, args: &Value) -> Result<ToolOutput, ToolError> {
        CoreApi::mcp_call(self.runtime.as_ref(), session_id, args).await.map_err(tool_error)
    }
}

/// `runtime.provider_for`: the runtime's scripted-provider override, then `nx-llm`'s hub.
struct RuntimeLookup(Arc<Runtime>);

impl ProviderLookup for RuntimeLookup {
    fn provider_for(&self, reference: &str) -> Result<(Arc<dyn nx_types::Provider>, String), String> {
        self.0.provider_lookup(reference)
    }
}

/// The runtime's Manager service (Nex), or an error when services are not installed.
pub(crate) fn service(runtime: &Arc<Runtime>) -> Result<Arc<ManagerService>, CoreError> {
    crate::services::of(runtime)
        .map(|services| services.manager.clone())
        .ok_or_else(|| CoreError::Internal("the Manager is not available".into()))
}

/// The General agent registry attached to this runtime.
pub(crate) fn registry(runtime: &Arc<Runtime>) -> Result<Arc<Registry>, CoreError> {
    crate::services::of(runtime)
        .map(|services| services.registry.clone())
        .ok_or_else(|| CoreError::Internal("the Manager is not available".into()))
}

/// Construct the Manager services for this runtime with the server's seams: one per General agent, with Nex for
/// every `/api/manager/*` route.
pub(crate) fn install(runtime: &Arc<Runtime>, views: Arc<SharedViews>) -> Result<Arc<Registry>, CoreError> {
    let home = nx_base::paths::home().map_err(|error| CoreError::Internal(error.to_string()))?;
    if let Err(error) = nx_manager::general::migrate_from_manager(&home) {
        tracing::warn!(path = %home.display(), %error, "the Manager soul and memory were not migrated to Nex");
    }
    let config = nx_config::ConfigFile::user().map_err(|error| CoreError::Internal(error.to_string()))?;
    let clock: nx_manager::retrieval::Clock = nx_services::system_clock();
    let shared = SharedManager::new(runtime.clone(), runtime.store.clone(), config, clock);
    let configure: nx_manager::registry::Configure = {
        let runtime = runtime.clone();
        Arc::new(move |service: &Arc<ManagerService>| {
            service.set_external_tools(Arc::new(RuntimeTools { runtime: runtime.clone() }));
            service.set_provider_lookup(Arc::new(RuntimeLookup(runtime.clone())));
        })
    };
    let registry = Registry::new(home, shared, Some(views as Arc<dyn ViewSource>), configure)
        .map_err(CoreError::Internal)?;
    let _ = registry.nex().map_err(CoreError::Internal)?;
    Ok(registry)
}
