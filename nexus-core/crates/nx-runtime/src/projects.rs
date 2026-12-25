//! Project-facing runtime operations ported from `runtime.py`'s projects section.
//!
//! Store mutations and their matching wire events stay together here so a project change is
//! never observable without its canonical post-mutation state.

use serde_json::Value;
use nx_store::{CoreError, Project};

use crate::Runtime;

impl Runtime {
    /// Open a project, optionally restoring an inactive project for an explicit user action.
    pub fn open_project(&self, path: &str, name: Option<&str>, restore: bool) -> Result<Project, CoreError> {
        self.check_removing_worktree(path)?;
        let (project, created) = self.store.project_for_path(path, name, false)?;
        if created {
            self.publish_project_event("project.created", self.project_json(&project))?;
            // Restored projects publish their existing sessions after the project is visible.
            for session in self.store.sessions(Some(&project.id), "all", None)? {
                self.publish_session_created(&session)?;
            }
            return Ok(project);
        }
        if restore && !project.hidden && project.status == "inactive" {
            let mut current = project;
            loop {
                match self.update_project(&current.id, None, Some("current"), Some(current.revision)) {
                    Ok(updated) => return Ok(updated),
                    Err(error) if self.is_revision_conflict(&error) => {
                        current = self.project(&current.id)?;
                        if current.hidden || current.status != "inactive" {
                            return Ok(current);
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(project)
    }

    /// Return a registered project, preserving the Python not-found wording.
    pub fn project(&self, project_id: &str) -> Result<Project, CoreError> {
        self.store.project(project_id)?
            .ok_or_else(|| self.not_found(format!("no project {project_id}")))
    }

    /// This project's MCP files are isolated from every other project's servers.
    pub fn project_mcp(&self, project: &Project) -> Result<Value, CoreError> {
        self.project_mcp_manager(project)
    }

    pub fn project_mcp_by_path(&self, project_path: Option<&str>) -> Result<Option<Value>, CoreError> {
        let Some(path) = project_path.filter(|path| !path.is_empty()) else { return Ok(None) };
        let resolved = self.resolve_path(path)?;
        let project = self.store.projects(false)?.into_iter().find(|p| p.path == resolved);
        project.as_ref().map(|p| self.project_mcp(p)).transpose()
    }

    /// MCP summaries deliberately refresh definitions but never start a server or expose secrets.
    pub fn project_mcp_summary(&self, project: &Project) -> Result<Value, CoreError> {
        self.project_mcp_summary_value(project)
    }

    pub fn project_mcp_row(&self, project: &Project, name: &str) -> Result<Option<Value>, CoreError> {
        self.project_mcp_row_value(project, name)
    }

    pub async fn restart_project_mcp(&self, project: &Project, name: &str) -> Result<Value, CoreError> {
        self.restart_project_mcp_value(project, name).await
    }

    pub fn update_project(
        &self,
        project_id: &str,
        name: Option<&str>,
        status: Option<&str>,
        expected_revision: Option<i64>,
    ) -> Result<Project, CoreError> {
        self.project(project_id)?;
        let Some(project) = self.store.update_project(project_id, name, status, expected_revision)? else {
            let latest = self.project(project_id)?;
            return Err(self.revision_conflict(
                format!("project {project_id} is at revision {}, not {:?}; read it again", latest.revision, expected_revision),
                latest.revision,
                project_id,
            ));
        };
        self.publish_project_event("project.updated", self.project_json(&project))?;
        Ok(project)
    }

    pub fn rename_project(
        &self,
        project_id: &str,
        name: &str,
        expected_revision: Option<i64>,
    ) -> Result<Project, CoreError> {
        self.update_project(project_id, Some(name), None, expected_revision)
    }

    pub fn move_project(
        &self,
        project_id: &str,
        before: Option<&str>,
        after: Option<&str>,
        use_before: bool,
    ) -> Result<Vec<Project>, CoreError> {
        self.project(project_id)?;
        let neighbour = before.or(after);
        let projects = self.store.reorder_project(project_id, neighbour, use_before)?;
        self.publish_project_event("project.reordered", serde_json::json!({"order": projects.iter().map(|p| &p.id).collect::<Vec<_>>()}))?;
        Ok(projects)
    }

    /// Unregistering leaves sessions and files intact, but refuses while work is pending.
    pub fn remove_project(&self, project_id: &str) -> Result<Vec<String>, CoreError> {
        self.remove_project_value(project_id)
    }

    pub async fn delete_project(&self, project_id: &str) -> Result<(), CoreError> {
        self.delete_project_value(project_id).await
    }
}
