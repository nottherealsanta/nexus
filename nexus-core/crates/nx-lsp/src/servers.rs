//! The language-server table.
//!
//! Only the user's own Nexus config (`$NEXUS10_HOME/config.toml`) may name a server command. Project files are
//! never read. Built-in entries are Python (`ty server`) and Rust (`rust-analyzer`); users can override them or
//! add their own languages under `[lsp.servers.<language>]`.

use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nx_base::executables;
use serde_json::{Map, Value, json};

use crate::client::resolve;

const READY_MODES: [&str; 3] = ["immediate", "server_status", "progress"];

pub fn rust_analyzer_options() -> Value {
    json!({
        "cargo": {"buildScripts": {"enable": false}, "extraArgs": ["--locked"]},
        "procMacro": {"enable": false},
        "checkOnSave": false,
    })
}

pub const TY_INSTALL: &str = "curl -LsSf https://astral.sh/ty/install.sh | sh";
pub const RUST_ANALYZER_INSTALL: &str = "rustup component add rust-analyzer";

/// The user's configuration, as `ConfigFile` reads it. Both calls may block on the file.
pub trait LspConfig: Send + Sync {
    /// `config.read()["values"]["lsp"]`; an error text when the file cannot be read.
    fn lsp_values(&self) -> Result<Value, String>;
    /// `[lsp.servers]` with values intact (never served).
    fn lsp_servers(&self) -> Map<String, Value>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerSpec {
    pub language: String,
    pub command: Vec<String>,
    pub extensions: Vec<String>,
    pub root_markers: Vec<String>,
    pub initialization_options: Map<String, Value>,
    pub settings: Map<String, Value>,
    pub env: Vec<(String, String)>,
    pub ready: String,
    pub enabled: bool,
    pub install_command: String,
    pub idle_minutes: Option<f64>,
    pub builtin: bool,
}

fn builtin_specs() -> Vec<ServerSpec> {
    let strings = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let python = ServerSpec {
        language: "python".into(),
        command: strings(&["ty", "server"]),
        extensions: strings(&[".py", ".pyi"]),
        root_markers: strings(&["ty.toml", "pyproject.toml"]),
        initialization_options: Map::new(),
        settings: Map::new(),
        env: Vec::new(),
        ready: "immediate".into(),
        enabled: true,
        install_command: TY_INSTALL.into(),
        idle_minutes: Some(10.0),
        builtin: true,
    };
    let rust = ServerSpec {
        language: "rust".into(),
        command: strings(&["rust-analyzer"]),
        extensions: strings(&[".rs"]),
        root_markers: strings(&["Cargo.toml"]),
        initialization_options: rust_analyzer_options().as_object().cloned().unwrap_or_default(),
        ready: "server_status".into(),
        install_command: RUST_ANALYZER_INSTALL.into(),
        idle_minutes: Some(5.0),
        ..python.clone()
    };
    vec![python, rust]
}

#[derive(Clone, Debug)]
pub struct LanguageTable {
    pub enabled: bool,
    pub idle_minutes: i64,
    pub max_servers: i64,
    pub max_memory_mb: i64,
    /// In table order.
    pub specs: Vec<ServerSpec>,
    pub errors: Vec<String>,
}

impl LanguageTable {
    pub fn spec(&self, language: &str) -> Option<&ServerSpec> {
        self.specs.iter().find(|spec| spec.language == language)
    }
}

fn string_list(value: &Value, nonempty: bool) -> Option<Vec<String>> {
    let items = value.as_array()?;
    if nonempty && items.is_empty() {
        return None;
    }
    items.iter().map(|item| item.as_str().filter(|s| !s.is_empty()).map(str::to_owned)).collect()
}

fn merge_spec(language: &str, base: Option<&ServerSpec>, raw: &Value) -> Option<ServerSpec> {
    let raw = raw.as_object()?;
    let list = |key: &str, nonempty: bool, fallback: Option<&Vec<String>>| match raw.get(key) {
        Some(value) => string_list(value, nonempty),
        None => fallback.cloned(),
    };
    let table = |key: &str, fallback: Option<&Map<String, Value>>| match raw.get(key) {
        Some(value) => value.as_object().cloned(),
        None => Some(fallback.cloned().unwrap_or_default()),
    };
    let command = list("command", true, base.map(|b| &b.command))?;
    let extensions = list("extensions", false, base.map(|b| &b.extensions))?;
    if !extensions.iter().all(|item| item.starts_with('.')) {
        return None;
    }
    let root_markers = list("root_markers", false, base.map(|b| &b.root_markers))?;
    let env = match raw.get("env") {
        Some(value) => value
            .as_object()?
            .iter()
            .map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect::<Option<Vec<_>>>()?,
        None => base.map(|b| b.env.clone()).unwrap_or_default(),
    };
    let ready = match raw.get("ready") {
        Some(value) => value.as_str()?.to_owned(),
        None => base.map_or_else(|| "immediate".into(), |b| b.ready.clone()),
    };
    if !READY_MODES.contains(&ready.as_str()) {
        return None;
    }
    let enabled = match raw.get("enabled") {
        Some(value) => value.as_bool()?,
        None => base.is_none_or(|b| b.enabled),
    };
    let install_command = match raw.get("install_command") {
        Some(value) => value.as_str()?.to_owned(),
        None => base.map(|b| b.install_command.clone()).unwrap_or_default(),
    };
    let idle_minutes = match raw.get("idle_minutes") {
        Some(Value::Null) => None,
        Some(value) => Some(value.as_f64().filter(|idle| *idle > 0.0)?),
        None => base.and_then(|b| b.idle_minutes),
    };
    Some(ServerSpec {
        language: language.to_owned(),
        command,
        extensions: extensions.iter().map(|e| e.to_lowercase()).collect(),
        root_markers,
        initialization_options: table("initialization_options", base.map(|b| &b.initialization_options))?,
        settings: table("settings", base.map(|b| &b.settings))?,
        env,
        ready,
        enabled,
        install_command,
        idle_minutes,
        builtin: base.is_some_and(|b| b.builtin),
    })
}

#[allow(clippy::unnecessary_cast)] // c_long is narrower on 32-bit
fn quarter_of_memory_mb() -> i64 {
    // SAFETY: sysconf only reads system limits.
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGE_SIZE)) };
    if pages < 0 || size < 0 {
        return 2048;
    }
    (pages as i64).saturating_mul(size as i64).checked_div(4 * 1024 * 1024).map_or(2048, |mb| mb.max(1))
}

