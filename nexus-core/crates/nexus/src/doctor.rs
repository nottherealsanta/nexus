//! `nexus doctor`: what is wrong with this install, in one list (`doctor.py`).
//!
//! Each check returns a row `{name, status, detail}` with status `ok`, `warn` or `fail`. A `fail` makes the
//! command exit 1; a `warn` is something optional that is missing. Checks never start the daemon, load a model
//! or download anything.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

pub type Row = Map<String, Value>;

pub const CATALOG_STALE_S: f64 = 7.0 * 24.0 * 3600.0;
pub const AGY_ACP_MIN_VERSION: (u64, u64, u64) = (1, 5, 0);

fn row(name: &str, status: &str, detail: impl Into<String>) -> Row {
    let mut r = Map::new();
    r.insert("name".into(), Value::String(name.into()));
    r.insert("status".into(), Value::String(status.into()));
    r.insert("detail".into(), Value::String(detail.into()));
    r
}

pub fn row_name(r: &Row) -> &str {
    r.get("name").and_then(Value::as_str).unwrap_or("")
}

pub fn row_status(r: &Row) -> &str {
    r.get("status").and_then(Value::as_str).unwrap_or("")
}

pub fn row_detail(r: &Row) -> &str {
    r.get("detail").and_then(Value::as_str).unwrap_or("")
}

fn fingerprint_cache() -> Option<PathBuf> {
    nx_base::paths::home().ok().map(|home| home.join("cache").join("source-fingerprint.json"))
}

