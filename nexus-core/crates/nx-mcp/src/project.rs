//! Project MCP files: discovery, strict parsing and one server scope per project.
//!
//! A project's MCP configuration is trusted configuration, like a `package.json` script: the user
//! controls it and opening a project means accepting that it may run code. Enabled, valid entries are
//! loaded automatically and started with a new session; there is no approval prompt. Disabled entries are
//! never started, and an unusable entry is reported without hiding the others.
//!
//! The file is still parsed strictly, because a repository may be committed by someone else. A project
//! entry may not shadow an enabled global name, so it cannot silently replace the user's own trusted
//! server. A disabled global entry holds no name: the project entry may use it, and if the global entry
//! is enabled later the collision invalidates the project entry at the next read.
//!
//! Two files are read: `<project>/.mcp.json` (the MCP project-file convention) and
//! `<project>/.agents/mcp.json` (the project's agent-config folder). `.mcp.json` wins a duplicate name;
//! the ignored definition is reported as a warning rather than silently disappearing. Both accept the
//! same server maps and entry dialects as `nexus config import-mcp` (`mcpServers`, `servers`, `mcp`,
//! `context_servers`); project entries may use `${workspaceFolder}` and default their working directory
//! to the project path.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use nx_base::compat::py_repr;
use nx_types::{CoreError, CoreResult, McpApi};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::{ServerConfig, parse_all};
use crate::manager::{Guard, McpManager, Publish, auth_label};
use crate::search::SearchResult;
use crate::transport::locked;
use crate::{McpUnavailable, bridge};

pub const FILE_NAME: &str = ".mcp.json";
pub const FILE_NAMES: [&str; 2] = [FILE_NAME, ".agents/mcp.json"];
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
pub const WRAPPERS: [&str; 4] = ["mcpServers", "servers", "mcp", "context_servers"];
const DISABLED_PREFIX: &str = "mcp:";

/// Accepts any JSON but an object that repeats a key.
struct Unique;

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Unique)
    }
}

impl<'de> Visitor<'de> for Unique {
    type Value = Unique;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_bool<E>(self, _: bool) -> Result<Unique, E> {
        Ok(Unique)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Unique, E> {
        Ok(Unique)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Unique, E> {
        Ok(Unique)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Unique, E> {
        Ok(Unique)
    }
    fn visit_str<E>(self, _: &str) -> Result<Unique, E> {
        Ok(Unique)
    }
    fn visit_unit<E>(self) -> Result<Unique, E> {
        Ok(Unique)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
        while seq.next_element::<Unique>()?.is_some() {}
        Ok(Unique)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
        let mut seen = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if seen.contains(&key) {
                return Err(serde::de::Error::custom(format!("duplicate key {}", py_repr(&key))));
            }
            map.next_value::<Unique>()?;
            seen.insert(key);
        }
        Ok(Unique)
    }
}

pub(crate) fn strict_json(raw: &[u8]) -> Result<Value, String> {
    serde_json::from_slice::<Unique>(raw).map_err(|e| e.to_string())?;
    serde_json::from_slice(raw).map_err(|e| e.to_string())
}

/// Bounded bytes for one project MCP file, opened without following a symlink: `(bytes, exists, error)`.
///
/// `O_NOFOLLOW` and the file type check happen on the same descriptor, so a symlink or a file swapped in
/// after the check cannot be read out of the project (there is no check-then-open window).
pub(crate) fn read(path: &Path) -> (Vec<u8>, bool, Option<String>) {
    let open = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path);
    let file = match open {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (Vec::new(), false, None),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            return (Vec::new(), true, Some("must be a regular file, not a symlink".into()));
        }
        Err(e) => return (Vec::new(), true, Some(format!("OSError: {e}"))),
    };
    let too_big = || (Vec::new(), true, Some(format!("exceeds {MAX_FILE_BYTES} bytes")));
    match file.metadata() {
        Ok(info) if !info.is_file() => return (Vec::new(), true, Some("must be a regular file".into())),
        Ok(info) if info.len() > MAX_FILE_BYTES => return too_big(),
        Ok(_) => {}
        Err(e) => return (Vec::new(), true, Some(format!("OSError: {e}"))),
    }
    let mut raw = Vec::new();
    match file.take(MAX_FILE_BYTES + 1).read_to_end(&mut raw) {
        Err(e) => (Vec::new(), true, Some(format!("OSError: {e}"))),
        Ok(_) if raw.len() as u64 > MAX_FILE_BYTES => too_big(),
        Ok(_) => (raw, true, None),
    }
}