/// Build the table from the user's config; invalid entries are skipped and named in errors. Blocking.
pub fn load_table(config: &dyn LspConfig) -> Result<LanguageTable, String> {
    let values = config.lsp_values()?;
    let number = |key: &str, default: i64| values[key].as_i64().unwrap_or(default);
    let enabled = values["enabled"].as_bool().unwrap_or(false);
    let idle_minutes = number("idle_minutes", 10);
    let max_servers = number("max_servers", 6);
    let mut max_memory_mb = number("max_memory_mb", 0);
    if max_memory_mb <= 0 {
        max_memory_mb = quarter_of_memory_mb();
    }
    let user = config.lsp_servers();
    let mut specs = Vec::new();
    let mut errors = Vec::new();
    for base in builtin_specs() {
        let merged = match user.get(&base.language) {
            Some(raw) if raw.is_object() => merge_spec(&base.language, Some(&base), raw).unwrap_or_else(|| {
                errors.push(format!("lsp.servers.{}: invalid entry", base.language));
                base.clone()
            }),
            _ => base,
        };
        specs.push(merged);
    }
    for (language, raw) in &user {
        if specs.iter().any(|spec| &spec.language == language) {
            continue;
        }
        if matches!(language.as_str(), "" | "." | "..") || language.contains('/') {
            errors.push("lsp.servers: invalid language name".into());
            continue;
        }
        match merge_spec(language, None, raw) {
            Some(spec) => specs.push(spec),
            None => errors.push(format!("lsp.servers.{language}: invalid entry")),
        }
    }
    // The global idle_minutes setting overrides the defaults when the user changed it (Rust defaults to 5).
    for spec in &mut specs {
        if idle_minutes != 10 || spec.idle_minutes.is_none() {
            spec.idle_minutes = Some(idle_minutes as f64);
        }
    }
    Ok(LanguageTable { enabled, idle_minutes, max_servers, max_memory_mb, specs, errors })
}

/// Python's `Path.suffix.lower()`.
pub(crate) fn suffix(path: &Path) -> String {
    path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

pub fn language_for_path<'a>(table: &'a LanguageTable, path: &Path, language: Option<&str>) -> Option<&'a ServerSpec> {
    if let Some(language) = language {
        return table.spec(language);
    }
    let suffix = suffix(path);
    table.specs.iter().find(|spec| spec.extensions.contains(&suffix))
}

pub(crate) fn has_marker(directory: &Path, markers: &[String]) -> bool {
    markers.iter().any(|marker| directory.join(marker).exists())
}

