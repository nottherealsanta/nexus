//! Session snapshots: what a session freezes when it is created.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Map, Value, json};

use nx_config::agents::{self, AgentSet, NEXUS_CONTROL_TOOLS};
use nx_mcp::MCP_TOOLS;
use nx_tools::skills::{self, SKILL_TOOL};
use nx_types::{AgentDef, McpApi, Project, Session, snapshot as snapshots};

use crate::Runtime;
use crate::common::{CoreResult, invalid, now, resolved, strings};
use crate::registry::{
    MAX_DEPTH, definition, effective_tool_names, enabled_names, granted_tool_names, is_child, registry_specs,
};

#[cfg(test)]
#[path = "snapshot_parity.rs"]
mod parity;

/// Everything `_build_snapshot` needs.
pub(crate) struct Build<'a> {
    pub project: &'a Project,
    pub directory: &'a str,
    pub spec: &'a AgentDef,
    pub found: &'a AgentSet,
    pub disabled: HashSet<String>,
    pub child: bool,
    pub origin: &'a str,
    pub instruction_file: Option<Value>,
    pub current_instruction_file: Option<Value>,
    pub notice: Option<&'a str>,
    pub workspace: Option<Value>,
    pub directory_changes: Option<Value>,
    pub automation: Option<Value>,
    /// Whether to freeze the `ticket` tool; `None` means new root sessions only.
    pub ticket: Option<bool>,
    /// A child or an agent switch keeps the skills and MCP servers its session started with.
    pub carry: Option<(Value, Value)>,
    pub depth: Option<usize>,
}

impl<'a> Build<'a> {
    pub(crate) fn new(project: &'a Project, directory: &'a str, spec: &'a AgentDef, found: &'a AgentSet) -> Self {
        Self {
            project,
            directory,
            spec,
            found,
            disabled: HashSet::new(),
            child: false,
            origin: "created",
            instruction_file: None,
            current_instruction_file: None,
            notice: None,
            workspace: None,
            directory_changes: None,
            automation: None,
            ticket: None,
            carry: None,
            depth: None,
        }
    }
}

/// The skills and MCP sections a derived snapshot (child, agent switch) keeps unchanged.
pub(crate) fn extras(snapshot: &Value) -> (Value, Value) {
    let kept = |key: &str, empty: Value| {
        snapshot.get(key).filter(|v| v.as_object().is_some_and(|o| !o.is_empty())).cloned().unwrap_or(empty)
    };
    (
        kept("skills", json!({"items": {}, "off": {}})),
        kept("mcp", json!({"servers": [], "unavailable": {}, "off": [], "listing": ""})),
    )
}

fn append_code_tools(definition: &mut Value, inner: &[String]) {
    let inner = if inner.is_empty() { "none".to_owned() } else { inner.join(", ") };
    let text = format!("{} Initially bound tools: {inner}.", definition["description"].as_str().unwrap_or_default());
    definition["description"] = text.into();
}

impl Runtime {
    /// The skills a new session starts with: `items` are on; `off` were switched off before the start and stay
    /// off.
    fn skills_at_start(&self, project_path: &str, disabled: &HashSet<String>) -> Value {
        let found = self.skill_set(Some(project_path));
        let off: Vec<String> = disabled.iter().cloned().collect();
        let items = skills::records(&found, &off);
        let rest: Map<String, Value> = found
            .skills
            .iter()
            .filter(|s| !items.contains_key(&s.name))
            .map(|s| (s.name.clone(), s.record()))
            .collect();
        json!({"items": items, "off": rest})
    }

