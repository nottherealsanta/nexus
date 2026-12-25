//! Single-file configuration primitives (PLAN.md A1).
//!
//! One file, and invalid keys are isolated rather than rejecting the entire config. The daemon exposes
//! this inventory through its configuration API.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use nx_base::compat::{is_py_space, py_strip};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{hooks, permissions, tomltext, url};

pub const CASCADE_URL_DEFAULT: &str = "http://100.96.162.55:8081/v1";
pub const CASCADE_MODEL_DEFAULT: &str = "/Users/santa/repos/voice-cascade-bench/minicpm5-mlx";
pub const CASCADE_BACKEND_DEFAULT: &str = "mlx";
pub const CASCADE_REASONING_EFFORT_DEFAULT: &str = "";

pub static CASCADE_EXTRA_BODY_DEFAULT: LazyLock<Value> =
    LazyLock::new(|| DEFAULTS["manager"]["cascade_extra_body"].clone());

pub const BROWSER_ENGINES: [&str; 4] = ["auto", "cef", "chrome-for-testing", "system"];
pub const DEFAULT_VOICE: &str = "default";
pub const VOICES: [&str; 26] = [
    DEFAULT_VOICE, "Zoey", "Juniper", "Everly", "Harper", "Hadley", "Delia", "Easton", "Micah", "Trevor", "Russell",
    "Preston", "Miles", "Maeve", "Freya", "Pippa", "Elodie-Rose", "Imogen", "Lottie", "Bryony", "Alfie", "Hugh",
    "Edwin", "Spencer", "Toby", "Teddy",
];
const PROVIDERS: [&str; 9] =
    ["codex", "claude", "grok", "copilot", "opencode", "openai", "groq", "nvidia", "opendesign"];
const WORKER_PROVIDERS: [&str; 2] = ["claude-code", "agy"];

pub const WAKE_ACK_MAX_ITEMS: usize = 10;
pub const WAKE_ACK_MAX_CHARS: usize = 40;
pub const MASK: &str = "********";

/// The effective default STT model: Cohere on Apple silicon, Parakeet elsewhere.
pub fn default_stt_model() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "mlx-community/cohere-transcribe-2.0-nano-8bit"
    } else {
        "moondream/parakeet-redux"
    }
}

fn machine_memory_bytes() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGE_SIZE)) };
    if pages > 0 && size > 0 { pages as u64 * size as u64 } else { 8 * 1024 * 1024 * 1024 }
}

static INVENTORY: LazyLock<Value> = LazyLock::new(|| {
    // Generated from config.py; only the machine-dependent values are filled in here.
    let mut value: Value = serde_json::from_str(include_str!("../assets/inventory.json")).unwrap_or_default();
    value["defaults"]["lsp"]["max_memory_mb"] = (machine_memory_bytes() / (4 * 1024 * 1024)).max(1).into();
    value["defaults"]["voice"]["stt_model"] = default_stt_model().into();
    value
});

/// Only settings whose semantics are already defined are exposed.
pub static DEFAULTS: LazyLock<Value> = LazyLock::new(|| INVENTORY["defaults"].clone());
pub static SCHEMA: LazyLock<Value> = LazyLock::new(|| INVENTORY["schema"].clone());

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file no longer matches the revision supplied by the caller.
    #[error("config revision changed")]
    Conflict,
    /// Python's `ValueError`.
    #[error("{0}")]
    Invalid(String),
    /// Python's `TypeError`.
    #[error("{0}")]
    Type(String),
    /// Python's `KeyError`: the missing name.
    #[error("{0}")]
    Missing(String),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Home(String),
}

impl From<ConfigError> for nx_types::CoreError {
    fn from(error: ConfigError) -> Self {
        let message = error.to_string();
        match error {
            ConfigError::Conflict => Self::conflict(message),
            ConfigError::Invalid(_) | ConfigError::Type(_) | ConfigError::Missing(_) => Self::Invalid(message),
            ConfigError::Io(_) | ConfigError::Home(_) => Self::Internal(message),
        }
    }
}

fn invalid(message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid(message.into())
}

