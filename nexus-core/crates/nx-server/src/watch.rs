//! `server.watch_config`: announce agent, extension, skill, MCP and settings files changed outside Core.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use nx_types::EventSink;
use serde_json::{Value, json};

use crate::app::App;

const EVERY: Duration = Duration::from_secs(2);

#[derive(PartialEq)]
struct Stamps {
    agents: Option<String>,
    extensions: String,
    skills: String,
    mcp: String,
}

/// Blocking: reads the settings and fingerprints the definition files of every registered project.
fn stamps(paths: &[String]) -> Stamps {
    let scopes: Vec<Option<String>> = std::iter::once(None).chain(paths.iter().cloned().map(Some)).collect();
    let file = nx_config::ConfigFile::user().ok();
    let mcp = file.as_ref().map(|file| (file.mcp_servers().ok(), file.mcp_modes().ok()));
    Stamps {
        agents: nx_config::agents::fingerprint(paths).ok(),
        extensions: nx_tools::extensions::fingerprint(paths),
        skills: nx_tools::skills::fingerprint(&scopes),
        mcp: serde_json::to_string(&mcp).unwrap_or_default(),
    }
}

fn publish(app: &App, kind: &str, data: Value) {
    if let Err(error) = app.runtime.bus.publish(kind, data, Default::default()) {
        tracing::warn!("publishing {kind} failed: {}", error.message());
    }
}

async fn look(app: &App) -> Option<(Vec<String>, Stamps)> {
    let projects = app.runtime.store.r(|db| db.projects(false)).await.ok()?;
    let paths: Vec<String> = projects.into_iter().map(|project| project.path).collect();
    tokio::task::spawn_blocking(move || {
        let stamps = stamps(&paths);
        (paths, stamps)
    })
    .await
    .ok()
}

fn publish_extension_problems(app: &App, paths: &[String]) {
    let reserved = nx_runtime::registry::builtin_names();
    let mut seen = HashSet::new();
    let scopes = std::iter::once(None).chain(paths.iter().map(Some));
    for path in scopes {
        for problem in nx_tools::extensions::discover(path.map(String::as_str), &reserved).problems {
            let problem = json!(problem);
            if seen.insert(problem["path"].to_string()) {
                publish(app, "extension.failed", problem);
            }
        }
    }
}

pub fn start(app: &Arc<App>) {
    let app = app.clone();
    app.owned.clone().spawn(async move {
        let enabled = crate::pwa_enabled();
        let watch = async {
            let mut before = look(&app).await.map(|(_, stamps)| stamps);
            app.pwa.apply(enabled).await;
            loop {
                tokio::time::sleep(EVERY).await;
                let Some((paths, now)) = look(&app).await else { continue };
                let Some(last) = before.replace(now) else { continue };
                let Some(now) = before.as_ref() else { continue };
                if now.agents != last.agents {
                    publish(&app, "agents.changed", json!({}));
                }
                if now.extensions != last.extensions {
                    publish(&app, "extensions.changed", json!({}));
                    publish_extension_problems(&app, &paths);
                }
                if now.skills != last.skills {
                    publish(&app, "skills.changed", json!({}));
                }
                if now.mcp != last.mcp {
                    publish(&app, "mcp.changed", json!({}));
                }
                let _guard = app.config_lock.lock().await;
                let revision = nx_config::ConfigFile::user()
                    .ok()
                    .and_then(|file| file.read().ok())
                    .and_then(|data| data["revision"].as_str().map(str::to_owned));
                let changed = {
                    let mut seen = app.config_revision.lock().unwrap_or_else(|e| e.into_inner());
                    if revision.is_some() && *seen != revision {
                        *seen = revision.clone();
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    publish(&app, "config.changed", json!({"revision": revision}));
                    app.pwa.apply(crate::pwa_enabled()).await;
                }
            }
        };
        tokio::select! {
            () = watch => {}
            () = app.shutdown.cancelled() => {}
        }
    });
}
