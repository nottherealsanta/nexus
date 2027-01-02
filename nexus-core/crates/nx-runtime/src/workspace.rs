//! Directory moves, worktrees and the composer's `!` shell.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;

use nx_files::workspace as workspace_control;
use nx_files::{worktree_merge, worktrees};
use nx_store::SessionUpdate;
use nx_types::{CoreError, EventSink, Part, Publish, Session, snapshot as snapshots};

use crate::Runtime;
use crate::common::{CoreResult, internal, invalid, now, resolve, resolved};

const DIRECTORY_NOTICE: &str = "[Nexus notice: session directory changed]";

fn tool_error(error: impl std::fmt::Display) -> CoreError {
    CoreError::Tool(error.to_string())
}

fn git_keys(record: &Value) -> Value {
    json!({"path": record["path"], "status": record["status"], "bytes": record["bytes"], "sha256": record["sha256"]})
}

/// Removes a worktree from the being-deleted set on every exit.
struct Removing<'a>(&'a Runtime, PathBuf);

impl<'a> Removing<'a> {
    fn new(runtime: &'a Runtime, root: PathBuf) -> Self {
        runtime.state().removing_worktrees.insert(root.clone());
        Self(runtime, root)
    }
}

impl Drop for Removing<'_> {
    fn drop(&mut self) {
        self.0.state().removing_worktrees.remove(&self.1);
    }
}

impl Runtime {
    async fn publish_async(&self, kind: &str, data: Value, session_id: Option<&str>) -> CoreResult<()> {
        let to = Publish { session_id: session_id.map(str::to_owned), ..Publish::default() };
        EventSink::apublish(&self.bus, kind, data, to).await.map(drop)
    }

    /// Refuse a move into a worktree while Core is deleting it.
    pub(crate) fn check_removing_worktree(&self, directory: &Path) -> CoreResult<()> {
        let target = resolve(directory);
        if self.state().removing_worktrees.iter().any(|root| target.starts_with(root)) {
            return Err(invalid(format!(
                "{} is inside a worktree being deleted; wait for deletion to finish",
                target.display()
            )));
        }
        Ok(())
    }

    /// Resolve and validate a directory for this base: existing, and not being removed.
    pub(crate) fn resolve_session_directory(&self, directory: &Value, base: &str) -> CoreResult<PathBuf> {
        let Some(directory) = directory.as_str().filter(|d| !d.trim().is_empty()) else {
            return Err(invalid("directory must be a non-empty string"));
        };
        let target = workspace_control::resolve_directory(directory, base).map_err(invalid)?;
        self.check_removing_worktree(&target)?;
        if !target.is_dir() {
            return Err(invalid(format!("{} is not an existing directory", target.display())));
        }
        Ok(target)
    }