pub(crate) fn nexus_home() -> Result<PathBuf, ConfigError> {
    nx_base::paths::home().map_err(|e| ConfigError::Home(e.to_string()))
}

fn extra_account(id: &str) -> bool {
    let Ok(home) = nexus_home() else { return false };
    let Ok(raw) = fs::read(home.join("accounts.json")) else { return false };
    let Ok(Value::Object(data)) = serde_json::from_slice::<Value>(&raw) else { return false };
    data.get(id).and_then(|e| e["base"].as_str()).is_some_and(|base| {
        PROVIDERS.contains(&base) && id.rsplit_once('-').is_some_and(|(b, n)| b == base && n.parse::<u32>().is_ok())
    })
}

/// `llmhub.hub.split_ref`: `None` for an unknown provider.
fn split_ref(reference: &str) -> Option<(&str, &str)> {
    let Some((mut provider, model)) = reference.split_once('/') else { return Some(("codex", reference)) };
    if provider == "claude-direct" {
        provider = "claude";
    }
    let known = PROVIDERS.contains(&provider) || WORKER_PROVIDERS.contains(&provider) || extra_account(provider);
    known.then_some((provider, model))
}

fn valid_url(value: &Value, schemes: [&str; 2]) -> bool {
    let Some(value) = value.as_str() else { return false };
    if value.is_empty() || value.chars().count() > 2048 || value.chars().any(is_py_space) {
        return false;
    }
    let Some(parts) = url::urlsplit(value) else { return false };
    let Ok(port) = parts.port() else { return false };
    let host = parts.hostname();
    if !schemes.contains(&parts.scheme.as_str()) || host.is_empty() {
        return false;
    }
    if parts.has_userinfo() || !parts.fragment.is_empty() {
        return false;
    }
    let name = host.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let address = host.bytes().all(|b| b.is_ascii_hexdigit() || b":.".contains(&b));
    (name || address) && port != Some(0)
}

/// Trim, drop empties, and cap wake acknowledgement phrases; `None` if the shape is invalid.
pub fn normalize_wake_acknowledgements(value: &Value) -> Option<Vec<String>> {
    let items: Vec<&str> = value.as_array()?.iter().map(Value::as_str).collect::<Option<_>>()?;
    Some(
        items
            .into_iter()
            .map(py_strip)
            .filter(|t| !t.is_empty())
            .map(|t| t.chars().take(WAKE_ACK_MAX_CHARS).collect())
            .take(WAKE_ACK_MAX_ITEMS)
            .collect(),
    )
}

fn slug(text: &str, extra: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.as_bytes().contains(&b))
}

fn model_ref(text: &str) -> bool {
    text.contains('/') && text == py_strip(text) && text.chars().count() <= 200
}

fn unique(items: &[Value]) -> bool {
    items.iter().enumerate().all(|(i, v)| !items[..i].contains(v))
}

fn int_in(value: &Value, low: i64, high: i64) -> bool {
    value.as_i64().is_some_and(|v| (low..=high).contains(&v))
}

fn repo(text: &str) -> bool {
    let word = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c));
    text.split_once('/').is_some_and(|(a, b)| word(a) && word(b))
}

fn tool_selector(name: &str) -> bool {
    let bare = name.strip_prefix("skill:").or_else(|| name.strip_prefix("mcp:")).unwrap_or(name);
    bare.starts_with(|c: char| c.is_ascii_alphanumeric())
        && bare.chars().count() <= 64
        && bare.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c))
}