/// One MCP file's own parse result, before it is merged with the other.
#[derive(Clone, Debug, Default)]
pub struct ProjectFile {
    pub name: String,
    pub file: String,
    pub exists: bool,
    pub revision: String,
    pub entries: Map<String, Value>,
    pub servers: BTreeMap<String, ServerConfig>,
    pub invalid: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

impl ProjectFile {
    pub fn summary(&self) -> Value {
        json!({"name": self.name, "file": self.file, "exists": self.exists, "revision": self.revision,
            "error": self.error, "warnings": self.warnings, "servers": self.servers.keys().collect::<Vec<_>>()})
    }
}

#[derive(Clone, Debug)]
pub struct Duplicate {
    pub server: String,
    pub used: String,
    pub ignored: String,
}

impl Duplicate {
    pub fn message(&self) -> String {
        format!(
            "server {} is defined in both {} and {}; {} is used",
            py_repr(&self.server),
            self.used,
            self.ignored,
            self.used
        )
    }

    pub fn summary(&self) -> Value {
        json!({"server": self.server, "used": self.used, "ignored": self.ignored})
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProjectDefinition {
    pub project_id: String,
    pub project_path: String,
    pub file: String,
    pub exists: bool,
    pub revision: String,
    pub entries: Map<String, Value>,
    pub servers: BTreeMap<String, ServerConfig>,
    pub invalid: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub files: Vec<ProjectFile>,
    pub duplicates: Vec<Duplicate>,
}

impl ProjectDefinition {
    pub fn all_names(&self) -> Vec<String> {
        let names: BTreeSet<&String> = self.servers.keys().chain(self.invalid.keys()).collect();
        names.into_iter().cloned().collect()
    }

    /// The file whose definition won this name (the first file in precedence order).
    pub fn file_for(&self, name: &str) -> &str {
        self.files.iter().find(|f| f.entries.contains_key(name)).map_or(&self.file, |f| &f.file)
    }

    pub fn duplicate_for(&self, name: &str) -> Option<&Duplicate> {
        self.duplicates.iter().find(|d| d.server == name)
    }

    /// File warnings and duplicate notices relevant to one server.
    pub fn warnings_for(&self, name: &str) -> Vec<String> {
        let Some(state) = self.files.iter().find(|f| f.entries.contains_key(name)) else {
            return self.warnings.clone();
        };
        let mut warnings: Vec<String> = state.warnings.iter().map(|w| format!("{}: {w}", state.name)).collect();
        warnings.extend(self.duplicate_for(name).map(Duplicate::message));
        warnings
    }
}

fn parse_file(name: &str, root: &Path) -> (ProjectFile, Vec<u8>) {
    let path = root.join(name);
    let (raw, exists, read_error) = read(&path);
    let mut state = ProjectFile {
        name: name.into(),
        file: path.to_string_lossy().into(),
        exists,
        revision: if raw.is_empty() { "missing".into() } else { format!("{:x}", Sha256::digest(&raw)) },
        error: read_error,
        ..Default::default()
    };
    if state.error.is_none() && exists {
        match strict_json(&raw) {
            Err(error) => state.error = Some(format!("is not valid JSON: {error}")),
            Ok(Value::Object(document)) => {
                let mut unknown: Vec<&str> =
                    document.keys().map(String::as_str).filter(|k| !WRAPPERS.contains(k)).collect();
                if !unknown.is_empty() {
                    unknown.sort_unstable();
                    state.warnings.push(format!("ignored unknown top-level keys: {}", unknown.join(", ")));
                }
                for key in WRAPPERS {
                    let Some(block) = document.get(key) else { continue };
                    let Some(block) = block.as_object() else {
                        state.error = Some(format!("{} must be an object", py_repr(key)));
                        break;
                    };
                    for (server, entry) in block {
                        if state.entries.contains_key(server) {
                            state.error = Some(format!("defines server {} more than once", py_repr(server)));
                            break;
                        }
                        state.entries.insert(server.clone(), entry.clone());
                    }
                    if state.error.is_some() {
                        break;
                    }
                }
                if state.error.is_some() {
                    state.entries.clear();
                }
            }
            Ok(_) => state.error = Some("must contain a JSON object".into()),
        }
        if state.error.is_none() {
            let (servers, invalid) =
                parse_all(&Value::Object(state.entries.clone()), &root.to_string_lossy());
            state.servers = servers.into_iter().collect();
            state.invalid = invalid.into_iter().collect();
        }
    }
    (state, raw)
}

/// Which global names a project entry may not take.
pub type Reserved = Box<dyn Fn() -> BTreeSet<String> + Send + Sync>;

/// One project's MCP files, isolated from every other project's.
pub struct ProjectMcp {
    pub project_id: String,
    pub project_path: String,
    publish: Publish,
    reserved: Reserved,
    revision: Mutex<Option<String>>,
    pub manager: Arc<McpManager>,
}

fn unavailable(message: String) -> McpUnavailable {
    McpUnavailable(message)
}

impl ProjectMcp {
    pub fn new(project_id: &str, project_path: &str, publish: Publish, reserved: Option<Reserved>) -> Arc<Self> {
        let path = fs::canonicalize(project_path)
            .unwrap_or_else(|_| std::path::absolute(project_path).unwrap_or_else(|_| PathBuf::from(project_path)));
        let path: String = path.to_string_lossy().into();
        let digest = format!("{:x}", Sha256::digest(project_id.as_bytes()));
        let log_dir = format!("projects/{}", digest.chars().take(16).collect::<String>());
        Arc::new_cyclic(|this: &Weak<Self>| {
            let (entries, stamp, require, emit) = (this.clone(), this.clone(), this.clone(), this.clone());
            let emit: Publish = Arc::new(move |kind, data| {
                if let Some(this) = emit.upgrade() {
                    this.emit(kind, data);
                }
            });
            let guard: Guard = Arc::new(move |config: &ServerConfig| match require.upgrade() {
                Some(this) => this.require(&config.name, Some(config)),
                None => Err(unavailable("MCP is shutting down".into())),
            });
            let manager = McpManager::scoped(
                emit,
                Box::new(move || entries.upgrade().map_or_else(|| json!({}), |this| this.entries())),
                Box::new(move || stamp.upgrade().map_or_else(String::new, |this| this.stamp())),
                &path,
                Some(log_dir),
                Some(guard),
            );
            Self {
                project_id: project_id.into(),
                project_path: path.clone(),
                publish,
                reserved: reserved.unwrap_or_else(|| Box::new(BTreeSet::new)),
                revision: Mutex::new(None),
                manager,
            }
        })
    }

    pub fn file(&self) -> PathBuf {
        Path::new(&self.project_path).join(FILE_NAME)
    }

    pub fn reserved(&self) -> BTreeSet<String> {
        (self.reserved)()
    }

    pub fn definition(&self) -> ProjectDefinition {
        self.definition_with(&self.reserved())
    }

    fn definition_with(&self, reserved: &BTreeSet<String>) -> ProjectDefinition {
        let root = Path::new(&self.project_path);
        let files: Vec<ProjectFile> = FILE_NAMES.iter().map(|name| parse_file(name, root).0).collect();
        let mut out = ProjectDefinition {
            project_id: self.project_id.clone(),
            project_path: self.project_path.clone(),
            ..Default::default()
        };
        let mut errors = Vec::new();
        let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
        for state in &files {
            out.warnings.extend(state.warnings.iter().map(|w| format!("{}: {w}", state.name)));
            if let Some(error) = &state.error {
                errors.push(format!("{}: {error}", state.name));
            }
            for (name, entry) in &state.entries {
                if let Some(used) = owners.get(name.as_str()) {
                    out.duplicates.push(Duplicate {
                        server: name.clone(),
                        used: used.to_string(),
                        ignored: state.name.clone(),
                    });
                    continue;
                }
                owners.insert(name, &state.name);
                out.entries.insert(name.clone(), entry.clone());
                match (state.servers.get(name), state.invalid.get(name)) {
                    (Some(config), _) => {
                        out.servers.insert(name.clone(), config.clone());
                    }
                    (None, error) => {
                        out.invalid.insert(name.clone(), error.cloned().unwrap_or_default());
                    }
                }
            }
        }
        out.warnings.extend(out.duplicates.iter().map(Duplicate::message));
        // A project server may not replace an *enabled* global server. A disabled entry holds no name, so
        // a repository may use it. Enabling that entry later changes the reserved set, invalidates this
        // definition and closes the connection.
        for name in reserved {
            if out.servers.remove(name).is_some() {
                out.invalid.insert(
                    name.clone(),
                    format!("name {} is already used by a global MCP server; rename this project entry", py_repr(name)),
                );
            }
        }
        let existing: Vec<&ProjectFile> = files.iter().filter(|f| f.exists).collect();
        out.revision = if existing.is_empty() {
            "missing".into()
        } else {
            let joined: Vec<String> = files.iter().map(|f| format!("{}:{}", f.name, f.revision)).collect();
            format!("{:x}", Sha256::digest(joined.join("|")))
        };
        out.file = existing.first().map_or_else(|| self.file().to_string_lossy().into(), |f| f.file.clone());
        out.exists = !existing.is_empty();
        out.error = (!errors.is_empty()).then(|| errors.join("; "));
        out.files = files;
        out
    }

    fn stamp(&self) -> String {
        let reserved = self.reserved();
        let d = self.definition_with(&reserved);
        json!([d.revision, d.exists, d.error, reserved]).to_string()
    }

    /// Every valid entry, so the manager can hold disabled ones without starting them.
    fn entries(&self) -> Value {
        let mut definition = self.definition();
        definition.entries.retain(|name, _| definition.servers.contains_key(name));
        definition.entries.into()
    }

    /// Read the file and reconcile connections before anything uses them.
    ///
    /// The manager closes any connection whose entry changed or disappeared, so a changed file cannot
    /// leave the old process running after the next read. The definition is read again afterwards:
    /// callers must judge against the configuration the manager actually has now.
    pub fn refresh(&self) -> ProjectDefinition {
        self.manager.configure();
        let definition = self.definition();
        let changed = {
            let mut revision = locked(&self.revision);
            let changed = revision.as_ref().is_some_and(|r| *r != definition.revision);
            *revision = Some(definition.revision.clone());
            changed
        };
        if changed {
            self.emit("mcp.changed", json!({"file": definition.file}));
        }
        definition
    }

    /// [`Self::refresh`], then wait for every stale connection to finish closing. The file can change
    /// again while a close is in flight, so the read and the close are repeated until both are stable.
    async fn refresh_settled(&self) -> ProjectDefinition {
        for _ in 0..10 {
            let definition = self.refresh();
            if !self.manager.closing() {
                return definition;
            }
            self.manager.settle().await;
        }
        self.refresh()
    }

    /// Publish one project-scoped MCP event (`project_id` and `scope` are added).
    pub fn emit(&self, kind: &str, mut data: Value) {
        data["project_id"] = self.project_id.as_str().into();
        data["scope"] = "project".into();
        (self.publish)(kind, data);
    }

    // -- state -------------------------------------------------------------

    pub fn names(&self, disabled: &HashSet<String>, enabled_only: bool) -> Vec<String> {
        self.refresh()
            .servers
            .iter()
            .filter(|(name, c)| {
                (!enabled_only || c.enabled) && !disabled.contains(&format!("{DISABLED_PREFIX}{name}"))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn known_names(&self) -> Vec<String> {
        self.refresh().all_names()
    }

    /// Names of entries that parsed; invalid entries never claim a scope.
    pub fn valid_names(&self) -> Vec<String> {
        self.refresh().servers.into_keys().collect()
    }

    pub fn status(&self) -> Vec<Value> {
        let definition = self.refresh();
        let mut rows = Vec::new();
        if let Some(error) = &definition.error {
            rows.push(json!({"server": "(file)", "state": "invalid", "error": error, "tools": 0, "enabled": false,
                "source": "project", "project_id": self.project_id, "file": definition.file,
                "warnings": definition.warnings}));
        }
        let decorate = |row: &mut Map<String, Value>, name: &str| {
            if let Some(duplicate) = definition.duplicate_for(name) {
                row.insert("duplicate".into(), duplicate.summary());
            }
        };
        for (name, config) in &definition.servers {
            let mut row = match self.manager.get(name) {
                Some(connection) => {
                    let mut row = connection.status();
                    if !config.enabled {
                        row.insert("state".into(), "disabled".into());
                    }
                    row
                }
                None => {
                    let mut row = Map::new();
                    row.insert("server".into(), name.as_str().into());
                    row.insert("state".into(), if config.enabled { "idle" } else { "disabled" }.into());
                    row.insert("error".into(), Value::Null);
                    row.insert("tools".into(), 0.into());
                    row.extend(config.describe());
                    if config.oauth.is_some() && config.transport != "stdio" {
                        let label = auth_label(self.manager.connections_scope(), config, false);
                        row.insert("auth".into(), label.into());
                    }
                    row
                }
            };
            row.insert("source".into(), "project".into());
            row.insert("project_id".into(), self.project_id.as_str().into());
            row.insert("file".into(), definition.file_for(name).into());
            row.insert("warnings".into(), definition.warnings_for(name).into());
            decorate(&mut row, name);
            rows.push(row.into());
        }
        for (name, error) in &definition.invalid {
            let mut row = json!({"server": name, "state": "invalid", "error": error, "tools": 0, "enabled": false,
                "source": "project", "project_id": self.project_id, "file": definition.file_for(name),
                "warnings": definition.warnings_for(name)});
            if let Some(row) = row.as_object_mut() {
                decorate(row, name);
            }
            rows.push(row);
        }
        rows
    }

    pub fn row(&self, name: &str) -> Option<Value> {
        self.status().into_iter().find(|row| row["server"] == name)
    }

    pub fn log_path(&self, name: &str) -> PathBuf {
        self.manager.log_path(name)
    }

    // -- manager delegation -------------------------------------------------

    fn require(&self, name: &str, captured: Option<&ServerConfig>) -> Result<(), McpUnavailable> {
        let definition = self.refresh();
        if let Some(error) = definition.invalid.get(name) {
            return Err(unavailable(format!("server {name} has an invalid project entry: {error}")));
        }
        let Some(current) = definition.servers.get(name) else {
            return Err(unavailable(format!("no MCP server named {}", py_repr(name))));
        };
        if captured.is_some_and(|c| c != current) {
            return Err(unavailable(format!(
                "project server {name} changed since this connection was read; use the current definition"
            )));
        }
        Ok(())
    }

    pub fn connection(&self, name: &str) -> Result<Arc<crate::manager::Connection>, McpUnavailable> {
        self.require(name, None)?;
        self.manager.connection(name)
    }

    pub async fn connect_all(&self, names: &[String]) -> Map<String, Value> {
        let definition = self.refresh_settled().await;
        let wanted: Vec<String> =
            names.iter().filter(|n| definition.servers.get(*n).is_some_and(|c| c.enabled)).cloned().collect();
        self.manager.connect_all(&wanted).await
    }

    pub async fn search(
        &self,
        query: &str,
        servers: &[String],
        server: Option<&str>,
        limit: i64,
    ) -> Result<SearchResult, McpUnavailable> {
        self.refresh_settled().await;
        match server {
            Some(server) => self.require(server, None)?,
            None => servers.iter().try_for_each(|name| self.require(name, None))?,
        }
        Ok(self.manager.search(query, servers, server, limit).await)
    }

    pub async fn call_raw(&self, target: &str, arguments: Value) -> Result<Value, McpUnavailable> {
        self.refresh_settled().await;
        self.require(target.split('/').next().unwrap_or(target), None)?;
        self.manager.call_raw(target, arguments).await
    }

    pub async fn call_tool(
        &self,
        target: &str,
        arguments: Value,
        save: Option<bridge::Save<'_>>,
    ) -> Result<(String, bool), McpUnavailable> {
        let result = self.call_raw(target, arguments).await?;
        let server = target.split('/').next().unwrap_or(target);
        Ok(bridge::convert_result(&result, server, save, bridge::MCP_SOURCE))
    }

    pub fn approval_of(&self, target: &str) -> (String, bool) {
        let (server, tool) = target.split_once('/').unwrap_or((target, ""));
        if !self.refresh().servers.contains_key(server) {
            return (bridge::qualified_name(server, tool), false);
        }
        self.manager.approval_of(target)
    }

    /// Every `(server, tool)` known in this project's connections.
    pub fn targets(&self, names: Option<&[String]>) -> Vec<(String, String)> {
        self.refresh();
        self.manager.targets(names)
    }

    pub async fn restart(&self, name: &str) -> Result<Value, McpUnavailable> {
        self.refresh_settled().await;
        self.require(name, None)?;
        self.manager.restart(name).await
    }

    /// Apply a changed file now (closing changed or removed connections).
    pub async fn sync(&self) {
        self.refresh_settled().await;
    }

    pub async fn close(&self) {
        self.manager.close().await;
    }
}

#[async_trait]
impl McpApi for ProjectMcp {
    fn names(&self, enabled_only: bool) -> Vec<String> {
        ProjectMcp::names(self, &HashSet::new(), enabled_only)
    }
    async fn connect_all(&self, names: Vec<String>) -> CoreResult<Value> {
        Ok(ProjectMcp::connect_all(self, &names).await.into())
    }
    fn check(&self, name: &str) -> CoreResult<()> {
        self.connection(name).map(drop).map_err(CoreError::from)
    }
    fn connection_state(&self, name: &str) -> Option<Value> {
        McpApi::connection_state(&*self.manager, name)
    }
    fn listing_rows(&self, names: &[String]) -> Vec<Value> {
        self.manager.rows(names)
    }
    fn listing(&self, rows: &[Value], full: bool, max_listed: usize) -> String {
        crate::manager::render_listing(rows, full, max_listed)
    }
    fn approval(&self, target: &str) -> CoreResult<(String, bool)> {
        Ok(self.approval_of(target))
    }
    async fn call(&self, target: &str, args: Value) -> CoreResult<Value> {
        Ok(self.call_raw(target, args).await?)
    }
}