    /// The MCP servers a new session starts with, and how they are listed in its context.
    ///
    /// Every enabled server that is not switched off should already be online (`create_session_ready` connects
    /// them); one that is not is `unavailable` and stays off for this session. An enabled project entry is
    /// connected like a global one; a disabled entry is never started and holds no row here.
    fn mcp_at_start(&self, disabled: &HashSet<String>, project: &Project) -> CoreResult<Value> {
        let file = nx_config::ConfigFile::user().map_err(|e| invalid(e.to_string()))?;
        let (full, limit) = file.mcp_modes().map_err(|e| invalid(e.to_string()))?;
        let global = self.mcp_manager();
        let project_mcp = self.project_mcp(project);
        let defined = project_mcp.refresh(); // reconcile before reading its connections
        let global_names = global.names(true);
        let project_names = project_mcp.names(disabled, true);
        let off_switch = |n: &String| disabled.contains(&format!("mcp:{n}"));
        let global_wanted: Vec<String> = global_names.iter().filter(|n| !off_switch(n)).cloned().collect();
        let connected =
            |c: Option<std::sync::Arc<nx_mcp::manager::Connection>>| c.is_some_and(|c| c.state() == "connected");
        let up_global: Vec<String> = global_wanted.iter().filter(|n| connected(global.get(n))).cloned().collect();
        let up_project: Vec<String> =
            project_names.iter().filter(|n| connected(project_mcp.manager.get(n))).cloned().collect();
        // A failed server is unavailable even when the planning step just switched it off for this session (it
        // does that for every server that is not connected), so it must not fall through to the `off` list.
        let mut down = Map::new();
        let scopes_down = [
            (&global, &global_wanted, &up_global, global_names.clone()),
            (&project_mcp.manager, &project_names, &up_project, project_mcp.names(&HashSet::new(), true)),
        ];
        for (manager, wanted, up, all) in scopes_down {
            let failed = all.into_iter().filter(|n| manager.get(n).is_some_and(|c| c.state() == "failed"));
            for name in wanted.iter().filter(|n| !up.contains(n)).cloned().chain(failed) {
                let error = manager.get(&name).and_then(|c| c.error()).filter(|e| !e.is_empty());
                down.insert(name, error.unwrap_or_else(|| "not connected".into()).into());
            }
        }
        let mut off: Vec<String> =
            global_names.iter().filter(|n| off_switch(n) && !down.contains_key(*n)).cloned().collect();
        off.extend(
            project_mcp.names(&HashSet::new(), false).into_iter().filter(|n| off_switch(n) && !down.contains_key(n)),
        );
        let mut up = up_global.clone();
        up.extend(up_project.iter().cloned());
        let mut rows = McpApi::listing_rows(&*global, &up_global);
        rows.extend(project_mcp.manager.rows(&up_project));
        let listing = if rows.is_empty() {
            String::new()
        } else {
            McpApi::listing(&*global, &rows, full, usize::try_from(limit).unwrap_or(0))
        };
        let mut scopes: Map<String, Value> = global_names.iter().map(|n| (n.clone(), "global".into())).collect();
        // A project entry wins the name even when a disabled global entry has the same name; only an enabled
        // global reserves it.
        for name in defined.servers.keys() {
            scopes.insert(name.clone(), "project".into());
        }
        // File warnings and cross-file duplicate notices travel with the server they concern.
        let notes: Map<String, Value> =
            defined.all_names().into_iter().map(|n| (n.clone(), json!(defined.warnings_for(&n)))).collect();
        let tools: Map<String, Value> = up
            .iter()
            .map(|n| {
                let connection = if up_project.contains(n) { project_mcp.manager.get(n) } else { global.get(n) };
                (n.clone(), connection.map_or(0, |c| c.tools().len()).into())
            })
            .collect();
        Ok(json!({"servers": up, "unavailable": down, "off": off, "scopes": scopes, "warnings": notes,
                  "full_definitions": full, "max_listed_tools": limit, "listing": listing, "tools": tools}))
    }