fn valid(section: &str, key: &str, value: &Value) -> bool {
    let text = value.as_str();
    let one_of = |allowed: &[&str]| text.is_some_and(|t| allowed.contains(&t));
    let strings = || -> Option<Vec<&str>> { value.as_array()?.iter().map(Value::as_str).collect() };
    match (section, key) {
        ("wake", "acknowledgements") => normalize_wake_acknowledgements(value).is_some(),
        ("manager", "duplex_url") => valid_url(value, ["ws", "wss"]),
        ("manager", "cascade_url") => valid_url(value, ["http", "https"]),
        ("links", _) => one_of(&["nexus", "system"]),
        ("workers" | "zmx", "antigravity") => value.is_boolean(),
        ("workers" | "zmx", _) => one_of(&["sdk", "cli", "zmx"]),
        ("usage", _) => int_in(value, 1, 1440),
        ("agents", "efforts") => value.as_object().is_some_and(|agents| {
            agents.len() <= 200
                && agents.iter().all(|(name, by_model)| {
                    slug(name, "_-")
                        && by_model.as_object().is_some_and(|m| {
                            (1..=40).contains(&m.len())
                                && m.iter().all(|(r, effort)| {
                                    model_ref(r)
                                        && effort.as_str().is_some_and(|e| e.len() <= 20 && slug(e, "_-"))
                                })
                        })
                })
        }),
        ("agents", "models" | "fallbacks") => value.as_object().is_some_and(|agents| {
            agents.len() <= 200
                && agents.iter().all(|(name, refs)| {
                    slug(name, "_-")
                        && refs.as_array().is_some_and(|refs| {
                            (1..=20).contains(&refs.len())
                                && unique(refs)
                                && refs.iter().all(|r| {
                                    r.as_str().is_some_and(|r| {
                                        r.contains('/')
                                            && r == py_strip(r)
                                            && split_ref(r).is_some_and(|(_, m)| !py_strip(m).is_empty())
                                    })
                                })
                        })
                })
        }),
        ("ui", "favorite_models") => value.as_array().is_some_and(|a| {
            a.len() <= 200 && unique(a) && a.iter().all(|v| v.as_str().is_some_and(model_ref))
        }),
        ("ui", "time_format") => one_of(&["24h", "12h", "system"]),
        ("ui", "reduced_motion" | "onboarded") => value.is_boolean(),
        ("ui", _) => one_of(&["low", "medium", "high"]),
        ("context", "title_models") => {
            strings().is_some_and(|refs| refs.len() <= 20 && refs.iter().all(|r| split_ref(r).is_some()))
        }
        ("context", _) => int_in(value, 0, 100),
        ("sessions", "keep_cache_warm") => value.is_boolean(),
        ("sessions", _) => int_in(value, 0, 3650 * 86400),
        ("automations", "enabled") => value.is_boolean(),
        ("automations", _) => text.is_some_and(|t| t.chars().count() <= 200 && (t.is_empty() || t.contains('/'))),
        ("pwa", _) => value.is_boolean(),
        ("web", "search_url") => text.is_some_and(|t| {
            (t.starts_with("http://") || t.starts_with("https://")) && t.chars().count() <= 2048
        }),
        ("web", _) => value.is_number() && value.as_f64().is_some_and(|v| (1.0..=60.0).contains(&v)),
        ("defaults", "permission") => one_of(&["allow", "ask"]),
        ("defaults", _) => value.is_string(),
        ("manager", "enabled" | "live_warm" | "record_calls") => value.is_boolean(),
        ("manager", "cascade_model") => {
            text.is_some_and(|t| !t.is_empty() && t.chars().count() <= 200 && t == py_strip(t))
        }
        ("manager", "cascade_backend") => one_of(&["mlx", "llamacpp"]),
        ("manager", "cascade_reasoning_effort") => {
            one_of(&["", "none", "minimal", "low", "medium", "high", "xhigh", "max"])
        }
        ("manager", "cascade_extra_body") => value.as_object().is_some_and(|m| m.len() <= 100),
        ("manager", "model") => text.is_some_and(|t| {
            model_ref(t)
                && split_ref(t).is_some_and(|(p, m)| !py_strip(m).is_empty() && !WORKER_PROVIDERS.contains(&p))
        }),
        ("manager", "idle_episode_minutes") => int_in(value, 1, 1440),
        ("manager", "max_episode_tokens") => int_in(value, 2000, 200_000),
        ("manager", "proactive_interval_seconds") => int_in(value, 1, 600),
        ("manager", "effort") => one_of(&["low", "medium", "high", "xhigh"]),
        ("manager", "mode") => one_of(&["pipeline", "live", "duplex", "cascade"]),
        ("manager", "proactive") => one_of(&["off", "attention", "all"]),
        ("manager", "approvals") => one_of(&["spoken"]),
        ("manager", "talk") => one_of(&["tap"]),
        ("speech", "voice") => one_of(&VOICES),
        ("voice" | "speech", _) => text.is_some_and(repo),
        ("browser", "engine") => one_of(&BROWSER_ENGINES),
        ("browser", "user_browser" | "user_browser_path" | "user_browser_profile") => {
            text.is_some_and(|t| t.chars().count() <= 4096)
        }
        ("browser", _) => value.is_boolean(),
        ("mcp", "full_definitions") => value.is_boolean(),
        ("mcp", _) => int_in(value, 1, 1000),
        ("lsp", "enabled") => value.is_boolean(),
        ("lsp", "idle_minutes") => int_in(value, 1, 1440),
        ("lsp", "max_servers") => int_in(value, 1, 64),
        ("lsp", "max_memory_mb") => int_in(value, 1, 1_000_000),
        ("tools", "permission") => value.is_object() && permissions::parse_rules(value, false).1.is_empty(),
        ("tools", "shared_rust_builds") => value.is_boolean(),
        // A name only some projects define (a project user tool, skill or MCP server) is well formed here;
        // the runtime skips names a session's project does not have. Every built-in tool name is well formed.
        ("tools", "disabled") => strings().is_some_and(|names| names.into_iter().all(tool_selector)),
        _ => false,
    }
}

