//! External worker selection and discovery (`workers/registry.py`). No CLI is probed until its user-only
//! switch is on.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nx_types::{EventStream, Provider, ProviderError, Request};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::antigravity::ACP_TRANSPORT;
use crate::base::{WorkerError, child_env, invalid, probe};
use crate::labels::label;

pub const IDS: [&str; 2] = ["claude-code", "agy"];
pub const DISCLOSURE: &str = "The CLI runs its own tools, permissions, settings, MCP servers and plugins. Nexus tool \
    restrictions, permission rules and step limits do not apply. The CLI adds context Nexus cannot see; this is not \
    its full model context.";
const MODELS_TTL: Duration = Duration::from_secs(60);
/// `agy models` fetches over the network and takes about 6 s.
const MODELS_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// The `ProviderInfo` facts of one external worker; its dialect is `external-cli`, it has no quirks and it is
/// not verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub base_url: String,
    pub catalog_id: &'static str,
}

pub fn info(pid: &str) -> Option<WorkerInfo> {
    let id = IDS.into_iter().find(|&id| id == pid)?;
    Some(WorkerInfo {
        id,
        label: label(id)?,
        base_url: format!("{id}://"),
        catalog_id: if id == "claude-code" { "anthropic" } else { "" },
    })
}

pub fn external(model_ref: &str) -> bool {
    IDS.contains(&model_ref.split('/').next().unwrap_or(""))
}

pub fn child_ref(model_ref: &str) -> &str {
    model_ref
}

/// Why external workers cannot run on this machine at all, for the Settings rows; `None` where they can.
pub fn unavailable() -> Option<&'static str> {
    None
}

/// The installed CLI of one worker.
pub fn find_cli(pid: &str) -> Option<PathBuf> {
    let (variable, name) =
        if pid == "claude-code" { ("NEXUS10_CLAUDE_CLI", "claude") } else { ("NEXUS10_AGY_CLI", "agy") };
    if let Some(path) = std::env::var_os(variable).filter(|v| !v.is_empty()) {
        return Some(path.into());
    }
    nx_base::executables::find(name).or_else(|| {
        let home = nx_base::paths::expand_user("~");
        let mut places = vec![home.join(".local/bin").join(name)];
        if pid == "claude-code" {
            places.push(home.join(".claude/local/claude"));
        }
        places.extend([PathBuf::from("/usr/local/bin").join(name), PathBuf::from("/opt/homebrew/bin").join(name)]);
        places
            .into_iter()
            .find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
    })
}

pub fn facts(pid: &str) -> Value {
    let mut worker = json!({"provider": pid, "label": label(pid), "context_complete": false, "disclosure": DISCLOSURE,
        "status": "not_started", "usage": null,
        "not_applied": ["Nexus permission rules", "disabled tools", "step limits"],
        "settings": "CLI inherited", "mcp": "CLI inherited"});
    if pid == "agy" {
        // Every new Antigravity child uses ACP, including one that fails before its first prompt; a legacy row
        // created before ACP has no marker (or the legacy one) and keeps the neutral CLI label.
        worker["transport"] = ACP_TRANSPORT.into();
    }
    worker
}

/// The stand-in provider of an external worker session.
pub struct ExternalProvider {
    pub name: String,
}

impl Provider for ExternalProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn body(&self, request: &Request) -> Result<Value, ProviderError> {
        Ok(json!({"backend": "external-cli", "model": request.model, "context_complete": false,
            "disclosure": DISCLOSURE, "instructions_appended": request.instructions,
            "messages_observed": request.messages.len(), "tools": "CLI owned"}))
    }

    fn stream(&self, _request: Request) -> EventStream {
        Box::pin(futures::stream::iter([Err(ProviderError::new(
            "External workers can only run as a guarded sub agent session, never as a provider stream or one-shot",
        ))]))
    }
}

type Models = watch::Receiver<Option<Vec<String>>>;

#[derive(Default)]
struct State {
    models: HashMap<PathBuf, (Instant, Vec<String>)>,
    refreshing: HashMap<PathBuf, Models>,
}

type Enabled = Box<dyn Fn() -> bool + Send + Sync>;
type CliPath = Box<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// Which workers the user switched on, where their CLIs are, and the cached `agy models` list.
pub struct Registry {
    antigravity: Enabled,
    cli: CliPath,
    state: Mutex<State>,
}