    /// Freeze one session's agent, prompt, tool schemas (user tool code included) and child catalog.
    pub(crate) fn build_snapshot(&self, build: Build<'_>) -> CoreResult<Value> {
        let Build { project, directory, spec, found, disabled, child, origin, ticket, .. } = build;
        let registry = registry_specs();
        let user_tools = self.extensions(Some(&project.path));
        let (skill_book, mcp_book) = match build.carry {
            Some(carry) => carry,
            None => (self.skills_at_start(&project.path, &disabled), self.mcp_at_start(&disabled, project)?),
        };
        let skill_items = skill_book["items"].clone();
        let mcp_names = strings(&mcp_book["servers"]);
        let mut extra: Vec<String> = nx_browser::tools::BROWSER_TOOLS.iter().map(|n| n.to_string()).collect();
        extra.extend(user_tools.order.iter().cloned());
        if skill_items.as_object().is_some_and(|items| !items.is_empty()) {
            extra.push(SKILL_TOOL.to_owned());
        }
        if !mcp_names.is_empty() {
            extra.extend(MCP_TOOLS.iter().map(|n| n.to_string()));
        }
        let granted = granted_tool_names(spec, &extra);
        let unknown: Vec<&str> = granted
            .iter()
            .map(String::as_str)
            .filter(|n| {
                !registry.contains_key(*n)
                    && !user_tools.tools.contains_key(*n)
                    && *n != SKILL_TOOL
                    && !MCP_TOOLS.contains(n)
            })
            .collect();
        if !unknown.is_empty() {
            let available: Vec<&str> =
                registry.keys().map(String::as_str).chain(user_tools.order.iter().map(String::as_str)).collect();
            return Err(invalid(format!(
                "agent {} lists unknown tools: {}; available: {}",
                spec.name,
                unknown.join(", "),
                available.join(", ")
            )));
        }
        let child_agents = Value::Array(
            found.launchable(spec).iter().filter_map(|n| found.find(n)).map(snapshots::agent_summary).collect(),
        );
        // A sub agent's control tools are decided here, from its depth, and frozen with the tool definitions.
        let delegation = child && build.depth.is_some();
        let mut control = spec.control.clone();
        if delegation {
            if build.depth.is_some_and(|d| d < MAX_DEPTH) {
                control.retain(|c| c != agents::AUTOMATION_TOOL);
            } else {
                control.clear();
            }
        }
        let ticket = ticket.unwrap_or_else(|| {
            origin == "created"
                && !child
                && crate::common::config_values().map_or(true, |values| values["tickets"]["tool"] != Value::Bool(false))
        });
        let state = build.workspace.unwrap_or_else(|| json!({"entry": false, "activated": true}));
        // Do not retrofit the tool into reconstructed history with an unknown request prefix.
        let messaging = json!({
            "activated": origin != "reconstructed" && (!child || delegation)
                && control.iter().any(|c| c == "session" || c == agents::FORK_TOOL),
            "listing": true, "inspect": true});
        let grants = json!({"granted_tools": granted, "control": control, "delegation": delegation,
                            "workspace": state, "messaging": messaging, "escalation": child,
                            "automation": build.automation, "ticket": ticket});
        let names = enabled_names(&grants, &disabled, child);
        // Display order: the same list with nothing switched off, so a disabled tool keeps its place.
        let tool_order = enabled_names(&grants, &HashSet::new(), child);
        let mut definitions = Map::new();
        for name in &names {
            let value = match user_tools.tools.get(name) {
                Some(tool) => tool.record(false),
                None => definition(name, &registry, &child_agents, &skill_items, &mcp_book)?,
            };
            definitions.insert(name.clone(), value);
        }
        let inner: Vec<String> =
            names.iter().filter(|n| *n != "code" && !NEXUS_CONTROL_TOOLS.contains(&n.as_str())).cloned().collect();
        if let Some(code) = definitions.get_mut("code") {
            append_code_tools(code, &inner);
        }
        let instruction_file =
            build.instruction_file.unwrap_or_else(|| snapshots::read_instruction_file(Path::new(directory)));
        let agent_prompt = agents::render_prompt(spec, &names, Path::new(directory));
        let system_prompt = snapshots::compose_prompt(&agent_prompt, &instruction_file, build.notice);
        let extensions: Map<String, Value> =
            granted.iter().filter_map(|n| user_tools.tools.get(n).map(|tool| (n.clone(), tool.record(true)))).collect();

        let mut out = Map::new();
        let mut put = |key: &str, value: Value| {
            out.insert(key.to_owned(), value);
        };
        put("version", snapshots::SNAPSHOT_VERSION.into());
        put("origin", origin.into());
        put("created", now().into());
        put("notice", build.notice.into());
        put("directory", resolved(directory).into());
        put("agent", snapshots::agent_record(spec));
        put("granted_tools", json!(granted));
        put("control", json!(control));
        if ticket {
            put("ticket", true.into());
        }
        if delegation {
            put("delegation", true.into());
            put("depth", build.depth.into());
        }
        put("tools", json!(names));
        put("tool_order", json!(tool_order));
        put("tool_definitions", definitions.into());
        put("code_initial_tools", json!(inner));
        put("extensions", extensions.into());
        put("skills", skill_book);
        put("mcp", mcp_book);
        put("workspace", state);
        put("messaging", messaging);
        put("escalation", child.into());
        if let Some(automation) = build.automation {
            put("automation", automation);
        }
        put("directory_changes", build.directory_changes.filter(|v| v.is_array()).unwrap_or_else(|| json!([])));
        put("child_agents", child_agents);
        put("instruction_file", instruction_file);
        if let Some(current) = build.current_instruction_file.filter(|v| !v.is_null()) {
            put("current_instruction_file", current);
        }
        put("agent_prompt", agent_prompt.into());
        put("system_prompt", system_prompt.into());
        Ok(Value::Object(out))
    }

