//! Projects, their own MCP files, and project removal and deletion.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Value, json};

use nx_config::ConfigFile;
use nx_store::DELETE_BUDGET_MS;
use nx_types::{CoreError, Project};

use crate::Runtime;
use crate::common::{CoreResult, internal, project_json, resolved};

/// Content stamp for the MCP manager: it must notice every byte change.
fn config_stamp() -> String {
    ConfigFile::user()
        .ok()
        .and_then(|file| std::fs::read(file.path).ok())
        .map_or_else(String::new, |raw| raw.iter().map(|b| format!("{b:02x}")).collect())
}

impl Runtime {
    /// The process-wide MCP manager, built on first use.
    pub fn mcp_manager(&self) -> Arc<nx_mcp::McpManager> {
        self.mcp_manager
            .get_or_init(|| {
                let bus = self.bus.clone();
                nx_mcp::McpManager::new(
                    Arc::new(move |kind: &str, data: Value| {
                        if let Err(error) = nx_types::EventSink::publish(&bus, kind, data, Default::default()) {
                            tracing::warn!("publishing {kind}: {error:?}");
                        }
                    }),
                    Box::new(|| {
                        let servers = ConfigFile::user().and_then(|file| file.mcp_servers());
                        Value::Object(servers.unwrap_or_default())
                    }),
                    Box::new(config_stamp),
                )
            })
            .clone()
    }

    /// Open a project, creating it if new. `restore` reopens an inactive one for an explicit user action.
    pub fn open_project(&self, path: &str, name: Option<&str>, restore: bool) -> CoreResult<Project> {
        self.check_removing_worktree(&nx_base::paths::expand_user(path))?;
        let (mut project, created) = self.write_db(|db| db.project_for_path(path, name, false))?;
        if created {
            self.emit("project.created", project_json(&project), None)?;
            // A restored project brings its sessions back; a new one has none.
            for session in self.read_db(|db| db.sessions(Some(&project.id), "include", Some("user")))? {
                self.emit("session.created", self.session_json(&session)?, Some(&session.id))?;
            }
            return Ok(project);
        }
        if restore && project.hidden == 0 && project.status == "inactive" {
            // Only an explicit open (`POST /api/project`) reopens an inactive project; an incidental
            // `?directory=` lookup leaves it inactive. Compare-and-set so a concurrent remove or status change
            // is not undone; update_project bumps the revision and publishes project.updated.
            loop {
                match self.update_project(&project.id, None, Some("current"), Some(project.revision)) {
                    Err(CoreError::Conflict { code, .. }) if code.as_deref() == Some("revision_conflict") => {
                        project = self.project(&project.id)?;
                        if project.hidden != 0 || project.status != "inactive" {
                            return Ok(project);
                        }
                    }
                    result => return result,
                }
            }
        }
        Ok(project)
    }

    pub fn project(&self, project_id: &str) -> CoreResult<Project> {
        self.read_db(|db| db.project(project_id))?
            .ok_or_else(|| CoreError::NotFound(format!("no project {project_id}")))
    }

    /// This project's own MCP files; its servers never appear in another project.
    pub fn project_mcp(&self, project: &Project) -> Arc<nx_mcp::ProjectMcp> {
        let path = resolved(&project.path);
        if let Some(manager) = self.state().project_mcps.get(&project.id)
            && manager.project_path == path
        {
            return manager.clone();
        }
        let bus = self.bus.clone();
        let global = self.mcp_manager();
        let manager = nx_mcp::ProjectMcp::new(
            &project.id,
            &project.path,
            Arc::new(move |kind: &str, data: Value| {
                if let Err(error) = nx_types::EventSink::publish(&bus, kind, data, Default::default()) {
                    tracing::warn!("publishing {kind}: {error:?}");
                }
            }),
            // Only enabled globals reserve a name. A disabled entry cannot shadow a project server; enabling it
            // later makes the project entry invalid on its next read.
            Some(Box::new(move || global.names(true).into_iter().collect())),
        );
        self.state().project_mcps.insert(project.id.clone(), manager.clone());
        manager
    }