/// Hash of the running Core binary: a daemon started from other code differs.
///
/// (Python hashes `nexus/**/*.py`; the Rust Core is one binary, so its own executable is the source of truth.)
/// Hashing the binary is cached in the Nexus home, keyed on path, mtime and size.
pub fn source_fingerprint() -> String {
    let exe = std::env::current_exe().ok();
    let Some(exe) = exe else { return String::new() };
    let Ok(meta) = std::fs::metadata(&exe) else { return String::new() };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let signature = sha256_hex(format!("{}:{mtime}:{}", exe.display(), meta.len()).as_bytes());
    let cache = fingerprint_cache();
    if let Some(cache) = &cache
        && let Ok(text) = std::fs::read_to_string(cache)
        && let Ok(Value::Object(saved)) = nx_base::json::loads(&text)
        && saved.get("signature").and_then(Value::as_str) == Some(signature.as_str())
        && let Some(found) = saved.get("fingerprint").and_then(Value::as_str)
    {
        return found.to_string();
    }
    let mut digest = Vec::new();
    if let Ok(mut file) = std::fs::File::open(&exe) {
        let mut buffer = [0u8; 65536];
        loop {
            match file.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => digest.extend_from_slice(&buffer[..n]),
            }
        }
    }
    let fingerprint = sha256_hex(&digest);
    let fingerprint = fingerprint.chars().take(16).collect::<String>();
    if let Some(cache) = &cache
        && let Some(parent) = cache.parent()
        && parent.parent().is_some_and(Path::is_dir)
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().mode(0o700).recursive(true).create(parent);
        let temp = cache.with_file_name(format!(
            "{}.{}.tmp",
            cache.file_name().and_then(|n| n.to_str()).unwrap_or("source-fingerprint.json"),
            std::process::id()
        ));
        let mut record = Map::new();
        record.insert("signature".into(), Value::String(signature));
        record.insert("fingerprint".into(), Value::String(fingerprint.clone()));
        if std::fs::write(&temp, nx_base::json::dumps(&Value::Object(record))).is_ok() {
            let _ = std::fs::rename(&temp, cache);
        }
    }
    fingerprint
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `_get(found, path)`: one GET to the daemon named by `daemon.json`.
fn get(found: &Value, path: &str) -> Result<Value, String> {
    let base = found.get("url").and_then(Value::as_str).ok_or_else(|| "daemon.json has no url".to_string())?;
    let token = found.get("token").and_then(Value::as_str).unwrap_or("");
    let mut headers: Vec<(String, String)> = Vec::new();
    if !token.is_empty() {
        headers.push(("authorization".into(), format!("Bearer {token}")));
    }
    let (status, body) = crate::daemon::http_get(&format!("{base}{path}"), &headers, Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    nx_base::json::loads(&body).map_err(|e| e.to_string())
}

pub fn check_daemon(found: Option<&Value>) -> Row {
    check_daemon_with(found, get)
}

/// `check_daemon` with the HTTP fetch supplied (tests replace it).
pub fn check_daemon_with(found: Option<&Value>, fetch: impl FnOnce(&Value, &str) -> Result<Value, String>) -> Row {
    let Some(found) = found else {
        return row("daemon", "warn", "not running (`nexus daemon start`)");
    };
    let info = match fetch(found, "/api/info") {
        Ok(info) => info,
        Err(exc) => {
            return row(
                "daemon",
                "fail",
                format!("{} answered badly: {exc}", found.get("url").and_then(Value::as_str).unwrap_or("")),
            );
        }
    };
    let running = info.get("code").and_then(Value::as_str).unwrap_or("").to_string();
    let disk = source_fingerprint();
    let url = found.get("url").and_then(Value::as_str).unwrap_or("");
    let pid = info.get("pid").map(|p| p.to_string()).unwrap_or_else(|| "?".into());
    let version = info.get("version").and_then(Value::as_str).unwrap_or("");
    let where_ = format!("{url} pid {pid} v{version}");
    if running != disk {
        return row(
            "daemon",
            "fail",
            format!("{where_} runs other code than the checkout (restart: `nexus daemon stop`)"),
        );
    }
    row("daemon", "ok", format!("{where_}, code {disk}"))
}

pub fn check_sign_ins() -> Row {
    let live = match nx_llm::hub::connected(&[]) {
        Ok(ids) => ids,
        Err(exc) => return row("sign-ins", "fail", exc.message),
    };
    let mut labels: Vec<String> = Vec::new();
    for pid in live {
        if pid == "mock" {
            continue;
        }
        let label = match nx_llm::accounts::get(&pid) {
            Ok(Some(account)) => account.label,
            Ok(None) => pid,
            Err(exc) => return row("sign-ins", "fail", exc.message),
        };
        labels.push(label);
    }
    if labels.is_empty() {
        let first = nx_llm::providers::table().first().map(|p| p.id).unwrap_or("codex");
        return row("sign-ins", "fail", format!("no provider connected (`nexus login {first}`)"));
    }
    row("sign-ins", "ok", labels.join(", "))
}

pub fn check_catalog() -> Row {
    let Some(path) = nx_llm::catalog::cache_path() else {
        return row("catalog", "warn", "no models.dev cache yet; the next `nexus models` downloads it");
    };
    if !path.exists() {
        return row("catalog", "warn", "no models.dev cache yet; the next `nexus models` downloads it");
    }
    let age = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| nx_base::time::now() - d.as_secs_f64())
        .unwrap_or(0.0);
    let text = format!("models.dev cache {} h old", (age / 3600.0) as i64);
    row("catalog", if age > CATALOG_STALE_S { "warn" } else { "ok" }, text)
}

pub fn check_config() -> Row {
    let config = match nx_config::ConfigFile::user() {
        Ok(c) => c,
        Err(exc) => return row("config", "fail", exc.to_string()),
    };
    let read = match config.read() {
        Ok(v) => v,
        Err(exc) => return row("config", "fail", exc.to_string()),
    };
    let errors: Vec<String> = read
        .get("errors")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if !errors.is_empty() {
        let mut detail = errors.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
        if errors.len() > 3 {
            detail.push_str(&format!(" (+{} more)", errors.len() - 3));
        }
        return row("config", "fail", detail);
    }
    row("config", "ok", config.path.display().to_string())
}