    /// The stored snapshot, reconstructing and storing one once for an old session.
    pub fn snapshot_for(&self, session: &Session) -> CoreResult<Value> {
        if let Some(stored) = self.read_db(|db| db.snapshot(&session.id))? {
            return Ok(stored);
        }
        let project = self.project(&session.project_id)?;
        let found = self.agents(Some(&project.path))?;
        let child = session.parent_id.is_some();
        let spec = found.get(&session.agent, Some(child)).map_err(|e| invalid(e.to_string()))?;
        let rebuilt = self.build_snapshot(Build {
            disabled: session.disabled().into_iter().collect(),
            child,
            origin: "reconstructed",
            notice: Some(snapshots::RECONSTRUCTED_NOTE),
            // Older sessions do not silently gain the on-demand workspace entry point.
            workspace: Some(json!({"entry": false, "activated": false})),
            carry: Some(extras(&Value::Null)),
            ..Build::new(&project, &session.directory, spec, &found)
        })?;
        self.write_db(|db| db.set_snapshot(&session.id, &rebuilt))?;
        self.emit("session.snapshot", snapshots::summary(&rebuilt), Some(&session.id))?;
        Ok(rebuilt)
    }

    /// The snapshot as the next request sends it (provider compatibility instructions included).
    pub fn starting_for(&self, session: &Session) -> CoreResult<Value> {
        let mut snapshot = self.snapshot_for(session)?;
        let reference = self.resolve_model(session, &snapshot["agent"])?.0;
        let claude = reference.split_once('/').is_some_and(
            |(provider, _)| matches!(nx_llm::accounts::find_base(provider), Ok(Some(base)) if base == "claude"),
        );
        if claude {
            let prompt =
                nx_llm::anthropic::compatibility_prompt(snapshot["system_prompt"].as_str().unwrap_or_default());
            snapshot["system_prompt"] = prompt.into();
        }
        Ok(snapshot)
    }

    /// The full visible starting context, including provider compatibility instructions.
    pub fn snapshot_json(&self, session_id: &str) -> CoreResult<Value> {
        self.starting_for(&self.session(session_id)?)
    }

    /// Keep definitions for exactly the tools an explicit switch leaves available.
    ///
    /// A switched-off tool's schema disappears from the stored snapshot as well as the next request.
    /// Re-enabling it adds its definition again.
    pub fn sync_tool_definitions(&self, snapshot: &mut Value, session: &Session) -> CoreResult<()> {
        let registry = registry_specs();
        let names = effective_tool_names(snapshot, session, None);
        let mut definitions = snapshot["tool_definitions"].as_object().cloned().unwrap_or_default();
        definitions.retain(|name, _| names.contains(name));
        for name in &names {
            if definitions.contains_key(name) {
                continue;
            }
            let mut value = match snapshot["extensions"].get(name) {
                Some(frozen) => {
                    let mut record = frozen.clone();
                    if let Some(extension) = record["extension"].as_object_mut() {
                        extension.retain(|key, _| key != "source");
                    }
                    record
                }
                None => definition(
                    name,
                    &registry,
                    &snapshot["child_agents"],
                    &snapshot["skills"]["items"],
                    &snapshot["mcp"],
                )?,
            };
            if name == "code" && snapshot.get("code_initial_tools").is_some() {
                append_code_tools(&mut value, &strings(&snapshot["code_initial_tools"]));
            }
            definitions.insert(name.clone(), value);
        }
        snapshot["tool_definitions"] = definitions.into();
        snapshot["tools"] = json!(names);
        // The display order includes switched-off tools, so it does not depend on the current switches.
        snapshot["tool_order"] = json!(enabled_names(snapshot, &HashSet::new(), is_child(session)));
        Ok(())
    }
}