    fn move_instructions(&self, session: &Session, record: &Value) -> CoreResult<String> {
        let full = snapshots::instruction_section(record);
        if record["status"] != "loaded" || self.read_db(|db| db.compaction(&session.id))?.is_some() {
            return Ok(full);
        }
        let snapshot = self.snapshot_for(session)?;
        let initial = &snapshot["instruction_file"];
        let path = record["path"].as_str().unwrap_or_default();
        if initial["content"] == record["content"]
            && initial["sha256"] == record["sha256"]
            && snapshot["system_prompt"].as_str().unwrap_or_default().contains(&snapshots::instruction_section(initial))
        {
            return Ok(format!(
                "{path} is unchanged and already in context (delivered at session start: {}).",
                initial["path"].as_str().unwrap_or_default()
            ));
        }
        // A move record alone isn't evidence of delivery: check the actual saved notice too.
        let paths: HashSet<&str> = snapshot["directory_changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["instructions"]["sha256"] == record["sha256"])
            .filter_map(|item| item["instructions"]["path"].as_str())
            .collect();
        if paths.is_empty() {
            return Ok(full);
        }
        let sections: Vec<(&str, String)> = paths
            .into_iter()
            .map(|at| {
                let mut moved = record.clone();
                moved["path"] = at.into();
                (at, snapshots::instruction_section(&moved))
            })
            .collect();
        for stored in self.read_db(|db| db.messages(&session.id))?.iter().rev() {
            for part in &stored.message.parts {
                let text = match part {
                    Part::ToolResult(result) => result.output.as_str(),
                    Part::Text(text) => text.text.as_str(),
                    _ => "",
                };
                if !text.starts_with(DIRECTORY_NOTICE) {
                    continue;
                }
                if let Some((at, _)) = sections.iter().find(|(_, section)| text.ends_with(section.as_str())) {
                    return Ok(format!("{path} is unchanged and already in context (delivered at {at})."));
                }
            }
        }
        Ok(full)
    }

    async fn describe_directory_change(
        &self,
        session: &Session,
        directory: &Value,
        source: &str,
    ) -> CoreResult<Option<Value>> {
        let target = self.resolve_session_directory(directory, &session.directory)?;
        let previous = resolved(&session.directory);
        let current = target.to_string_lossy().into_owned();
        if current == previous {
            return Ok(None);
        }
        let git = worktrees::git_state(&target).await;
        let record = snapshots::read_instruction_file(&target);
        let section = self.move_instructions(session, &record)?;
        let notice = workspace_control::directory_notice(&previous, &current, git.as_ref(), &section, source);
        let field = |key: &str| git.as_ref().map_or(Value::Null, |g| g[key].clone());
        Ok(Some(json!({
            "from": previous, "to": current, "branch": field("branch"), "repository": field("repository"),
            "worktree": field("worktree"), "instruction_file": record, "notice": notice, "source": source,
        })))
    }

    /// Validate a move, then apply it now or at the next tool boundary.
    ///
    /// A running tool call keeps the directory it started with. The next refresh boundary applies a queued move,
    /// so later direct and nested calls resolve from the new directory.
    pub async fn change_directory(&self, session_id: &str, directory: &Value, source: &str) -> CoreResult<Value> {
        if !matches!(source, "tool" | "api") {
            return Err(invalid("source must be 'tool' or 'api'"));
        }
        let session = self.session(session_id)?;
        if session.kind == "chat" {
            return Err(CoreError::conflict("A WhatsApp chat session keeps its fixed directory"));
        }
        if self.worker_ref(&session)?.is_some() {
            return Err(CoreError::conflict(
                "External workers cannot change directory; start a new sub agent in the target directory",
            ));
        }
        let Some(mut change) = self.describe_directory_change(&session, directory, source).await? else {
            return Ok(json!({"status": "unchanged", "directory": session.directory,
                "notice": format!("This session already works in {}; no change was made.", session.directory)}));
        };
        self.check_removing_worktree(Path::new(change["to"].as_str().unwrap_or_default()))?;
        // Validation awaited Git: another move may have landed in the meantime.
        change["from"] = self.session(session_id)?.directory.into();
        let summary = |status: &str| {
            json!({"status": status, "from": change["from"], "to": change["to"], "branch": change["branch"],
                   "notice": change["notice"]})
        };
        let (pending, applied) = (summary("pending"), summary("applied"));
        let queued = {
            let mut state = self.state();
            if state.turns.contains_key(session_id) {
                if state.pending_directories.contains_key(session_id) {
                    return Err(CoreError::conflict("a directory change is already pending for this session"));
                }
                state.pending_directories.insert(session_id.to_owned(), change.clone());
                true
            } else {
                false
            }
        };
        if queued {
            if source == "api" {
                // Make the pending state visible immediately.
                self.emit("session.updated", self.session_json(&self.session(session_id)?)?, Some(session_id))?;
            }
            return Ok(pending);
        }
        self.apply_directory_change(session_id, change)?;
        Ok(applied)
    }

    pub(crate) fn apply_pending_directory(&self, session_id: &str) -> CoreResult<()> {
        let change = self.state().pending_directories.remove(session_id);
        match change {
            Some(change) if self.read_db(|db| db.session(session_id))?.is_some() => {
                self.apply_directory_change(session_id, change)
            }
            _ => Ok(()),
        }
    }

    /// Persist one validated move and publish its control event.
    ///
    /// The frozen prompt's directory and instruction file stay as they were; the destination's instruction file
    /// is recorded as the current one and, for a client-driven move, announced as forward context.
    fn apply_directory_change(&self, session_id: &str, mut change: Value) -> CoreResult<()> {
        let Some(session) = self.read_db(|db| db.session(session_id))? else {
            return Ok(());
        };
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let (to, from, source) = (text(&change["to"]), text(&change["from"]), text(&change["source"]));
        if !Path::new(&to).is_dir() {
            // The destination vanished while a running call delayed the move.
            self.forward_notice(
                session_id,
                &format!(
                    "[Nexus notice: directory change not applied]\nThe destination {to} no longer exists; the \
                     session remains in {from}."
                ),
            )?;
            self.emit("session.updated", self.session_json(&self.session(session_id)?)?, Some(session_id))?;
            return Ok(());
        }
        self.check_removing_worktree(Path::new(&to))?;
        let original = text(&change["notice"]);
        change["from"] = session.directory.clone().into();
        let record = snapshots::read_instruction_file(Path::new(&to));
        let git = change["repository"].as_str().is_some_and(|r| !r.is_empty()).then(
            || json!({"branch": change["branch"], "repository": change["repository"], "worktree": change["worktree"]}),
        );
        let section = self.move_instructions(&session, &record)?;
        let notice = workspace_control::directory_notice(&session.directory, &to, git.as_ref(), &section, &source);
        // Before the move, so an old session freezes the old directory.
        let mut snapshot = self.snapshot_for(&session)?;
        let previous = session.directory.clone();
        let update = SessionUpdate { directory: Some(to.clone()), ..Default::default() };
        self.write_db(|db| db.update_session(session_id, update))?;
        let session = self.session(session_id)?;
        if snapshot["workspace"].as_object().is_none_or(Map::is_empty) {
            snapshot["workspace"] = json!({"entry": false, "activated": false});
        }
        snapshot["current_instruction_file"] = record.clone();
        let mut changes = snapshot["directory_changes"].as_array().cloned().unwrap_or_default();
        changes.push(json!({"from": previous, "to": to, "at": now(), "source": source,
                            "instructions": git_keys(&record)}));
        let skip = changes.len().saturating_sub(20);
        snapshot["directory_changes"] = changes.split_off(skip).into();
        if let Some(request) = snapshot.get("start_in_worktree").filter(|r| !r.is_null())
            && request["entered"].is_null()
            && let Some(worktree) = change["worktree"].as_str().filter(|w| !w.is_empty())
            && resolved(worktree) != resolved(request["checkout"].as_str().unwrap_or_default())
        {
            snapshot["start_in_worktree"]["entered"] = json!({"path": to, "branch": change["branch"]});
        }
        self.write_db(|db| db.set_snapshot(session_id, &snapshot))?;
        self.emit(
            "session.directory_changed",
            json!({"from": previous, "to": to, "branch": change["branch"], "repository": change["repository"],
                   "worktree": change["worktree"], "source": source, "project_id": session.project_id,
                   "frozen_directory": snapshot["directory"], "instructions": git_keys(&record)}),
            Some(session_id),
        )?;
        let worktree = change["worktree"].as_str().filter(|w| !w.is_empty());
        let repository = change["repository"].as_str().filter(|r| !r.is_empty());
        let branch = change["branch"].as_str().filter(|b| !b.is_empty());
        let (ticket_worktree, ticket_branch) = match (worktree, repository) {
            (Some(worktree), Some(repository)) if resolved(worktree) != resolved(repository) => {
                (Some(resolved(worktree)), branch.map(str::to_owned))
            }
            _ => (None, None),
        };
        if let Some(services) = self.services()
            && let Err(error) =
                services.ticket_directory(session_id, ticket_worktree.as_deref(), ticket_branch.as_deref())
        {
            tracing::warn!("ticket directory facts for {session_id}: {error:?}");
        }
        if source == "api" || notice != original {
            self.forward_notice(session_id, &notice)?;
        } else if !self.has_turn(session_id) {
            // A tool move applied at turn teardown may have no saved result.
            let announced = self.read_db(|db| db.messages(session_id))?.iter().any(|stored| {
                stored.message.parts.iter().any(|p| matches!(p, Part::ToolResult(r) if r.output == notice))
            });
            if !announced {
                self.forward_notice(session_id, &notice)?;
            }
        }
        self.emit("session.updated", self.session_json(&self.session(session_id)?)?, Some(session_id))?;
        Ok(())
    }

    // -- worktrees -----------------------------------------------------------

    /// Tell clients to read the listing again after a background status refresh changed it.
    fn worktree_notify(&self, project_id: &str) -> worktrees::Notify {
        let weak = self.weak();
        let id = project_id.to_owned();
        let announce = id.clone();
        let callback = Arc::new(move || {
            let Some(runtime) = weak.upgrade() else { return };
            let result = runtime.project(&announce).and_then(|project| {
                let data = json!({"project_id": announce, "worktree": project.path, "workspace": project.path,
                                  "source": worktrees::STATUS_SOURCE});
                runtime.emit("git.changed", data, None)
            });
            if let Err(error) = result {
                tracing::warn!("worktree status announcement: {error:?}");
            }
        });
        (id, callback)
    }

    pub async fn list_worktrees(&self, session_id: &str, fresh: bool) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        let notify = self.worktree_notify(&session.project_id);
        let mut data =
            worktrees::listing(Path::new(&session.directory), Some(&notify), fresh).await.map_err(tool_error)?;
        data["session_directory"] = session.directory.into();
        self.publish_async("worktree.listed", data.clone(), Some(session_id)).await?;
        Ok(data)
    }

