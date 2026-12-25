//! Projects.

use std::path::{Path, PathBuf};

use nx_base::ids::new_id;
use nx_base::time::now;
use nx_types::Project;
use rusqlite::types::Value as Sql;
use rusqlite::{Row, params_from_iter};

use crate::db::{Db, lock};
use crate::error::{Error, Result};

/// `project.hidden` of a project the user removed from Nexus.
pub const REMOVED: i64 = 2;

/// `Path(path).expanduser().resolve()`: links resolved as far as the path exists.
pub(crate) fn resolve(path: &str) -> Result<PathBuf> {
    fn real(path: &Path) -> PathBuf {
        if let Ok(found) = path.canonicalize() {
            return found;
        }
        match (path.parent(), path.components().next_back()) {
            (Some(parent), Some(std::path::Component::ParentDir)) => {
                let mut out = real(parent);
                out.pop();
                out
            }
            (Some(parent), Some(last)) => real(parent).join(last),
            _ => path.to_path_buf(),
        }
    }
    Ok(real(&std::path::absolute(nx_base::paths::expand_user(path))?))
}

fn project_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get("id")?,
        path: row.get("path")?,
        name: row.get("name")?,
        created: row.get("created")?,
        updated: row.get("updated")?,
        revision: row.get("revision")?,
        hidden: row.get("hidden")?,
        position: row.get("position")?,
        status: row.get("status")?,
    })
}

impl Db {
    fn next_position(&self) -> Result<i64> {
        self.scalar("select coalesce(max(position), -1) + 1 from project where hidden = 0", [])
    }

    /// The project at `path`, created if missing. Returns `(project, created)`. An existing row is returned
    /// unchanged, including a project whose status is `inactive`.
    pub fn project_for_path(&self, path: &str, name: Option<&str>, hidden: bool) -> Result<(Project, bool)> {
        let resolved = resolve(path)?;
        let shown = resolved.to_string_lossy().into_owned();
        if !resolved.is_dir() {
            return Err(Error::value(format!("{shown} is not a directory")));
        }
        if let Some(found) = self.one("select * from project where path = ?", [&shown], project_row)? {
            if found.hidden == REMOVED {
                return Ok((self.restore_project(&found.id, name)?, true));
            }
            return Ok((found, false));
        }
        let at = now();
        let name = match name.filter(|n| !n.is_empty()) {
            Some(name) => name.to_owned(),
            None => resolved.file_name().map_or_else(|| shown.clone(), |n| n.to_string_lossy().into_owned()),
        };
        let project = Project {
            id: new_id("prj"),
            path: shown,
            name,
            created: at,
            updated: at,
            revision: 1,
            hidden: i64::from(hidden),
            position: self.next_position()?,
            status: "current".into(),
        };
        self.exec(
            "insert into project (id, path, name, created, updated, revision, hidden, position, status) values (?, ?, ?, ?, ?, 1, ?, ?, ?)",
            (&project.id, &project.path, &project.name, at, at, project.hidden, project.position, "current"),
        )?;
        Ok((project, true))
    }

    /// Register a removed project's path again: it returns at the end of the rail, current, with its sessions.
    fn restore_project(&self, project_id: &str, name: Option<&str>) -> Result<Project> {
        let position = self.next_position()?;
        self.transaction(|| {
            let name = name.filter(|n| !n.is_empty());
            let mut values = vec![Sql::from(position), Sql::from(now())];
            values.extend(name.map(|n| Sql::from(n.to_owned())));
            values.push(Sql::from(project_id.to_owned()));
            let set_name = if name.is_some() { ", name = ?" } else { "" };
            self.exec(
                &format!(
                    "update project set hidden = 0, status = 'current', position = ?, updated = ?, revision = revision + 1{set_name} where id = ?"
                ),
                params_from_iter(values),
            )?;
            self.exec("update session set kind = 'user' where project_id = ? and kind = 'detached'", [project_id])?;
            Ok(())
        })?;
        let ids: Vec<String> = self.rows("select id from session where project_id = ?", [project_id], |r| r.get(0))?;
        let mut hidden = lock(&self.shared.hidden);
        for id in ids {
            hidden.remove(&id);
        }
        drop(hidden);
        self.project(project_id)?.ok_or_else(|| Error::Key(format!("no project {project_id}")))
    }