    pub fn project_mcp_by_path(&self, project_path: Option<&str>) -> CoreResult<Option<Arc<nx_mcp::ProjectMcp>>> {
        let Some(path) = project_path.filter(|p| !p.is_empty()) else {
            return Ok(None);
        };
        let path = resolved(nx_base::paths::expand_user(path));
        let projects = self.read_db(|db| db.projects(false))?;
        Ok(projects.iter().find(|p| p.path == path).map(|p| self.project_mcp(p)))
    }

    /// This project's MCP files' state: no secret values, and it never starts a server.
    pub fn project_mcp_summary(&self, project: &Project) -> Value {
        let manager = self.project_mcp(project);
        let definition = manager.refresh();
        json!({"project_id": project.id, "file": definition.file, "exists": definition.exists,
               "revision": definition.revision, "error": definition.error, "warnings": definition.warnings,
               "servers": manager.status(),
               "files": definition.files.iter().map(|f| f.summary()).collect::<Vec<_>>(),
               "duplicates": definition.duplicates.iter().map(|d| d.summary()).collect::<Vec<_>>()})
    }

    pub fn project_mcp_row(&self, project: &Project, name: &str) -> Option<Value> {
        self.project_mcp(project).row(name)
    }

    pub async fn restart_project_mcp(&self, project: &Project, name: &str) -> CoreResult<Value> {
        let manager = self.project_mcp(project);
        manager.refresh();
        let row = manager.restart(name).await.map_err(|error| CoreError::NotFound(error.0))?;
        manager.emit("mcp.changed", json!({"file": manager.definition().file}));
        Ok(row)
    }

    pub fn update_project(
        &self,
        project_id: &str,
        name: Option<&str>,
        status: Option<&str>,
        expected_revision: Option<i64>,
    ) -> CoreResult<Project> {
        self.project(project_id)?;
        let updated = self.write_db(|db| db.update_project(project_id, name, status, expected_revision))?;
        let Some(project) = updated else {
            let latest = self.project(project_id)?;
            let expected = expected_revision.map_or_else(|| "None".to_owned(), |r| r.to_string());
            return Err(CoreError::revision_conflict(
                format!("project {project_id} is at revision {}, not {expected}; read it again", latest.revision),
                latest.revision,
                project_id,
            ));
        };
        self.emit("project.updated", project_json(&project), None)?;
        Ok(project)
    }

    pub fn rename_project(&self, project_id: &str, name: &str, expected_revision: Option<i64>) -> CoreResult<Project> {
        self.update_project(project_id, Some(name), None, expected_revision)
    }

    pub fn move_project(
        &self,
        project_id: &str,
        before: Option<&str>,
        after: Option<&str>,
        use_before: bool,
    ) -> CoreResult<Vec<Project>> {
        self.project(project_id)?;
        let neighbour = if use_before { before } else { after };
        let projects = self.write_db(|db| db.reorder_project(project_id, neighbour, use_before))?;
        let order: Vec<&str> = projects.iter().map(|p| p.id.as_str()).collect();
        self.emit("project.reordered", json!({"order": order}), None)?;
        Ok(projects)
    }