    /// Worktrees of a project's own checkout, for a client with no session yet.
    pub async fn list_project_worktrees(&self, project_id: &str) -> CoreResult<Value> {
        let project = self.project(project_id)?;
        let notify = self.worktree_notify(&project.id);
        let mut data = worktrees::listing(Path::new(&project.path), Some(&notify), false).await.map_err(tool_error)?;
        data["project_directory"] = project.path.into();
        Ok(data)
    }

    /// Snapshot sessions and active work associated with a checkout.
    pub fn git_live_sessions(&self, root: &Path) -> CoreResult<Value> {
        let sessions = self.read_db(|db| db.sessions(None, "exclude", Some("user")))?;
        let under = |directory: &str| resolve(directory).starts_with(root);
        let mut included: HashSet<String> =
            sessions.iter().filter(|s| under(&s.directory)).map(|s| s.id.clone()).collect();
        // A child belongs to the warning even when its directory was changed.
        loop {
            let before = included.len();
            let found: Vec<String> = sessions
                .iter()
                .filter(|s| s.parent_id.as_ref().is_some_and(|p| included.contains(p)))
                .map(|s| s.id.clone())
                .collect();
            included.extend(found);
            if included.len() == before {
                break;
            }
        }
        let mut working = self.active_sessions();
        let jobs: Vec<_> = self.jobs.list(None).into_iter().filter(|j| j.finished().is_none()).collect();
        included.extend(
            jobs.iter()
                .filter(|j| sessions.iter().any(|s| s.id == j.session_id) && under(&j.directory))
                .map(|j| j.session_id.clone()),
        );
        working.extend(jobs.iter().filter(|j| included.contains(&j.session_id)).map(|j| j.session_id.clone()));
        let mut ids: Vec<&String> = included.iter().collect();
        ids.sort();
        let (mut active, mut idle) = (Vec::new(), Vec::new());
        for id in ids {
            let Some(session) = sessions.iter().find(|s| s.id == *id) else { continue };
            let info = json!({"id": session.id, "title": session.title, "directory": session.directory});
            if working.contains(id) { &mut active } else { &mut idle }.push(info);
        }
        Ok(json!({"worktree": root.to_string_lossy(), "working": active, "idle": idle}))
    }