    /// Take a project out of Nexus's lists without deleting anything: its sessions become kind `detached`.
    /// Returns the ids of the sessions that left the lists.
    pub fn unregister_project(&self, project_id: &str) -> Result<Vec<String>> {
        let ids = self.transaction(|| {
            let ids: Vec<String> = self.rows(
                "select id from session where project_id = ? and kind = 'user'",
                [project_id],
                |r| r.get(0),
            )?;
            let changed = self.exec(
                "update project set hidden = ?, updated = ?, revision = revision + 1 where id = ? and hidden = 0",
                (REMOVED, now(), project_id),
            )?;
            if changed == 0 {
                return Err(Error::value(format!("no project {project_id}")));
            }
            self.exec("update session set kind = 'detached' where project_id = ? and kind = 'user'", [project_id])?;
            Ok(ids)
        })?;
        lock(&self.shared.hidden).extend(ids.iter().cloned());
        Ok(ids)
    }

    /// The user's projects in their saved order; `hidden` also returns the Manager's own project.
    pub fn projects(&self, hidden: bool) -> Result<Vec<Project>> {
        let clause = if hidden { "" } else { " where hidden = 0" };
        self.rows(&format!("select * from project{clause} order by position, created, id"), [], project_row)
    }

    pub fn project(&self, project_id: &str) -> Result<Option<Project>> {
        self.one("select * from project where id = ?", [project_id], project_row)
    }

    pub fn update_project(
        &self,
        project_id: &str,
        name: Option<&str>,
        status: Option<&str>,
        expected_revision: Option<i64>,
    ) -> Result<Option<Project>> {
        if name.is_none() && status.is_none() {
            return self.project(project_id);
        }
        if status.is_some_and(|s| !matches!(s, "current" | "passive" | "inactive")) {
            return Err(Error::value("project status must be 'current', 'passive' or 'inactive'"));
        }
        let mut fields = Vec::new();
        let mut values: Vec<Sql> = Vec::new();
        for (field, value) in [("name = ?", name), ("status = ?", status)] {
            if let Some(value) = value {
                fields.push(field);
                values.push(value.to_owned().into());
            }
        }
        fields.extend(["updated = ?", "revision = revision + 1"]);
        values.push(now().into());
        values.push(project_id.to_owned().into());
        let mut sql = format!("update project set {} where id = ?", fields.join(", "));
        if let Some(revision) = expected_revision {
            sql.push_str(" and revision = ?");
            values.push(revision.into());
        }
        if self.exec(&sql, params_from_iter(values))? == 0 {
            return Ok(None);
        }
        self.project(project_id)
    }

    /// Move one visible project before or after another, or to an end. `use_before` says which key the caller
    /// supplied: `neighbour = None` then means the end, otherwise the start.
    pub fn reorder_project(&self, project_id: &str, neighbour: Option<&str>, use_before: bool) -> Result<Vec<Project>> {
        self.transaction(|| {
            let mut ids: Vec<String> =
                self.rows("select id from project where hidden = 0 order by position, created, id", [], |r| r.get(0))?;
            let missing = |id: &str| Error::value(format!("no project {id}"));
            if !ids.iter().any(|i| i == project_id) {
                return Err(missing(project_id));
            }
            if let Some(n) = neighbour.filter(|n| !ids.iter().any(|i| i == n)) {
                return Err(missing(n));
            }
            ids.retain(|i| i != project_id);
            let found = match neighbour {
                Some(n) => Some(ids.iter().position(|i| i == n).ok_or_else(|| missing(n))?),
                None => None,
            };
            let index = if use_before { found.unwrap_or(ids.len()) } else { found.map_or(0, |i| i + 1) };
            ids.insert(index, project_id.to_owned());
            for (position, id) in ids.iter().enumerate() {
                self.exec("update project set position = ? where id = ?", (position as i64, id))?;
            }
            Ok(())
        })?;
        self.projects(false)
    }

    pub fn delete_project(&self, project_id: &str) -> Result<bool> {
        Ok(self.exec("delete from project where id = ?", [project_id])? > 0)
    }
}