pub fn check_agents() -> Row {
    let found = match nx_config::agents::load(None) {
        Ok(found) => found,
        Err(exc) => return row("agents", "fail", exc.to_string()),
    };
    let config = match nx_config::ConfigFile::user().and_then(|c| c.read()) {
        Ok(v) => v,
        Err(exc) => return row("agents", "fail", exc.to_string()),
    };
    let settings = config.pointer("/values/agents");
    let pools: std::collections::HashMap<String, Vec<String>> = settings
        .and_then(|s| s.get("models"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_array()
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                            .unwrap_or_default(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let mut notes: Vec<String> = Vec::new();
    for agent in &found.agents {
        let name = &agent.name;
        let names = found.unset_delegates(agent, &pools);
        if !names.is_empty() {
            notes.push(format!("{name}: {} have no model and run on its model", names.join(", ")));
        }
    }
    let mut stale: Vec<String> = Vec::new();
    for key in ["models", "fallbacks"] {
        if let Some(map) = settings.and_then(|s| s.get(key)).and_then(Value::as_object) {
            for name in map.keys() {
                if found.find(name).is_none() && !stale.contains(name) {
                    stale.push(name.clone());
                }
            }
        }
    }
    stale.sort();
    if !stale.is_empty() {
        notes.push(format!(
            "[agents] lists unknown agent{} {} (ignored unless a project defines it)",
            if stale.len() > 1 { "s" } else { "" },
            stale.join(", ")
        ));
    }
    if notes.is_empty() {
        let mut names: Vec<&str> = found.agents.iter().map(|a| a.name.as_str()).collect();
        names.sort_unstable();
        row("agents", "ok", names.join(", "))
    } else {
        row("agents", "warn", notes.join("; "))
    }
}

pub async fn check_containers() -> Row {
    let service = nx_tools::searchservice::service();
    let found = service.runtime_status().await;
    let kind = found.get("kind").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("no container runtime");
    let state = found.get("state").and_then(Value::as_str).unwrap_or("");
    let detail = found.get("detail").and_then(Value::as_str).unwrap_or("");
    row(
        "containers",
        if state == "ready" { "ok" } else { "warn" },
        format!("{kind}: {state}{}", if !detail.is_empty() { format!("; {detail}") } else { String::new() }),
    )
}

pub async fn check_search() -> Row {
    let service = nx_tools::searchservice::service();
    let found = service.current().await;
    let state = found.get("state").and_then(Value::as_str).unwrap_or("");
    let url = found.get("url").and_then(Value::as_str).unwrap_or("");
    if state == "running" {
        return row("search", "ok", url);
    }
    let detail = found.get("detail").and_then(Value::as_str).unwrap_or("");
    row(
        "search",
        "warn",
        format!(
            "{state} at {url}{}",
            if !detail.is_empty() {
                format!(": {detail}")
            } else {
                " (web_search is off until the user starts it)".into()
            }
        ),
    )
}

pub fn check_firecrawl() -> Row {
    let found = nx_tools::firecrawl::status();
    let state = found.get("state").and_then(Value::as_str).unwrap_or("");
    let version = found.get("version").and_then(Value::as_str);
    let path = found.get("path").and_then(Value::as_str).unwrap_or("");
    let detail = found.get("detail").and_then(Value::as_str);
    if state == "ready" {
        return row(
            "firecrawl",
            if detail.is_none() { "ok" } else { "warn" },
            format!("{} ({path}){}", version.unwrap_or("?"), detail.map(|d| format!("; {d}")).unwrap_or_default()),
        );
    }
    row("firecrawl", "warn", format!("{} (the firecrawl tool is off)", detail.unwrap_or("")))
}

pub fn check_browser() -> Row {
    let config = match nx_config::ConfigFile::user().and_then(|c| c.read()) {
        Ok(v) => v,
        Err(exc) => return row("browser", "fail", exc.to_string()),
    };
    let always = config.pointer("/values/browser/always_allow_user").and_then(Value::as_bool).unwrap_or(false);
    let text = |key: &str, default: &str| {
        config.pointer(&format!("/values/browser/{key}")).and_then(Value::as_str).unwrap_or(default).to_string()
    };
    let settings = nx_browser::discovery::BrowserSettings {
        engine: text("engine", "auto"),
        user_browser: text("user_browser", "chrome"),
        user_browser_path: text("user_browser_path", ""),
        user_browser_profile: text("user_browser_profile", "default"),
    };
    let home = match nx_base::paths::home() {
        Ok(home) => home,
        Err(exc) => return row("browser", "fail", exc.to_string()),
    };
    let dirs = nx_browser::install::Dirs::new(home);
    let needed = nx_browser::discovery::requirements(&dirs, &settings, always);
    let problems: Vec<String> = needed
        .get("problems")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if !problems.is_empty() {
        return row("browser", "warn", problems.join("; "));
    }
    let chrome = match needed.get("chrome").filter(|c| !c.is_null()) {
        Some(chrome) => format!(
            "your Chrome ({}) {}, remote debugging must be on",
            chrome.get("path").and_then(Value::as_str).unwrap_or(""),
            if always { "always allowed" } else { "per session" }
        ),
        None => "your Chrome not installed".into(),
    };
    let browser = needed.get("browser");
    let name = browser.and_then(|b| b.get("name")).and_then(Value::as_str).unwrap_or("");
    let path = browser.and_then(|b| b.get("path")).and_then(Value::as_str).unwrap_or("");
    let uvx = needed.get("uvx").and_then(Value::as_str).unwrap_or("");
    row("browser", "ok", format!("{name} ({path}), own profile; {chrome}; uvx {uvx}"))
}

pub fn check_mcp(found: Option<&Value>) -> Row {
    let Some(found) = found else {
        return row("mcp", "warn", "daemon not running, servers not checked");
    };
    let body = match get(found, "/api/mcp") {
        Ok(body) => body,
        Err(exc) => return row("mcp", "fail", exc),
    };
    let Some(servers) = body.get("servers").and_then(Value::as_array) else {
        return row("mcp", "fail", "no servers in the answer");
    };
    let mut bad: Vec<String> = Vec::new();
    for server in servers {
        let state = server.get("state").and_then(Value::as_str).unwrap_or("");
        if state == "failed" || state == "invalid" {
            bad.push(format!(
                "{} ({state}: {})",
                server.get("server").and_then(Value::as_str).unwrap_or(""),
                server.get("error").and_then(Value::as_str).unwrap_or("?")
            ));
        }
    }
    if !bad.is_empty() {
        return row("mcp", "fail", bad.join("; "));
    }
    row("mcp", "ok", if servers.is_empty() { "none configured".into() } else { format!("{} server(s)", servers.len()) })
}

pub fn check_lsp(found: Option<&Value>) -> Vec<Row> {
    let Some(found) = found else {
        return vec![row("lsp", "warn", "daemon not running, servers not checked")];
    };
    let body = match get(found, "/api/lsp") {
        Ok(body) => body,
        Err(exc) => return vec![row("lsp", "fail", exc)],
    };
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
        return vec![row("lsp", "fail", "no enabled flag")];
    };
    let Some(servers) = body.get("servers").and_then(Value::as_array) else {
        return vec![row("lsp", "fail", "no servers")];
    };
    let config_errors: Vec<&Value> = servers.iter().filter(|s| s.get("language").is_none_or(Value::is_null)).collect();
    if !config_errors.is_empty() {
        return config_errors
            .iter()
            .map(|s| row("lsp", "fail", s.get("reason").and_then(Value::as_str).unwrap_or("")))
            .collect();
    }
    if !enabled {
        return vec![row("lsp", "ok", "off")];
    }
    let mut rows = Vec::new();
    for server in servers {
        let state = server.get("state").and_then(Value::as_str).unwrap_or("");
        let mut facts: Vec<String> = vec![
            state.to_string(),
            if server.get("enabled").and_then(Value::as_bool).unwrap_or(false) {
                "enabled".into()
            } else {
                "switched off".into()
            },
        ];
        if let Some(pid) = server.get("pid").filter(|v| !v.is_null()) {
            facts.push(format!("pid {pid}"));
        }
        if let Some(memory) = server.get("memory_mb").filter(|v| !v.is_null()) {
            facts.push(format!("{memory} MB"));
        }
        let mut roots: Vec<String> = server
            .get("roots")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if roots.is_empty()
            && let Some(root) = server.get("root").and_then(Value::as_str)
        {
            roots.push(root.to_string());
        }
        if !roots.is_empty() {
            facts.push(roots.join(", "));
        }
        if let Some(name) = server.get("server").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            facts.push(name.to_string());
        }
        if let Some(reason) = server.get("reason").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            facts.push(reason.to_string());
        }
        if state == "not_installed"
            && let Some(command) = server.get("install_command").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            facts.push(format!("install: {command}"));
        }
        let level = if state == "failed" {
            "fail"
        } else if state == "not_installed" {
            "warn"
        } else {
            "ok"
        };
        let language = server.get("language").and_then(Value::as_str).unwrap_or("");
        rows.push(row(&format!("lsp {language}"), level, facts.join("; ")));
    }
    rows
}