    /// Create or reuse a worktree; never changes the session directory.
    pub async fn create_worktree(
        &self,
        session_id: &str,
        path: &Value,
        branch: &Value,
        base: &Value,
    ) -> CoreResult<Value> {
        let Some(path) = path.as_str().filter(|p| !p.trim().is_empty()) else {
            return Err(tool_error("path must be a non-empty string"));
        };
        for (name, value) in [("branch", branch), ("base", base)] {
            if !value.is_null() && !value.is_string() {
                return Err(tool_error(format!("{name} must be a string")));
            }
        }
        let _lock = self.worktree_lock.lock().await; // a create and a delete cannot interleave
        let session = self.session(session_id)?;
        let mut data = worktrees::create(Path::new(&session.directory), path, branch.as_str(), base.as_str())
            .await
            .map_err(tool_error)?;
        data["session_directory"] = session.directory.into();
        self.publish_async("worktree.created", data.clone(), Some(session_id)).await?;
        Ok(data)
    }

    /// Why Nexus itself must not remove this worktree (an active session, project, pending move or job uses it).
    pub fn worktree_removal_blocker(&self, target: &Path) -> CoreResult<Option<String>> {
        let under = |path: &str| resolve(path).starts_with(target);
        let refuse = |why: String| Ok(Some(format!("refusing to delete worktree {}: {why}", target.display())));
        let sorted = |mut ids: Vec<String>| {
            ids.sort();
            ids
        };
        let sessions = self.read_db(|db| db.sessions(None, "exclude", Some("user")))?;
        let users = sorted(sessions.into_iter().filter(|s| under(&s.directory)).map(|s| s.id).collect());
        if !users.is_empty() {
            return refuse(format!(
                "it is the directory of session(s) {}; change those sessions' directories first",
                users.join(", ")
            ));
        }
        let projects = self.read_db(|db| db.projects(false))?;
        let projects = sorted(projects.into_iter().filter(|p| under(&p.path)).map(|p| p.id).collect());
        if !projects.is_empty() {
            return refuse(format!(
                "it is the path of project(s) {}; remove those projects first",
                projects.join(", ")
            ));
        }
        let pending = sorted(
            self.state()
                .pending_directories
                .iter()
                .filter(|(_, change)| under(change["to"].as_str().unwrap_or_default()))
                .map(|(sid, _)| sid.clone())
                .collect(),
        );
        if !pending.is_empty() {
            return refuse(format!("a directory change for session(s) {} is pending", pending.join(", ")));
        }
        let jobs = sorted(
            self.jobs
                .list(None)
                .iter()
                .filter(|j| j.finished().is_none() && under(&j.directory))
                .map(|j| j.id.clone())
                .collect(),
        );
        if !jobs.is_empty() {
            return refuse(format!("running background job(s) {}", jobs.join(", ")));
        }
        Ok(None)
    }