fn mask(value: &Value, secret: bool) -> Value {
    const SECRET: [&str; 7] = ["env", "headers", "api_key", "token", "password", "secret", "authorization"];
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| (k.clone(), mask(v, secret || SECRET.contains(&k.to_lowercase().as_str()))))
            .collect::<Map<_, _>>()
            .into(),
        Value::Array(items) => items.iter().map(|v| mask(v, secret)).collect(),
        Value::String(_) if secret => MASK.into(),
        other => other.clone(),
    }
}

fn restore(value: &Value, original: &Value) -> Result<Value, ConfigError> {
    Ok(match value {
        Value::String(s) if s == MASK => match original {
            Value::String(_) => original.clone(),
            _ => return Err(invalid("masked secret has no existing value")),
        },
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(k.clone(), restore(v, &original[k.as_str()])?);
            }
            out.into()
        }
        Value::Array(items) => {
            items.iter().enumerate().map(|(i, v)| restore(v, &original[i])).collect::<Result<Vec<_>, _>>()?.into()
        }
        other => other.clone(),
    })
}

fn toml_value(value: &toml_edit::Value) -> Value {
    use toml_edit::Value as T;
    match value {
        T::String(s) => s.value().as_str().into(),
        T::Integer(i) => (*i.value()).into(),
        T::Float(f) => serde_json::Number::from_f64(*f.value()).map_or(Value::Null, Value::Number),
        T::Boolean(b) => (*b.value()).into(),
        T::Datetime(d) => d.value().to_string().into(),
        T::Array(a) => a.iter().map(toml_value).collect(),
        T::InlineTable(t) => t.iter().map(|(k, v)| (k.to_string(), toml_value(v))).collect::<Map<_, _>>().into(),
    }
}

fn toml_table(table: &dyn toml_edit::TableLike) -> Value {
    let mut out = Map::new();
    for (key, item) in table.iter() {
        let value = match item {
            toml_edit::Item::None => continue,
            toml_edit::Item::Value(v) => toml_value(v),
            toml_edit::Item::Table(t) => toml_table(t),
            toml_edit::Item::ArrayOfTables(a) => a.iter().map(|t| toml_table(t)).collect(),
        };
        out.insert(key.to_string(), value);
    }
    out.into()
}

/// One parsed config file: its bytes, the plain values and why they could not be read.
pub(crate) struct Document {
    pub raw: Vec<u8>,
    pub text: String,
    pub data: Value,
    pub errors: Vec<String>,
}