    /// Unregister a project from Nexus, keeping its sessions and every file.
    ///
    /// Refuses while any of its sessions is running, waiting for the user, holding pending input or running a
    /// background job. The sessions stay stored but leave every list (kind `detached`); opening the same path
    /// again restores the project and them. Clients get `session.deleted` tombstones and `project.deleted` with
    /// `removed: true`.
    pub fn remove_project(&self, project_id: &str) -> CoreResult<Vec<String>> {
        self.project(project_id)?;
        let sessions = self.read_db(|db| db.sessions(Some(project_id), "include", None))?;
        let ids: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        let mut busy = self.active_sessions();
        busy.extend(self.jobs.list(None).iter().filter(|j| j.finished().is_none()).map(|j| j.session_id.clone()));
        busy.extend(self.input_sessions()?);
        if busy.iter().any(|id| ids.contains(id.as_str())) {
            return Err(CoreError::conflict(
                "project has a running session or pending work; interrupt it first, then remove the project",
            ));
        }
        if self.kernels.list().iter().any(|k| k.busy() && ids.contains(k.created_by.as_str())) {
            return Err(CoreError::conflict("project has a busy kernel; wait for its cell to finish"));
        }
        let detached = self.write_db(|db| db.unregister_project(project_id))?;
        let gone: Vec<_> = sessions.into_iter().filter(|s| detached.contains(&s.id)).collect();
        self.publish_tombstones(&gone, None)?;
        let manager = self.state().project_mcps.remove(project_id);
        if let Some(manager) = manager
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move { manager.close().await });
        }
        self.emit("project.deleted", json!({"id": project_id, "removed": true}), None)?;
        Ok(detached)
    }

    /// Delete the heavy rows of `ids` in bounded writer jobs; the caller runs the last delete.
    pub(crate) async fn delete_rows_batched(&self, ids: &HashSet<String>) -> CoreResult<()> {
        let mut keys: Vec<String> = ids.iter().cloned().collect();
        keys.sort();
        loop {
            let batch = keys.clone();
            if !self.store.w(move |db| db.delete_session_rows(&batch, DELETE_BUDGET_MS)).await? {
                return Ok(());
            }
        }
    }

    pub async fn delete_project(&self, project_id: &str) -> CoreResult<()> {
        if self.state().closing_projects.contains(project_id) {
            return Err(CoreError::conflict("project is being deleted"));
        }
        let id = project_id.to_owned();
        let sessions = self.store.r(move |db| db.sessions(Some(&id), "include", None)).await?;
        for session in &sessions {
            if !self.inputs.list(Some(&session.id), None)?.is_empty() {
                return Err(CoreError::conflict("project has pending inputs; remove them before deleting it"));
            }
        }
        let closing: HashSet<String> = sessions.iter().map(|s| s.id.clone()).collect();
        {
            let mut state = self.state();
            if !state.closing_projects.insert(project_id.to_owned()) {
                return Err(CoreError::conflict("project is being deleted"));
            }
            state.closing_sessions.extend(closing.iter().cloned());
        }
        // A task, so the delete runs to the end and releases its closing sets even if the caller is cancelled.
        let runtime = self.shared();
        let project_id = project_id.to_owned();
        tokio::spawn(async move {
            let mut closing = closing;
            let result = runtime.delete_project_work(&project_id, &sessions, &mut closing).await;
            let mut state = runtime.state();
            state.closing_sessions.retain(|id| !closing.contains(id));
            state.closing_projects.remove(&project_id);
            result
        })
        .await
        .map_err(internal)?
    }

    async fn delete_project_work(
        &self,
        project_id: &str,
        sessions: &[nx_types::Session],
        closing: &mut HashSet<String>,
    ) -> CoreResult<()> {
        for session in sessions {
            self.interrupt(&session.id, Some("the session's project was deleted")).await?;
        }
        let ids: HashSet<String> = sessions.iter().map(|s| s.id.clone()).collect();
        self.close_questions(Some(&ids), "the session's project was deleted");
        {
            let mut state = self.state();
            state.pending_directories.retain(|sid, _| !ids.contains(sid));
        }
        self.jobs.cancel_for(&ids, false).await;
        // Anything created while awaiting is deleted too (new sessions in this project are refused now).
        let id = project_id.to_owned();
        let now = self.store.r(move |db| db.sessions(Some(&id), "include", None)).await?;
        let found: Vec<String> = now.iter().map(|s| s.id.clone()).filter(|id| !closing.contains(id)).collect();
        if !found.is_empty() {
            closing.extend(found.iter().cloned());
            self.state().closing_sessions.extend(found);
        }
        for session in &now {
            if !self.inputs.list(Some(&session.id), None)?.is_empty() {
                return Err(CoreError::conflict("project has pending inputs; remove them before deleting it"));
            }
        }
        self.delete_rows_batched(&now.iter().map(|s| s.id.clone()).collect()).await?;
        let id = project_id.to_owned();
        if !self.store.w(move |db| db.delete_project(&id)).await? {
            return Err(CoreError::NotFound(format!("no project {project_id}")));
        }
        self.publish_tombstones(&now, None)?;
        let manager = self.state().project_mcps.remove(project_id);
        if let Some(manager) = manager {
            manager.close().await;
        }
        self.emit("project.deleted", json!({"id": project_id}), None)?;
        Ok(())
    }
}