    /// Remove one clean worktree that no session or pending move is using.
    pub async fn delete_worktree(&self, session_id: &str, path: &Value) -> CoreResult<Value> {
        let Some(path) = path.as_str().filter(|p| !p.trim().is_empty()) else {
            return Err(tool_error("path must be a non-empty string"));
        };
        let _lock = self.worktree_lock.lock().await;
        let session = self.session(session_id)?;
        let directory = Path::new(&session.directory);
        let listing = worktrees::listing(directory, None, false).await.map_err(tool_error)?;
        let main = listing["main"].as_str().unwrap_or_default();
        let target = worktrees::resolve_target(Path::new(main), path).map_err(tool_error)?;
        let entry = listing["worktrees"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|item| resolve(item["path"].as_str().unwrap_or_default()) == target);
        let Some(entry) = entry else {
            return Err(tool_error(format!("{} is not a registered worktree of {main}", target.display())));
        };
        if entry["main"].as_bool().unwrap_or(false) {
            return Err(tool_error(format!("refusing to delete the main checkout {}", target.display())));
        }
        let _removing = Removing::new(self, target.clone());
        if let Some(blocker) = self.worktree_removal_blocker(&target)? {
            return Err(tool_error(blocker));
        }
        let mut data = worktrees::remove(directory, path).await.map_err(tool_error)?;
        data["session_directory"] = session.directory.clone().into();
        self.publish_async("worktree.deleted", data.clone(), Some(session_id)).await?;
        Ok(data)
    }

    /// Read-only: what integrating a worktree's branch into its base would do.
    pub async fn review_worktree(&self, project_id: &str, worktree: &str, base: Option<&str>) -> CoreResult<Value> {
        let project = self.project(project_id)?;
        let _lock = self.worktree_lock.lock().await;
        let mut data =
            worktree_merge::review(Path::new(&project.path), Path::new(worktree), base).await.map_err(tool_error)?;
        let at = |key: &str| PathBuf::from(data[key].as_str().unwrap_or_default());
        let live = json!({"worktree": self.git_live_sessions(&at("worktree"))?,
                          "base": self.git_live_sessions(&at("base_worktree"))?});
        data["live"] = live;
        Ok(data)
    }