fn parse(raw: Vec<u8>) -> Document {
    let parsed = std::str::from_utf8(&raw)
        .ok()
        .and_then(|text| Some((text.to_string(), text.parse::<toml_edit::DocumentMut>().ok()?)));
    match parsed {
        Some((text, doc)) => {
            let data = toml_table(doc.as_table());
            Document { raw, text, data, errors: Vec::new() }
        }
        None => Document {
            raw,
            text: String::new(),
            data: json!({}),
            errors: vec!["config file is not valid UTF-8 TOML".into()],
        },
    }
}

/// An ordered list of edits to a parsed file.
struct Editor {
    text: String,
}

impl Editor {
    fn data(&self) -> Value {
        parse(self.text.clone().into_bytes()).data
    }

    fn set(&mut self, path: &[&str], value: Option<&Value>, what: &str) -> Result<(), ConfigError> {
        let path: Vec<String> = path.iter().map(|s| s.to_string()).collect();
        let next = tomltext::set(&self.text, &path, value)
            .map_err(|()| invalid(format!("{what} cannot be represented in TOML")))?;
        // Never write a file that would not load again.
        if next.parse::<toml_edit::DocumentMut>().is_err() {
            return Err(invalid(format!("{what} cannot be represented in TOML")));
        }
        self.text = next;
        Ok(())
    }

    /// The table at `path`, `None` when missing; `message` when something else is there.
    fn table(&self, path: &[&str], message: &str) -> Result<Option<Value>, ConfigError> {
        let mut at = self.data();
        for key in path {
            match at.get(key) {
                None => return Ok(None),
                Some(value) if value.is_object() => at = value.clone(),
                Some(_) => return Err(ConfigError::Type(message.to_string())),
            }
        }
        Ok(Some(at))
    }
}

#[derive(Clone, Debug)]
pub struct ConfigFile {
    pub path: PathBuf,
}