/// Nearest directory above the file with a root marker; Rust uses the owning Cargo workspace. Blocking.
pub fn find_root(spec: &ServerSpec, path: &Path) -> PathBuf {
    let file_path = resolve(path);
    let start = match file_path.parent() {
        Some(parent) if !file_path.is_dir() => parent.to_path_buf(),
        _ => file_path.clone(),
    };
    if spec.language == "rust"
        && let Some(root) = cargo_workspace_root(&start)
    {
        return root;
    }
    start.ancestors().find(|d| has_marker(d, &spec.root_markers)).map_or_else(|| start.clone(), Path::to_path_buf)
}

fn cargo_workspace_root(start: &Path) -> Option<PathBuf> {
    let mut nearest = None;
    for directory in start.ancestors() {
        let manifest = directory.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        nearest.get_or_insert_with(|| directory.to_path_buf());
        let workspace = std::fs::read_to_string(&manifest)
            .ok()
            .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok())
            .is_some_and(|doc| doc.get("workspace").is_some_and(toml_edit::Item::is_table_like));
        if workspace {
            return Some(directory.to_path_buf());
        }
    }
    nearest
}

/// For a Git worktree without its own .venv, the main checkout's .venv if present.
pub fn main_checkout_venv(root: &Path) -> Option<PathBuf> {
    if root.join(".venv").is_dir() {
        return Some(root.join(".venv"));
    }
    let git_file = root.join(".git");
    if !git_file.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(git_file).ok()?;
    let mut gitdir = PathBuf::from(content.trim().strip_prefix("gitdir:")?.trim());
    if !gitdir.is_absolute() {
        gitdir = resolve(&root.join(gitdir));
    }
    let commondir = gitdir.join("commondir");
    let main_git = if commondir.is_file() {
        resolve(&gitdir.join(std::fs::read_to_string(commondir).ok()?.trim()))
    } else {
        gitdir.parent()?.parent()?.to_path_buf()
    };
    let candidate = main_git.parent()?.join(".venv");
    candidate.is_dir().then_some(candidate)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

fn is_rustup_proxy(path: &Path, rustup: Option<&Path>) -> bool {
    if rustup.is_some_and(|rustup| same_file(path, rustup)) {
        return true;
    }
    let resolved = resolve(path);
    let cargo_bin = resolve(&nx_base::paths::user_home().join(".cargo").join("bin"));
    resolved.parent() == Some(cargo_bin.as_path()) && resolved.file_name().is_some_and(|n| n == "rust-analyzer")
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn rustup_which(rustup: &Path) -> Option<PathBuf> {
    let mut child = Command::new(rustup)
        .args(["which", "rust-analyzer"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    let candidate = PathBuf::from(output.trim().lines().last()?.trim());
    executable(&candidate).then_some(candidate)
}

fn resolve_now(command: &[String], root: Option<&Path>, language: &str) -> Result<PathBuf, String> {
    let Some(name) = command.first() else { return Err("empty command".into()) };
    let mut path = if Path::new(name).is_absolute() {
        executable(Path::new(name)).then(|| PathBuf::from(name))
    } else {
        executables::find(name)
    };
    if language == "rust" && Path::new(name).file_name().is_some_and(|n| n == "rust-analyzer") {
        let rustup = executables::find("rustup");
        match rustup.as_deref().and_then(rustup_which) {
            Some(which) => path = Some(which),
            None => path = path.filter(|p| !is_rustup_proxy(p, rustup.as_deref())),
        }
        if path.is_none() {
            return Err("rust-analyzer is not installed (rustup which rust-analyzer failed)".into());
        }
    }
    let Some(path) = path else {
        return Err(format!("{name} was not found on PATH or in the usual install folders"));
    };
    if let Some(root) = root {
        let (resolved, root) = (resolve(&path), resolve(root));
        if resolved.starts_with(&root) {
            return Err(format!("refused: {} is inside the project root {}", path.display(), root.display()));
        }
    }
    if executables::version(&path).is_none() {
        return Err(format!("{} did not answer --version", path.display()));
    }
    Ok(path)
}

/// Find and version-check the executable off the event loop: the path, or why it is unavailable.
pub async fn resolve_executable(spec: &ServerSpec, root: Option<&Path>) -> Result<PathBuf, String> {
    let (command, root, language) = (spec.command.clone(), root.map(Path::to_path_buf), spec.language.clone());
    tokio::task::spawn_blocking(move || resolve_now(&command, root.as_deref(), &language))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
}

pub fn install_command_for(language: &str, path: Option<&Path>) -> String {
    match language {
        "python" => TY_INSTALL.into(),
        "rust" => RUST_ANALYZER_INSTALL.into(),
        _ => path
            .and_then(Path::file_name)
            .map(|name| executables::install_command(&name.to_string_lossy()))
            .unwrap_or_default(),
    }
}
