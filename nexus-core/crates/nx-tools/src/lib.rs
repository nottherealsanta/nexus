//! Built-in tools, skills, extensions, bash jobs and kernels.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use nx_types::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::Value;

pub mod bash;
pub mod bash_jobs;
pub mod edit;
pub mod extensions;
pub mod firecrawl;
pub mod firecrawl_tool;
pub mod glob;
pub mod grep;
pub mod html_markdown;
pub mod images;
pub mod kernels;
pub mod output_filter;
pub mod pastes;
pub mod patch;
pub mod py;
pub mod read;
pub mod read_repeat;
pub mod searchservice;
pub mod sidecar;
pub mod skills;
pub mod suggest;
pub mod walk;
pub mod web_fetch;
pub mod web_search;
pub mod write;

/// What tools need from the daemon's configuration (`ConfigFile`, `cargo_env`).
pub trait Settings: Send + Sync {
    /// `[web] fetch_timeout_s`.
    fn web_fetch_timeout_s(&self) -> f64;
    /// `[web] search_url`.
    fn web_search_url(&self) -> String;
    /// `cargo_env.extra_env(workspace)`.
    fn cargo_env(&self, workspace: &Path) -> Vec<(String, String)>;
}

/// The built-in defaults, for tests and tool-only use.
pub struct DefaultSettings;

impl Settings for DefaultSettings {
    fn web_fetch_timeout_s(&self) -> f64 {
        20.0
    }
    fn web_search_url(&self) -> String {
        "http://127.0.0.1:18765/search".into()
    }
    fn cargo_env(&self, _: &Path) -> Vec<(String, String)> {
        Vec::new()
    }
}

const SPECS: &str = include_str!("specs.json");

/// The spec of a built-in tool, exactly as Python sends it.
pub fn spec(name: &str) -> Option<ToolSpec> {
    let items: Value = serde_json::from_str(SPECS).ok()?;
    let item = items.as_array()?.iter().find(|item| item["name"] == name)?;
    Some(ToolSpec {
        name: name.to_owned(),
        description: item["description"].as_str()?.to_owned(),
        parameters: item["parameters"].clone(),
    })
}

struct Builtin {
    spec: ToolSpec,
    settings: Arc<dyn Settings>,
}

#[async_trait]
impl Tool for Builtin {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    async fn run(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let settings = self.settings.as_ref();
        match self.spec.name.as_str() {
            "read" => read::run(args, ctx).await,
            "write" => write::run(args, ctx).await,
            "edit" => edit::run(args, ctx).await,
            "patch" => patch::run(args, ctx).await,
            "grep" => grep::run(args, ctx).await,
            "glob" => glob::run(args, ctx).await,
            "bash" => bash::run(args, ctx, settings, None, None).await,
            "web_search" => web_search::run(args, settings).await,
            "web_fetch" => web_fetch::run(args, settings).await,
            "firecrawl" => firecrawl_tool::run(args).await,
            "bash_output" => Err(ToolError::new("bash_output requires the daemon's job registry")),
            "bash_kill" => Err(ToolError::new("bash_kill requires the daemon's job registry")),
            "ask" => Err(ToolError::new("ask requires the daemon's question registry")),
            "code" => Err(ToolError::new("code requires a daemon kernel registry")),
            other => Err(ToolError(format!("unknown tool {other}"))),
        }
    }
}

fn build(names: &[&str], settings: &Arc<dyn Settings>) -> Vec<Arc<dyn Tool>> {
    names
        .iter()
        .filter_map(|name| spec(name))
        .map(|spec| Arc::new(Builtin { spec, settings: settings.clone() }) as Arc<dyn Tool>)
        .collect()
}

/// `DEFAULT_TOOLS`.
pub fn default_tools(settings: Arc<dyn Settings>) -> Vec<Arc<dyn Tool>> {
    build(
        &[
            "read",
            "grep",
            "glob",
            "bash",
            "edit",
            "patch",
            "write",
            "web_search",
            "web_fetch",
            "firecrawl",
            "ask",
            "code",
        ],
        &settings,
    )
}

/// `BASH_JOB_TOOLS`: granted with bash for background jobs.
pub fn bash_job_tools(settings: Arc<dyn Settings>) -> Vec<Arc<dyn Tool>> {
    build(&["bash_output", "bash_kill"], &settings)
}

/// Python's `bool(value)`, for the flags the tools read that way.
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Run blocking file work off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| Err(ToolError(format!("tool worker failed: {e}"))))
}

/// The display name of a path argument: absolute once the session has moved.
pub(crate) fn display(ctx: &ToolContext, path: &Path, given: &str) -> String {
    if ctx.cwd_changed { path.display().to_string() } else { given.to_owned() }
}

pub(crate) async fn file_lock(ctx: &ToolContext) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    match &ctx.file_lock {
        Some(lock) => Some(lock.clone().lock_owned().await),
        None => None,
    }
}

/// An `OSError` as a tool error.
pub(crate) fn io_error(path: &Path) -> impl Fn(std::io::Error) -> ToolError + '_ {
    move |e| ToolError(format!("{e}: {}", py::repr_str(&path.display().to_string())))
}

pub(crate) fn home() -> Result<PathBuf, ToolError> {
    nx_base::paths::home().map_err(|e| ToolError(e.to_string()))
}

#[cfg(test)]
mod tests;
