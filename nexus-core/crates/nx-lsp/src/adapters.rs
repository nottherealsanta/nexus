//! What the manager needs from the rest of Core: the user's config file and file-watch leases.

use std::path::Path;
use std::sync::{Arc, Weak};

use nx_config::ConfigFile;
use nx_files::file_watch::FileWatches;
use serde_json::{Map, Value};

use crate::{LspConfig, LspManager, ManagerOptions, Watches};

/// Only the user's own file names servers: a project's config is never read.
impl LspConfig for ConfigFile {
    fn lsp_values(&self) -> Result<Value, String> {
        self.read().map(|state| state["values"]["lsp"].clone()).map_err(|e| e.to_string())
    }

    fn lsp_servers(&self) -> Map<String, Value> {
        ConfigFile::lsp_servers(self).unwrap_or_else(|error| {
            tracing::warn!("could not read [lsp.servers]: {error}");
            Map::new()
        })
    }
}

struct Leases(Arc<FileWatches>);

impl Watches for Leases {
    fn renew(&self, project: &str, root: &Path, client: &str, release: bool) -> Result<(), String> {
        self.0.renew(project, root, client, release).map(drop).map_err(|e| e.to_string())
    }

    fn close(&self) {
        // The manager has released each lease by now, which stopped its watcher; this drops the rest.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let watches = self.0.clone();
            runtime.spawn(async move { watches.close().await });
        }
    }
}

/// Leases on watches somebody else owns; hand their publications to [`LspManager::watch_published`].
pub fn shared_watches(watches: Arc<FileWatches>) -> Arc<dyn Watches> {
    Arc::new(Leases(watches))
}

/// A manager with its own file watches, whose events come back to it. `options.watches` is replaced.
pub fn manager_with_watches(mut options: ManagerOptions) -> Arc<LspManager> {
    Arc::new_cyclic(|manager: &Weak<LspManager>| {
        let manager = manager.clone();
        let watches = FileWatches::new(Arc::new(move |kind: &str, data: Value| {
            if let Some(manager) = manager.upgrade() {
                manager.watch_published(kind, &data);
            }
        }));
        options.watches = Some(shared_watches(Arc::new(watches)));
        options.owns_watches = true;
        LspManager::new(options)
    })
}