    /// Merge a worktree's reviewed branch into its base checkout, then optionally remove both.
    ///
    /// Refused first, before anything changes: a session working in either checkout that the caller did not
    /// confirm (409 `worktree_live`), or, with `remove`, a session, project, pending move or job using the
    /// worktree. Removal never forces: Git refuses a dirty or locked worktree, and `branch -d` an unmerged branch.
    #[allow(clippy::too_many_arguments)]
    pub async fn integrate_worktree(
        &self,
        project_id: &str,
        worktree: &str,
        expected_head: &str,
        mode: &str,
        base: Option<&str>,
        message: Option<&str>,
        remove: bool,
        confirmed_live: &[String],
    ) -> CoreResult<Value> {
        let project = self.project(project_id)?;
        let project_path = Path::new(&project.path);
        let _lock = self.worktree_lock.lock().await;
        let reviewed = worktree_merge::review(project_path, Path::new(worktree), base).await.map_err(tool_error)?;
        let text = |key: &str| reviewed[key].as_str().unwrap_or_default().to_owned();
        let (root, base_root) = (PathBuf::from(text("worktree")), PathBuf::from(text("base_worktree")));
        let live = json!({"worktree": self.git_live_sessions(&root)?, "base": self.git_live_sessions(&base_root)?});
        let unconfirmed = ["worktree", "base"].iter().any(|part| {
            live[*part]["working"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|item| !confirmed_live.iter().any(|id| item["id"] == id.as_str()))
        });
        if unconfirmed {
            return Err(CoreError::Conflict {
                message: "worktree has newly working sessions".into(),
                code: Some("worktree_live".into()),
                payload: json!({"live": live}).as_object().cloned(),
            });
        }
        if remove && let Some(blocker) = self.worktree_removal_blocker(&root)? {
            return Err(tool_error(blocker));
        }
        let _removing = Removing::new(self, root.clone());
        let reviewed_base = text("base");
        let mut result =
            worktree_merge::integrate(project_path, &root, expected_head, mode, Some(&reviewed_base), message)
                .await
                .map_err(tool_error)?;
        worktrees::invalidate(&[root.clone(), base_root.clone()]);
        result["removed"] = json!({"worktree": false, "branch": false, "error": null});
        let base_text = base_root.to_string_lossy();
        let changed = json!({"project_id": project.id, "worktree": base_text, "workspace": base_text,
                             "source": "worktree"});
        self.publish_async("git.changed", changed.clone(), None).await?;
        let mut files = changed;
        files["all"] = true.into();
        self.publish_async("files.changed", files, None).await?;
        if remove {
            let root_text = root.to_string_lossy().into_owned();
            let removed = async {
                worktrees::remove(project_path, &root_text).await?;
                result["removed"]["worktree"] = true.into();
                worktree_merge::delete_merged_branch(&base_root, &text("branch")).await?;
                result["removed"]["branch"] = true.into();
                Ok::<_, nx_files::GitError>(())
            }
            .await;
            if let Err(error) = removed {
                result["removed"]["error"] = error.to_string().into(); // the merge happened; say what was left
            }
        }
        let data = json!({"project_id": project.id, "branch": result["branch"], "base": result["base"],
                          "mode": mode, "head": result["head"], "worktree": root.to_string_lossy(),
                          "removed": result["removed"]});
        self.publish_async("worktree.integrated", data, None).await?;
        Ok(result)
    }