pub fn check_voice() -> Vec<Row> {
    let config = match nx_config::ConfigFile::user().and_then(|c| c.read()) {
        Ok(v) => v,
        Err(exc) => return vec![row("voice", "fail", exc.to_string())],
    };
    let stt_repo = config
        .pointer("/values/voice/stt_model")
        .and_then(Value::as_str)
        .unwrap_or(nx_config::config::default_stt_model())
        .to_string();
    let tts_repo = config
        .pointer("/values/speech/tts_model")
        .and_then(Value::as_str)
        .unwrap_or("gradium/phonon-40m-en")
        .to_string();
    let interpreter = nx_base::sidecar::sidecar_python().unwrap_or_else(|_| PathBuf::from("python3"));
    let found = nx_voice::status::status(&interpreter, &stt_repo, &tts_repo);
    let mut rows = Vec::new();
    if let Some(entries) = found.as_object() {
        for (name, entry) in entries {
            let state = entry.get("state").and_then(Value::as_str).unwrap_or("");
            let level = if state == "ready" {
                "ok"
            } else if state == "error" {
                "fail"
            } else {
                "warn"
            };
            let detail = format!(
                "{state} ({}){}",
                entry.get("repo").and_then(Value::as_str).unwrap_or(""),
                entry
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|e| !e.is_empty())
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default()
            );
            rows.push(row(&format!("voice {name}"), level, detail));
            let cache_ok = state == "ready" || state == "runtime_missing";
            rows.push(row(
                &format!("hf cache {name}"),
                if cache_ok { "ok" } else { "warn" },
                format!(
                    "{}{}",
                    entry.get("cache_path").and_then(Value::as_str).unwrap_or(""),
                    if cache_ok { String::new() } else { format!(" ({state})") }
                ),
            ));
        }
    }
    rows
}