impl ConfigFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `ConfigFile()`: `<home>/config.toml`.
    pub fn user() -> Result<Self, ConfigError> {
        Ok(Self::new(nexus_home()?.join("config.toml")))
    }

    pub(crate) fn document(&self) -> Result<Document, ConfigError> {
        match fs::read(&self.path) {
            Ok(raw) => Ok(parse(raw)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(parse(Vec::new())),
            Err(e) => Err(e.into()),
        }
    }

    /// `{"revision", "values", "defaults", "schema", "errors"}`.
    pub fn read(&self) -> Result<Value, ConfigError> {
        static CACHE: LazyLock<std::sync::Mutex<Option<(PathBuf, Vec<u8>, Arc<Value>)>>> = LazyLock::new(Default::default);
        let doc = self.document()?;
        // Validating model refs can consult accounts.json, so only files without them would be safe to
        // key on bytes alone; the computation is small, the cache covers the common repeated read.
        let cached = CACHE.lock().ok().and_then(|c| {
            c.as_ref().filter(|(p, raw, _)| *p == self.path && *raw == doc.raw).map(|(_, _, v)| v.clone())
        });
        if let Some(value) = cached {
            return Ok((*value).clone());
        }
        let value = compute(&doc);
        if let Ok(mut cache) = CACHE.lock() {
            *cache = Some((self.path.clone(), doc.raw, Arc::new(value.clone())));
        }
        Ok(value)
    }

    /// `(full_definitions, max_listed_tools)`; a wrong value falls back to its default.
    pub fn mcp_modes(&self) -> Result<(bool, i64), ConfigError> {
        let values = self.read()?;
        let mcp = &values["values"]["mcp"];
        Ok((mcp["full_definitions"].as_bool().unwrap_or(false), mcp["max_listed_tools"].as_i64().unwrap_or(25)))
    }

    fn servers(&self, section: &str) -> Result<Map<String, Value>, ConfigError> {
        Ok(self.document()?.data[section]["servers"].as_object().cloned().unwrap_or_default())
    }

    /// `[mcp.servers]` as plain values with secrets intact, for the daemon's own use (never served).
    pub fn mcp_servers(&self) -> Result<Map<String, Value>, ConfigError> {
        self.servers("mcp")
    }

    /// `[lsp.servers]` from the user's own config with values intact (never served).
    pub fn lsp_servers(&self) -> Result<Map<String, Value>, ConfigError> {
        self.servers("lsp")
    }

    fn editor(&self) -> Result<(Vec<u8>, Editor), ConfigError> {
        let doc = self.document()?;
        if !doc.errors.is_empty() {
            return Err(invalid("cannot edit invalid TOML"));
        }
        Ok((doc.raw, Editor { text: doc.text }))
    }

    /// Atomically replace the file (mode 0600).
    fn write(&self, text: &str) -> Result<(), ConfigError> {
        let parent = self.path.parent().unwrap_or(Path::new("."));
        nx_base::files::private_dir(parent).or_else(|e| if parent.is_dir() { Ok(()) } else { Err(e) })?;
        let temp = parent.join(format!(".config-{}.tmp", nx_base::ids::token_hex(6)));
        let result = nx_base::files::create_new(&temp, 0o600)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .and_then(|()| fs::rename(&temp, &self.path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        Ok(result?)
    }

    /// Add (`create`), replace or (entry `None`) remove one `[mcp.servers.<name>]` table.
    ///
    /// A `********` in a replacement keeps the stored secret, as in a PATCH. `Missing` when the server
    /// is missing and `Invalid` when an add names an existing one. The caller holds the config lock.
    pub fn edit_mcp_server(&self, name: &str, entry: Option<&Value>, create: bool) -> Result<(), ConfigError> {
        let (_, mut doc) = self.editor()?;
        doc.table(&["mcp"], "mcp must be a table")?;
        let servers = doc.table(&["mcp", "servers"], "mcp.servers must be a table")?.unwrap_or_else(|| json!({}));
        let old = servers.get(name);
        if create && old.is_some() {
            return Err(invalid(format!("an MCP server named {name} already exists")));
        }
        if !create && old.is_none() {
            return Err(ConfigError::Missing(name.to_string()));
        }
        let what = format!("MCP server {name}");
        match entry {
            None => doc.set(&["mcp", "servers", name], None, &what)?,
            Some(entry) => {
                let entry = restore(entry, old.unwrap_or(&json!({})))?;
                doc.set(&["mcp", "servers", name], Some(&entry), &what)?;
            }
        }
        self.write(&doc.text)
    }

    /// Write only `[lsp.servers.<language>] enabled`. The caller holds the config lock.
    pub fn set_lsp_server_enabled(&self, language: &str, enabled: bool) -> Result<Value, ConfigError> {
        let (_, mut doc) = self.editor()?;
        let message = format!("lsp.servers.{language} must be a table");
        doc.table(&["lsp", "servers", language], &message)?;
        doc.set(&["lsp", "servers", language, "enabled"], Some(&enabled.into()), &message)?;
        self.write(&doc.text)?;
        self.read()
    }

    /// Set and unset `section.key` paths if the file still has `revision`; `set_values` keeps its order.
    pub fn patch(
        &self,
        revision: &str,
        set_values: &Map<String, Value>,
        unset: &[String],
    ) -> Result<Value, ConfigError> {
        let doc = self.document()?;
        if hex_sha256(&doc.raw) != revision {
            return Err(ConfigError::Conflict);
        }
        if !doc.errors.is_empty() {
            return Err(invalid("cannot edit invalid TOML"));
        }
        // The `[zmx]` spelling is an alias: both clients' paths write the canonical `[workers]` table.
        let mut values = Map::new();
        for (path, value) in set_values {
            values.insert(canonical(path), value.clone());
        }
        let unset: Vec<String> = unset.iter().map(|p| canonical(p)).collect();
        let mcp = match values.shift_remove("mcp.servers").filter(|v| !v.is_null()) {
            Some(value) => {
                if !value.as_object().is_some_and(|m| m.values().all(Value::is_object)) {
                    return Err(invalid("mcp.servers: expected named server objects"));
                }
                Some(restore(&value, &doc.data["mcp"]["servers"])?)
            }
            None => None,
        };
        let known = |path: &str| -> Option<(String, String)> {
            let (section, key) = path.split_once('.')?;
            DEFAULTS.get(section)?.get(key)?;
            Some((section.to_string(), key.to_string()))
        };
        for (path, value) in values.iter_mut() {
            if path == "wake.acknowledgements" {
                *value = normalize_wake_acknowledgements(value)
                    .ok_or_else(|| invalid("invalid setting: wake.acknowledgements"))?
                    .into();
            }
            if path == "manager.mode" && !["duplex", "live", "cascade"].iter().any(|m| value == m) {
                return Err(invalid("invalid setting: manager.mode"));
            }
            if path == "workers.claude_backend" && value != "sdk" {
                return Err(invalid("PTY · Claude Code external workers are no longer available"));
            }
            if !known(path).is_some_and(|(s, k)| valid(&s, &k, value)) {
                return Err(invalid(format!("invalid setting: {path}")));
            }
        }
        if let Some(path) = unset.iter().find(|p| known(p).is_none()) {
            return Err(invalid(format!("invalid setting: {path}")));
        }
        let mut editor = Editor { text: doc.text };
        for (path, value) in &values {
            let Some((section, key)) = known(path) else { continue };
            editor.table(&[&section], &format!("{section}: expected a table"))?;
            editor.set(&[&section, &key], Some(value), path)?;
        }
        for path in &unset {
            let Some((section, key)) = known(path) else { continue };
            let sections: &[&str] = if section == "workers" { &["workers", "zmx"] } else { &[section.as_str()] };
            for section in sections {
                if editor.data()[*section].get(&key).is_some() {
                    editor.set(&[section, &key], None, path)?;
                }
            }
        }
        if let Some(mcp) = mcp {
            editor.set(&["mcp", "servers"], Some(&mcp), "mcp.servers")?;
        }
        self.write(&editor.text)?;
        self.read()
    }
}

fn canonical(path: &str) -> String {
    match path.split_once('.') {
        Some(("zmx", key)) => format!("workers.{key}"),
        _ => path.to_string(),
    }
}

fn hex_sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn compute(doc: &Document) -> Value {
    let data = &doc.data;
    let mut errors = doc.errors.clone();
    let mut values = DEFAULTS.clone();
    let empty = Map::new();
    for (section, keys) in DEFAULTS.as_object().unwrap_or(&empty) {
        let table = match data.get(section) {
            None => continue,
            Some(Value::Object(table)) => table,
            Some(_) => {
                errors.push(format!("{section}: expected a table"));
                continue;
            }
        };
        let legacy: &[&str] = match section.as_str() {
            "browser" => &["use_my_chrome", "always_allow_chrome"],
            "manager" => &["lfm_warm"],
            "mcp" | "lsp" => &["servers"],
            _ => &[],
        };
        for unknown in table.keys() {
            if keys.get(unknown).is_none() && !legacy.contains(&unknown.as_str()) {
                errors.push(format!("{section}.{unknown}: unknown setting"));
            }
        }
        for (key, default) in keys.as_object().unwrap_or(&empty) {
            let Some(value) = table.get(key) else { continue };
            match (section.as_str(), key.as_str()) {
                // Valid rules still apply when one is wrong: a typo must not drop a deny rule.
                ("tools", "permission") => {
                    let problems = if value.is_object() {
                        permissions::parse_rules(value, false).1
                    } else {
                        vec!["expected a table".into()]
                    };
                    errors.extend(problems.into_iter().map(|p| format!("tools.permission: {p}")));
                    if value.is_object() {
                        values[section][key] = value.clone();
                    }
                }
                ("wake", "acknowledgements") => match normalize_wake_acknowledgements(value) {
                    Some(phrases) => values[section][key] = phrases.into(),
                    None => errors.push(format!("{section}.{key}: invalid value")),
                },
                ("manager", "mode") if value == "lfm" => {
                    tracing::warn!("manager.mode = \"lfm\" is no longer supported; using {default}");
                    values[section][key] = default.clone();
                }
                _ if valid(section, key, value) => values[section][key] = value.clone(),
                _ => errors.push(format!("{section}.{key}: invalid value")),
            }
        }
    }
    if let Some(browser) = data["browser"].as_object()
        && !browser.contains_key("always_allow_user")
        && let Some(old) = browser.get("always_allow_chrome").or_else(|| browser.get("use_my_chrome"))
        && old.is_boolean()
    {
        values["browser"]["always_allow_user"] = old.clone();
    }
    // `[workers]` is canonical; `[zmx]` is its alias. A key written in the canonical table wins, and the
    // alias projection keeps older clients seeing the value they understand.
    for key in ["claude_backend", "antigravity"] {
        let mut value = if data["workers"].get(key).is_some() {
            values["workers"][key].clone()
        } else if data["zmx"].get(key).is_some() {
            values["zmx"][key].clone()
        } else {
            DEFAULTS["workers"][key].clone()
        };
        if key == "claude_backend" {
            if value == "zmx" {
                value = "cli".into();
            }
            values["zmx"][key] = if value == "cli" { "zmx".into() } else { value.clone() };
        } else {
            values["zmx"][key] = value.clone();
        }
        values["workers"][key] = value;
    }
    for section in ["mcp", "lsp"] {
        let servers = match data.get(section) {
            None => Some(json!({})),
            Some(Value::Object(table)) => match table.get("servers") {
                None => Some(json!({})),
                Some(servers) => servers.is_object().then(|| servers.clone()),
            },
            Some(_) => None,
        };
        match servers {
            Some(servers) => values[section]["servers"] = mask(&servers, false),
            None => errors.push(format!("{section}.servers: expected a table")),
        }
    }
    match data.get("hooks") {
        Some(table) if !table.is_object() => errors.push("hooks: expected a table".into()),
        table => {
            let table = table.cloned().unwrap_or_else(|| json!({}));
            errors.extend(hooks::parse_hooks(&table).1);
            values["hooks"] = table;
        }
    }
    if values["manager"]["mode"] == "pipeline" {
        values["manager"]["mode"] = "duplex".into();
    }
    json!({"revision": hex_sha256(&doc.raw), "values": values, "defaults": *DEFAULTS, "schema": *SCHEMA, "errors": errors})
}

/// Import the supported MCP wrapper maps, retaining each dialect's entry.
pub fn import_mcp(path: &Path, config: Option<&ConfigFile>) -> Result<Vec<String>, ConfigError> {
    let source: Value = serde_json::from_slice(&fs::read(path)?).map_err(|e| invalid(e.to_string()))?;
    let Some(source) = source.as_object() else {
        return Err(ConfigError::Type("MCP document must be an object".into()));
    };
    let mut entries = Map::new();
    for wrapper in ["servers", "mcpServers", "mcp", "context_servers"] {
        let Some(servers) = source.get(wrapper) else { continue };
        let Some(servers) = servers.as_object() else {
            return Err(ConfigError::Type(format!("{wrapper} must be an object")));
        };
        for (name, entry) in servers {
            if entries.contains_key(name) {
                return Err(invalid(format!("duplicate MCP server: {name}")));
            }
            if name.is_empty() || !entry.is_object() {
                return Err(invalid("MCP server entries must be named objects"));
            }
            entries.insert(name.clone(), entry.clone());
        }
    }
    if entries.is_empty() {
        return Err(invalid("no MCP servers found"));
    }
    let config = match config {
        Some(config) => config.clone(),
        None => ConfigFile::user()?,
    };
    let (raw, mut doc) = config.editor()?;
    doc.table(&["mcp"], "mcp must be a table")?;
    doc.table(&["mcp", "servers"], "mcp.servers must be a table")?;
    for (name, entry) in &entries {
        if doc.data()["mcp"]["servers"].get(name).is_some() {
            return Err(invalid(format!("MCP server already exists: {name}")));
        }
        doc.set(&["mcp", "servers", name], Some(entry), &format!("MCP server {name}"))?;
    }
    if config.document()?.raw != raw {
        return Err(ConfigError::Conflict);
    }
    config.write(&doc.text)?;
    Ok(entries.keys().cloned().collect())
}