impl Registry {
    /// `antigravity` reads the user setting `workers.antigravity`; `cli` is normally [`find_cli`].
    pub fn new(
        antigravity: impl Fn() -> bool + Send + Sync + 'static,
        cli: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self { antigravity: Box::new(antigravity), cli: Box::new(cli), state: Mutex::default() })
    }

    pub fn enabled(&self, pid: &str) -> bool {
        pid == "agy" && (self.antigravity)()
    }

    pub fn require(&self, pid: &str) -> Result<(), WorkerError> {
        if pid == "claude-code" {
            return Err(invalid(
                "PTY · Claude Code external workers are no longer available; existing history remains readable",
            ));
        }
        if !self.enabled(pid) {
            let name = label(pid).unwrap_or(pid);
            return Err(invalid(format!(
                "{name} is disabled; enable workers.antigravity = true in user Settings first"
            )));
        }
        Ok(())
    }

    pub fn cli_path(&self, pid: &str) -> Option<PathBuf> {
        (self.cli)(pid)
    }

    pub fn connected_ids(&self) -> Vec<&'static str> {
        IDS.into_iter().filter(|pid| self.enabled(pid) && self.cli_path(pid).is_some()).collect()
    }

    pub fn visible(&self) -> Vec<WorkerInfo> {
        IDS.into_iter().filter(|pid| self.enabled(pid)).filter_map(info).collect()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn refresh(self: &Arc<Self>, cli: PathBuf) -> Models {
        let mut state = self.state();
        // A closed channel without a value is a refresh that died with its runtime; start again.
        if let Some(running) = state.refreshing.get(&cli)
            && running.has_changed().is_ok()
        {
            return running.clone();
        }
        let (sender, receiver) = watch::channel(None);
        state.refreshing.insert(cli.clone(), receiver.clone());
        drop(state);
        let registry = Arc::clone(self);
        tokio::spawn(async move {
            let models = registry.fetch(&cli).await;
            registry.state().refreshing.remove(&cli);
            // No receiver means nobody waits for this background refresh.
            let _ = sender.send(Some(models));
        });
        receiver
    }

    async fn fetch(&self, cli: &std::path::Path) -> Vec<String> {
        let home = nx_base::paths::expand_user("~");
        let program = cli.to_string_lossy();
        let output = probe(&program, "models", &child_env(None), &home, MODELS_PROBE_TIMEOUT).await;
        let ids = match output {
            Ok(output) => Some(model_ids(&output)),
            Err(error) => {
                tracing::warn!("agy models failed: {error}");
                None
            }
        };
        let mut state = self.state();
        // Keep the last good list; a failed probe is not retried on every picker open.
        let ids = ids.unwrap_or_else(|| state.models.get(cli).map(|(_, ids)| ids.clone()).unwrap_or_default());
        state.models.insert(cli.to_path_buf(), (Instant::now(), ids.clone()));
        ids
    }

    /// The CLI's model ids. `agy models` takes seconds, so a stale list is returned at once and refreshed in the
    /// background; only the very first call (not warmed at startup) waits.
    pub async fn agy_models(self: &Arc<Self>) -> Result<Vec<String>, WorkerError> {
        self.require("agy")?;
        let Some(cli) = self.cli_path("agy") else { return Ok(Vec::new()) };
        let cached = self.state().models.get(&cli).cloned();
        if let Some((at, ids)) = cached {
            if at.elapsed() >= MODELS_TTL {
                self.refresh(cli);
            }
            return Ok(ids);
        }
        let mut running = self.refresh(cli);
        let models = running.wait_for(Option::is_some).await.ok().and_then(|v| v.clone());
        Ok(models.unwrap_or_default())
    }

    /// Start the first `agy models` probe now, when Antigravity external workers are on, so the picker never waits.
    pub fn warm_agy_models(self: &Arc<Self>) {
        if self.enabled("agy")
            && let Some(cli) = self.cli_path("agy")
        {
            self.refresh(cli);
        }
    }
}

/// The ids of `agy models` output, whose lines are `id<TAB>display name`.
fn model_ids(output: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for line in output.lines() {
        let first = line.split('\t').next().unwrap_or("").trim();
        let valid = first.len() <= 128
            && first.starts_with(|c: char| c.is_ascii_alphanumeric())
            && first.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b));
        if valid && !["Models", "models"].contains(&first) && !ids.iter().any(|id| id == first) {
            ids.push(first.to_owned());
        }
    }
    ids.truncate(200);
    ids
}