pub fn check_rg() -> Row {
    match nx_base::executables::find("rg") {
        Some(path) => row("rg", "ok", path.display().to_string()),
        None => row("rg", "warn", "not installed; grep falls back to a slower scan"),
    }
}

pub async fn check_zmx() -> Vec<Row> {
    let antigravity = {
        let value = nx_config::ConfigFile::user().and_then(|c| c.read()).ok();
        let on =
            value.as_ref().and_then(|v| v.pointer("/values/zmx/antigravity")).and_then(Value::as_bool).unwrap_or(false);
        move || on
    };
    let cli = |pid: &str| -> Option<PathBuf> {
        let env_name = if pid == "claude-code" { "NEXUS10_CLAUDE_CLI" } else { "NEXUS10_AGY_CLI" };
        match std::env::var(env_name).ok().filter(|s| !s.is_empty()) {
            Some(found) => Some(PathBuf::from(found)),
            None => nx_base::executables::find(if pid == "claude-code" { "claude" } else { "agy" }),
        }
    };
    let registry = nx_workers::registry::Registry::new(antigravity, cli);
    let mut rows: Vec<Row> = Vec::new();
    for pid in nx_workers::registry::IDS {
        if pid == "claude-code" {
            continue;
        }
        let label = nx_workers::label(pid).unwrap_or(pid);
        if !registry.enabled(pid) {
            rows.push(row(&format!("workers {pid}"), "ok", format!("{label}: off (no CLI probed)")));
            continue;
        }
        let Some(path) = registry.cli_path(pid) else {
            rows.push(row(
                &format!("workers {pid}"),
                "fail",
                format!(
                    "{label}: switched on but the CLI is not installed{}",
                    if pid == "agy" { " (`agy` or `$NEXUS10_AGY_CLI`)" } else { " (`claude`)" }
                ),
            ));
            continue;
        };
        let executable = path.display().to_string();
        let result = match nx_workers::antigravity::AntigravityAcpWorker::new(&executable, None) {
            Ok(worker) => match worker.preflight().await {
                Ok(version) => {
                    let parts: Vec<u64> = version.split('.').filter_map(|p| p.parse().ok()).collect();
                    let triple = (
                        parts.first().copied().unwrap_or(0),
                        parts.get(1).copied().unwrap_or(0),
                        parts.get(2).copied().unwrap_or(0),
                    );
                    if triple < AGY_ACP_MIN_VERSION {
                        Err(format!(
                            "version {version} predates ACP (`agy acp`); agy {}.{}.{} or newer is required (upgrade \
                             with `agy update`)",
                            AGY_ACP_MIN_VERSION.0, AGY_ACP_MIN_VERSION.1, AGY_ACP_MIN_VERSION.2
                        ))
                    } else {
                        Ok(format!(
                            "{label}: {executable} version {version}, ACP v1 stdio (`agy acp`); sign-in not verified \
                             (run `agy acp --login`)"
                        ))
                    }
                }
                Err(exc) => Err(exc.to_string()),
            },
            Err(exc) => Err(exc.to_string()),
        };
        match result {
            Ok(detail) => rows.push(row(&format!("workers {pid}"), "ok", detail)),
            Err(detail) => {
                rows.push(row(&format!("workers {pid}"), "fail", format!("{label}: {executable}: {detail}")))
            }
        }
    }
    let records = nx_workers::records::Records::new(nx_base::paths::home().unwrap_or_default());
    let live = records.orphans();
    if !live.is_empty() {
        let listed = live
            .iter()
            .map(|r| {
                format!(
                    "{} pid {} ({})",
                    r.get("provider").and_then(Value::as_str).unwrap_or("?"),
                    r.get("pid").map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
                    r.get("directory").and_then(Value::as_str).unwrap_or("?")
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        rows.push(row(
            "workers processes",
            "warn",
            format!("{listed} still running after Nexus; stop on request with `nexus workers clean`"),
        ));
    }
    rows
}

pub fn check_disk() -> Row {
    let measured = nx_files::diskspace::measure(None);
    let free = measured.get("free_bytes").and_then(Value::as_u64);
    let state = nx_files::diskspace::classify(free, None);
    let mut volumes = measured
        .get("volumes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|v| {
                    format!(
                        "{} {}: {} free",
                        v.get("name").and_then(Value::as_str).unwrap_or(""),
                        v.get("path").and_then(Value::as_str).unwrap_or(""),
                        nx_files::diskspace::format_bytes(v.get("free_bytes").and_then(Value::as_u64))
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    if state == "ok" {
        return row("disk", "ok", volumes);
    }
    let folders = nx_files::diskspace::scan_build_folders(20);
    if !folders.is_empty() {
        let listed = folders
            .iter()
            .map(|item| {
                format!(
                    "{} ({})",
                    item.get("path").and_then(Value::as_str).unwrap_or(""),
                    nx_files::diskspace::format_bytes(item.get("bytes").and_then(Value::as_u64))
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        volumes.push_str(&format!("; largest Nexus build folders: {listed}"));
    }
    row(
        "disk",
        if state == "critical" { "fail" } else { "warn" },
        format!("{volumes} (remove with `rm -rf ~/.cargo/build/nexus-*`)"),
    )
}

pub fn check_rust_builds() -> Vec<Row> {
    let found = nx_files::cargo_env::folders();
    if found.is_empty() {
        return Vec::new();
    }
    let mut total: u64 = 0;
    for folder in &found {
        let mut stack = vec![folder.clone()];
        while let Some(path) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&path) else { continue };
            for entry in entries.flatten() {
                let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    stack.push(entry.path());
                } else if meta.is_file() {
                    total += meta.len();
                }
            }
        }
    }
    let size = if total >= 1 << 30 {
        format!("{:.1} GiB", total as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0} MiB", total as f64 / (1u64 << 20) as f64)
    };
    let cargo_home = nx_files::cargo_env::cargo_home();
    vec![row(
        "rust builds",
        "ok",
        format!(
            "{} shared build folder(s) under {}, {size}; remove with `rm -rf {}/{}*` (rebuilt on the next cargo build)",
            found.len(),
            cargo_home.join("build").display(),
            cargo_home.join("build").display(),
            nx_files::cargo_env::PREFIX
        ),
    )]
}

pub async fn run() -> Vec<Row> {
    let found = crate::daemon::discover();
    let mut rows = vec![
        check_daemon(found.as_ref()),
        check_sign_ins(),
        check_catalog(),
        check_config(),
        check_agents(),
        check_containers().await,
        check_search().await,
        check_firecrawl(),
        check_browser(),
        check_mcp(found.as_ref()),
    ];
    rows.extend(check_lsp(found.as_ref()));
    rows.extend(check_voice());
    rows.push(check_rg());
    rows.extend(check_zmx().await);
    rows.push(check_disk());
    rows.extend(check_rust_builds());
    rows
}

pub const RELEASES_URL: &str = "https://api.github.com/repos/nottherealsanta/nexus/releases/latest";

/// `0.10.0.dev0` sorts before `0.10.0`; anything else non-numeric is ignored.
pub fn version_key(text: &str) -> (Vec<i64>, i32) {
    let lowered = text.trim_start_matches('v').to_lowercase();
    let (core, dev) = match lowered.split_once("dev") {
        Some((core, _)) => (core.to_string(), true),
        None => (lowered.clone(), false),
    };
    let numbers: Vec<i64> = core
        .replace('-', ".")
        .split('.')
        .filter(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|part| part.parse().ok())
        .collect();
    (numbers, if dev { 0 } else { 1 })
}

fn release_report(current: &str, latest: Option<&str>, url: Option<&str>, state: &str, detail: String) -> Value {
    let mut out = Map::new();
    out.insert("current".into(), Value::String(current.to_string()));
    out.insert("latest".into(), latest.map_or(Value::Null, |l| Value::String(l.to_string())));
    if let Some(url) = url {
        out.insert("url".into(), Value::String(url.to_string()));
    }
    out.insert("state".into(), Value::String(state.to_string()));
    out.insert("detail".into(), Value::String(detail));
    Value::Object(out)
}

/// The report for a GitHub answer: `status` is the HTTP status, `body` the text for a 200.
pub fn release_outcome(current: &str, status: u16, body: Result<&str, String>) -> (Value, Option<Value>) {
    if status == 404 {
        return (release_report(current, None, None, "none", "no release has been published yet".into()), None);
    }
    if status != 200 {
        return (release_report(current, None, None, "unknown", format!("GitHub answered HTTP {status}")), None);
    }
    let text = match body {
        Ok(text) => text,
        Err(exc) => {
            return (release_report(current, None, None, "unknown", format!("could not reach GitHub: {exc}")), None);
        }
    };
    let release = match nx_base::json::loads(text) {
        Ok(value) => value,
        Err(exc) => {
            return (
                release_report(current, None, None, "unknown", format!("GitHub sent an unreadable release: {exc}")),
                None,
            );
        }
    };
    let Value::Object(object) = &release else {
        return (release_report(current, None, None, "unknown", "GitHub sent an unexpected release".into()), None);
    };
    let tag = match object.get("tag_name") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let latest = tag.trim_start_matches('v').to_string();
    let newer = version_key(&latest) > version_key(current);
    let url = object.get("html_url").and_then(Value::as_str);
    let report = release_report(
        current,
        Some(&latest),
        url,
        if newer { "available" } else { "current" },
        if newer { format!("{latest} is available") } else { format!("{current} is the latest release") },
    );
    (report, Some(release))
}

fn release_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder().user_agent(nx_base::net::DEFAULT_USER_AGENT).timeout(Duration::from_secs(10)).build()
}

/// Compare with the latest GitHub release and return the report plus the release itself.
pub async fn check_release(current: &str) -> (Value, Option<Value>) {
    let client = match release_client() {
        Ok(client) => client,
        Err(error) => {
            return (release_report(current, None, None, "unknown", format!("could not reach GitHub: {error}")), None);
        }
    };
    let response = client.get(RELEASES_URL).header("accept", "application/vnd.github+json").send().await;
    let response = match response {
        Ok(r) => r,
        Err(exc) => {
            return (release_report(current, None, None, "unknown", format!("could not reach GitHub: {exc}")), None);
        }
    };
    let status = response.status().as_u16();
    if status != 200 {
        return release_outcome(current, status, Ok(""));
    }
    let body = match response.text().await {
        Ok(text) => Ok(text),
        Err(error) => Err(error.to_string()),
    };
    match &body {
        Ok(text) => release_outcome(current, status, Ok(text.as_str())),
        Err(error) => release_outcome(current, status, Err(error.clone())),
    }
}

/// Compare with the latest GitHub release. Reports only; never installs.
pub async fn update_check(current: &str) -> Value {
    check_release(current).await.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Scratch, lock};
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn dev_version_sorts_before_its_release() {
        assert!(version_key("0.10.0.dev0") < version_key("0.10.0"));
        assert!(version_key("0.10.0") < version_key("v0.10.1"));
        assert!(version_key("v0.10.1") < version_key("0.11.0"));
    }

    #[test]
    fn update_check_reports_each_outcome() {
        assert_eq!(release_outcome("0.10.0.dev0", 404, Ok("")).0["state"], "none");
        assert_eq!(release_outcome("0.10.0.dev0", 500, Ok("")).0["state"], "unknown");
        assert_eq!(
            release_outcome("0.10.0.dev0", 200, Ok("{\"tag_name\": \"v0.10.0\", \"html_url\": \"u\"}")).0["state"],
            "available"
        );
        assert_eq!(release_outcome("0.10.0.dev0", 200, Ok("{\"tag_name\": \"v0.9.0\"}")).0["state"], "current");
        assert_eq!(release_outcome("0.10.0", 200, Err("offline".into())).0["state"], "unknown");
    }

    #[test]
    fn check_release_gives_the_updater_the_exact_tag() {
        let body = "{\"tag_name\": \"v0.10.0\", \"html_url\": \"u\", \"assets\": [{\"name\": \"install.sh\"}]}";
        let (report, release) = release_outcome("0.9.0", 200, Ok(body));
        assert_eq!(report["state"], "available");
        assert_eq!(report["latest"], "0.10.0");
        let release = release.unwrap();
        assert_eq!(release["tag_name"], "v0.10.0");
        assert_eq!(release["assets"][0]["name"], "install.sh");
    }

    #[test]
    fn daemon_row_flags_other_code() {
        let found = json!({"url": "http://x", "token": "t"});
        let stale = check_daemon_with(Some(&found), |_, _| Ok(json!({"pid": 1, "version": "v", "code": "stale"})));
        assert_eq!(stale["status"], "fail");
        let disk = source_fingerprint();
        let good = check_daemon_with(Some(&found), |_, _| Ok(json!({"pid": 1, "version": "v", "code": disk})));
        assert_eq!(good["status"], "ok");
        assert_eq!(check_daemon(None)["status"], "warn");
    }

    #[test]
    fn config_errors_fail_the_row() {
        let _guard = lock();
        let scratch = Scratch::new(&[]);
        std::fs::create_dir_all(scratch.home()).unwrap();
        std::fs::set_permissions(scratch.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(scratch.home().join("config.toml"), "[ui]\nbogus = 1\n").unwrap();
        let row = check_config();
        assert_eq!(row["status"], "fail");
        assert!(row["detail"].as_str().unwrap().contains("bogus"), "{:?}", row["detail"]);
    }
}

#[cfg(test)]
mod user_agent_tests {
    use super::*;

    #[tokio::test]
    async fn release_check_names_itself() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut stream = listener.accept().unwrap().0;
            let mut head = Vec::new();
            let mut chunk = [0; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                head.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            String::from_utf8(head).unwrap()
        });
        let _ = release_client().unwrap().get(url).send().await;
        assert!(server.join().unwrap().contains("user-agent: python-httpx/0.28.1\r\n"));
    }
}