    /// The `worktree` tool.
    pub async fn worktree_tool(&self, session_id: &str, args: &Value) -> CoreResult<String> {
        let action = args["action"].as_str().unwrap_or_default();
        let data = match action {
            // The agent never reads a cached status.
            "list" => self.list_worktrees(session_id, true).await?,
            "create" | "delete" => {
                let mut path = args["path"].clone();
                if action == "create"
                    && path.is_null()
                    && let Some(branch) = args["branch"].as_str().filter(|b| !b.trim().is_empty())
                {
                    let listing = self.list_worktrees(session_id, false).await?;
                    let main = Path::new(listing["main"].as_str().unwrap_or_default());
                    let name = main.file_name().unwrap_or_default().to_string_lossy();
                    let sibling = main.with_file_name(format!("{name}-{}", branch.replace('/', "-")));
                    path = sibling.to_string_lossy().into_owned().into();
                }
                if path.as_str().is_none_or(|p| p.trim().is_empty()) {
                    let without = if action == "create" { " without branch" } else { "" };
                    return Err(tool_error(format!("path is required for {action}{without}")));
                }
                if action == "create" {
                    self.create_worktree(session_id, &path, &args["branch"], &args["base"]).await?
                } else {
                    self.delete_worktree(session_id, &path).await?
                }
            }
            _ => return Err(tool_error("action must be one of: list, create, delete")),
        };
        Ok(nx_types::clip(&workspace_control::worktree_text(action, &data), nx_types::MAX_OUTPUT_CHARS))
    }

    // -- composer shell ------------------------------------------------------

    /// Composer `!` mode: run a user-typed command and add command and output to context.
    ///
    /// It never starts a turn: idle sessions record the message at once, a running turn sees it before its next
    /// model call.
    pub async fn shell(&self, session_id: &str, command: &str, timeout: f64) -> CoreResult<Value> {
        let session = self.session(session_id)?;
        if session.kind == "chat" {
            return Err(CoreError::conflict("A WhatsApp chat session has no workspace shell"));
        }
        if command.trim().is_empty() {
            return Err(invalid("Type a command after ! to run it with bash"));
        }
        // stderr shares the stdout pipe, so the output keeps the order the command wrote it in.
        let (reader, writer) = std::io::pipe().map_err(internal)?;
        let mut process = tokio::process::Command::new("/bin/bash");
        process
            .args(["-c", command])
            .current_dir(&session.directory)
            .stdin(Stdio::null())
            .stdout(writer.try_clone().map_err(internal)?)
            .stderr(writer)
            .process_group(0)
            .kill_on_drop(true);
        let enabled = || crate::common::config_values().is_ok_and(|v| v["build"]["shared_cargo_dir"] != false);
        if let Some(env) = nx_files::cargo_env::process_env(Path::new(&session.directory), enabled) {
            process.env_clear().envs(env);
        }
        let mut child = process.spawn().map_err(internal)?;
        drop(process); // closes our write ends, so the reader sees end of file
        let guard = Group(child.id());
        let mut reader = tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into()).map_err(internal)?;
        let mut out = Vec::new();
        let seconds = Duration::try_from_secs_f64(timeout).map_err(internal)?;
        let finished = tokio::time::timeout(seconds, async {
            reader.read_to_end(&mut out).await?;
            child.wait().await
        })
        .await;
        let (status, code) = match finished {
            Ok(exit) => {
                use std::os::unix::process::ExitStatusExt;
                let exit = exit.map_err(internal)?;
                let code = exit.code().or_else(|| exit.signal().map(|s| -s));
                (format!("exit code {}", code.unwrap_or_default()), code)
            }
            Err(_) => {
                guard.kill();
                reader.read_to_end(&mut out).await.map_err(internal)?;
                use std::os::unix::process::ExitStatusExt;
                let exit = child.wait().await.map_err(internal)?;
                (format!("timed out after {timeout}s"), exit.code().or_else(|| exit.signal().map(|s| -s)))
            }
        };
        std::mem::forget(guard); // the command ended: its group may be reused
        let output = nx_types::clip(&String::from_utf8_lossy(&out), nx_types::MAX_OUTPUT_CHARS);
        let shown = if output.is_empty() { "(no output)" } else { &output };
        let text = format!(
            "The user ran a shell command in the workspace (composer `!` mode). Command and output:\n$ {command}\n\
             {shown}\n[{status}]"
        );
        self.forward_notice(session_id, &text)?;
        Ok(json!({"status": status, "exit_code": code}))
    }
}

/// Kills the command's process group if the caller goes away before it ends.
struct Group(Option<u32>);

impl Group {
    fn kill(&self) {
        if let Some(pid) = self.0 {
            nx_tools::bash::kill_process(pid);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}
