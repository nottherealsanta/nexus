//! Risk classification for Manager tool calls.
//!
//! The Manager asks before risky actions only: deleting or overwriting data, sending messages, spending or moving
//! money, publishing or pushing, and unlocking or security devices. This is a pattern check, not a sandbox: shell
//! parsing handles quotes, compound commands, wrappers and command substitutions, but it cannot evaluate variables,
//! aliases, scripts or arbitrary programs. Unparseable shell that contains a risky command word is treated as risky.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

/// The categories that need a spoken confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RiskKind {
    Delete,
    Overwrite,
    Message,
    Money,
    Publish,
    Security,
    /// Downloaded or decoded text would be run by an interpreter.
    Execute,
    /// A permission rule or unconditional built-in check would ask the user.
    Permission,
}

/// A risky action with a short, speakable reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Risk {
    pub kind: RiskKind,
    pub reason: String,
}

/// Paths the assessment resolves relative targets against.
#[derive(Debug, Clone, Copy)]
pub struct RiskContext<'a> {
    pub cwd: &'a Path,
    pub home: &'a Path,
}

/// A risky call stored with the asked agent, waiting for the asking agent's conversation to confirm it.
#[derive(Debug, Clone, PartialEq)]
pub struct Forwarded {
    pub asked_agent: String,
    pub asked_confirmation: String,
    pub description: String,
    pub chain: Vec<String>,
    pub turn_id: Option<String>,
}

/// A stored ask that a tainted conversation must have the user confirm before it starts.
#[derive(Debug, Clone, PartialEq)]
pub struct AskPending {
    pub target_id: String,
    pub target_name: String,
    pub request: String,
    pub user_words: String,
    pub user_source: String,
    pub user_via: Option<String>,
}

/// A risky call waiting for the user's confirmation.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub tool: String,
    pub args: Value,
    pub risk: Risk,
    pub utterance: u64,
    /// The turn that stored this call (asked turns bridge back to the asker).
    pub origin_turn: Option<String>,
    /// The local turn in which this pending entry was created.
    pub created_turn: Option<String>,
    /// The request path when an asked turn stored this call.
    pub chain: Vec<String>,
    /// True when a risky call was stopped in an asked turn; only the asking conversation may confirm it.
    pub asked: bool,
    /// Present on the asking agent's own pending entry for a confirmation asked by another agent.
    pub forwarded: Option<Forwarded>,
    /// Present on the asking agent's own pending entry for an ask from a tainted conversation.
    pub ask: Option<AskPending>,
    pub heard: String,
}

/// Assess one tool call.
pub fn assess(tool: &str, args: &Value, ctx: &RiskContext) -> Option<Risk> {
    match tool {
        "bash" => args.get("command").and_then(Value::as_str).and_then(|command| assess_shell(command, ctx, 0)),
        "write" => assess_write(args, ctx),
        "patch" => assess_patch(args, ctx),
        "edit" => assess_edit(args, ctx),
        "mcp_call" => assess_mcp(args),
        "browser_exec" => assess_browser(args),
        _ => None,
    }
}

/// Assess one `mcp_call` with the runtime's read-only annotation, when it has one.
pub fn assess_mcp_call(args: &Value, read_only: bool) -> Option<Risk> {
    if read_only {
        return None;
    }
    assess_mcp(args)
}

fn risk(kind: RiskKind, reason: impl Into<String>) -> Risk {
    Risk { kind, reason: reason.into() }
}

// ---------------------------------------------------------------------------
// Confirmations

/// Pending risky calls, kept in memory until confirmed or abandoned.
#[derive(Debug, Clone, Default)]
pub struct Confirmations {
    pending: Vec<(String, Pending)>,
}

impl Confirmations {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a risky call and return its short id. An identical pending call returns the same id and refreshes
    /// its utterance, so it is not stale and needs a yes after the new question.
    pub fn request(&mut self, tool: &str, args: &Value, risk: Risk, utterance: u64) -> String {
        self.request_for_turn(tool, args, risk, utterance, None, &[], false, "")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_for_turn(
        &mut self,
        tool: &str,
        args: &Value,
        risk: Risk,
        utterance: u64,
        turn_id: Option<&str>,
        chain: &[String],
        asked: bool,
        heard: &str,
    ) -> String {
        let duplicate = |p: &Pending| {
            p.tool == tool
                && p.args == *args
                && p.forwarded.is_none()
                && if asked { p.asked && p.origin_turn.as_deref() == turn_id } else { !p.asked }
        };
        if let Some((id, pending)) = self.pending.iter_mut().find(|(_, p)| duplicate(p)) {
            pending.utterance = utterance;
            if !heard.is_empty() {
                pending.heard = heard.to_owned();
            }
            return id.clone();
        }
        let base = short_id(tool, args);
        let mut id = base.clone();
        let mut n = 1;
        while self.pending.iter().any(|(existing, _)| *existing == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        self.pending.push((
            id.clone(),
            Pending {
                tool: tool.to_owned(),
                args: args.clone(),
                risk,
                utterance,
                origin_turn: turn_id.map(str::to_owned),
                created_turn: turn_id.map(str::to_owned),
                chain: chain.to_vec(),
                asked,
                forwarded: None,
                ask: None,
                heard: heard.to_owned(),
            },
        ));
        id
    }

    /// Register the asking agent's own pending entry for a confirmation asked by another agent.
    #[allow(clippy::too_many_arguments)]
    pub fn request_forwarded(
        &mut self,
        tool: &str,
        risk: Risk,
        utterance: u64,
        heard: &str,
        forwarded: Forwarded,
        created_turn: Option<&str>,
        asked: bool,
    ) -> String {
        let base = short_id(
            "ask_agent",
            &serde_json::json!({"agent": forwarded.asked_agent, "id": forwarded.asked_confirmation}),
        );
        let mut id = base.clone();
        let mut n = 1;
        while self.pending.iter().any(|(existing, _)| *existing == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        let chain = forwarded.chain.clone();
        self.pending.push((
            id.clone(),
            Pending {
                tool: tool.to_owned(),
                args: Value::Null,
                risk,
                utterance,
                origin_turn: forwarded.turn_id.clone(),
                created_turn: created_turn.map(str::to_owned),
                chain,
                asked,
                forwarded: Some(forwarded),
                ask: None,
                heard: heard.to_owned(),
            },
        ));
        id
    }

    /// Register the asking agent's pending confirmation for an ask from a tainted conversation.
    #[allow(clippy::too_many_arguments)]
    pub fn request_ask(
        &mut self,
        utterance: u64,
        turn_id: Option<&str>,
        chain: &[String],
        heard: &str,
        ask: AskPending,
        risk: Risk,
        asked: bool,
    ) -> (String, String) {
        let args = serde_json::json!({"agent": ask.target_id, "request": ask.request});
        let base = short_id("ask_agent", &args);
        let mut id = base.clone();
        let mut n = 1;
        while self.pending.iter().any(|(existing, _)| *existing == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        let description = format!("{} will be asked to: \"{}\"", ask.target_name, ask.request);
        self.pending.push((
            id.clone(),
            Pending {
                tool: "ask_agent".to_owned(),
                args,
                risk,
                utterance,
                origin_turn: turn_id.map(str::to_owned),
                created_turn: turn_id.map(str::to_owned),
                chain: chain.to_vec(),
                asked,
                forwarded: None,
                ask: Some(ask),
                heard: heard.to_owned(),
            },
        ));
        (id, description)
    }

    /// Update the utterance a confirmation counts from when its question is actually delivered to the asking agent.
    pub fn refresh_delivery(&mut self, ids: &[String], utterance: u64, heard: &str) {
        for id in ids {
            if let Some((_, pending)) = self.pending.iter_mut().find(|(key, _)| key == id) {
                pending.utterance = utterance;
                if !heard.is_empty() {
                    pending.heard = heard.to_owned();
                }
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&Pending> {
        self.pending.iter().find(|(key, _)| key == id).map(|(_, pending)| pending)
    }

    /// Drop one pending confirmation without running it.
    pub fn remove(&mut self, id: &str) -> Option<Pending> {
        let index = self.pending.iter().position(|(key, _)| key == id)?;
        Some(self.pending.remove(index).1)
    }

    /// Drop pending confirmations asked at `utterance`, returning their ids.
    pub fn discard_asked_at(&mut self, utterance: u64) -> Vec<String> {
        self.discard_asked_at_pending(utterance).into_iter().map(|(id, _)| id).collect()
    }

    /// Drop pending confirmations asked at `utterance`, returning each id and stored call.
    pub fn discard_asked_at_pending(&mut self, utterance: u64) -> Vec<(String, Pending)> {
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for item in self.pending.drain(..) {
            if item.1.utterance == utterance {
                removed.push(item);
            } else {
                kept.push(item);
            }
        }
        self.pending = kept;
        removed
    }

    /// Confirmations still open whose question was created or delivered in `utterance`.
    pub fn for_utterance(&self, utterance: u64) -> Vec<(String, Pending)> {
        self.pending
            .iter()
            .filter(|(_, pending)| pending.utterance == utterance)
            .map(|(id, pending)| (id.clone(), pending.clone()))
            .collect()
    }

    /// How many later utterances may confirm a pending call. Ask confirmations and every confirmation in a
    /// tainted conversation need the very next utterance; others may be answered up to three later.
    pub fn stale_after(&self, id: &str, tainted: bool) -> u64 {
        let strict = tainted
            || self.pending.iter().find(|(key, _)| key == id).is_some_and(|(_, pending)| {
                pending.ask.is_some()
                    || pending.forwarded.is_some()
                    || pending.asked
                    || pending.tool == "ask_agent"
            });
        if strict { 1 } else { 3 }
    }

    /// Consume a pending confirmation with the ordinary three-utterance lifetime.
    pub fn take(&mut self, id: &str, utterance: u64) -> Result<Pending, String> {
        self.take_within(id, utterance, 3)
    }

    /// Consume a pending confirmation. It needs at least one later utterance and is stale after `max_later`.
    pub fn take_within(&mut self, id: &str, utterance: u64, max_later: u64) -> Result<Pending, String> {
        let Some(index) = self.pending.iter().position(|(key, _)| key == id) else {
            return Err(format!("no pending confirmation {id}"));
        };
        let asked = self.pending[index].1.utterance;
        if utterance <= asked {
            return Err("no later utterance has happened since the request".into());
        }
        if utterance - asked > max_later {
            return Err("the confirmation is stale".into());
        }
        Ok(self.pending.remove(index).1)
    }
}

fn short_id(tool: &str, args: &Value) -> String {
    let mut data = tool.to_owned();
    data.push('\0');
    canonical_json(args, &mut data);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in data.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

fn canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical_json(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical_json(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Paths and metadata

fn resolve_path(ctx: &RiskContext, raw: &str) -> PathBuf {
    if raw == "~" {
        return normalize_path(ctx.home);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return normalize_path(&ctx.home.join(rest));
    }
    let path = Path::new(raw);
    if path.is_absolute() { normalize_path(path) } else { normalize_path(&ctx.cwd.join(path)) }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_dev_null(raw: &str) -> bool {
    matches!(raw, "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty")
}

fn is_null_or_temp(raw: &str, ctx: &RiskContext) -> bool {
    let trimmed = raw.trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return false;
    }
    if is_dev_null(trimmed) {
        return true;
    }
    if trimmed == "~" || trimmed.starts_with("~/") {
        return is_temp_path(&resolve_path(ctx, trimmed));
    }
    let path = Path::new(trimmed);
    let absolute = if path.is_absolute() { normalize_path(path) } else { normalize_path(&ctx.cwd.join(path)) };
    is_temp_path(&absolute)
}

fn is_temp_path(path: &Path) -> bool {
    let normalized = normalize_path(path);
    let mut roots: HashSet<PathBuf> = HashSet::new();
    for root in ["/tmp", "/var/tmp", "/private/tmp", "/private/var/tmp"] {
        roots.insert(PathBuf::from(root));
    }
    let env_temp = std::env::temp_dir();
    if env_temp.is_absolute() {
        roots.insert(normalize_path(&env_temp));
    }
    if let Ok(canonical) = fs::canonicalize(&env_temp) {
        roots.insert(canonical);
    }
    roots.iter().any(|root| normalized == *root || normalized.starts_with(root))
}

fn non_empty_file(path: &Path) -> bool {
    fs::metadata(path).map(|meta| meta.is_file() && meta.len() > 0).unwrap_or(false)
}

fn is_clean_tracked(path: &Path, ctx: &RiskContext) -> bool {
    let absolute = if path.is_absolute() { normalize_path(path) } else { normalize_path(&ctx.cwd.join(path)) };
    let Some(parent) = absolute.parent() else {
        return false;
    };
    let Some(name) = absolute.file_name() else {
        return false;
    };
    let tracked = Command::new("git")
        .arg("-C")
        .arg(parent)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(name)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output();
    if !tracked.is_ok_and(|out| out.status.success()) {
        return false;
    }
    let status = Command::new("git")
        .arg("-C")
        .arg(parent)
        .arg("--no-optional-locks")
        .args(["status", "--porcelain", "--"])
        .arg(name)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output();
    status.is_ok_and(|out| out.status.success() && out.stdout.is_empty())
}

fn sensitive_path(path: &Path, ctx: &RiskContext) -> Option<&'static str> {
    let path = normalize_path(path);
    let home = normalize_path(ctx.home);
    let file = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
    let text = path.to_string_lossy();

    let startup_names = [
        ".bashrc",
        ".bash_profile",
        ".bash_login",
        ".bash_logout",
        ".profile",
        ".bash_aliases",
        ".inputrc",
        ".zshrc",
        ".zprofile",
        ".zshenv",
        ".zlogin",
        ".zlogout",
        ".cshrc",
        ".tcshrc",
        ".kshrc",
    ];
    if path.parent() == Some(home.as_path()) && startup_names.contains(&file) {
        return Some("a shell start-up file");
    }
    if path == home.join(".config/fish/config.fish")
        || matches!(
            text.as_ref(),
            "/etc/profile"
                | "/etc/bashrc"
                | "/etc/bash.bashrc"
                | "/etc/zshrc"
                | "/etc/zprofile"
                | "/etc/zshenv"
                | "/etc/zlogin"
                | "/etc/environment"
                | "/etc/csh.cshrc"
                | "/etc/csh.login"
        )
    {
        return Some("a shell start-up file");
    }
    if path.starts_with("/etc/profile.d") || path.starts_with("/etc/zsh") {
        return Some("a shell start-up file");
    }
    if path.starts_with(home.join("Library/LaunchAgents"))
        || path.starts_with("/Library/LaunchAgents")
        || path.starts_with("/Library/LaunchDaemons")
        || path.starts_with("/System/Library/LaunchAgents")
        || path.starts_with("/System/Library/LaunchDaemons")
        || path == home.join(".config/autostart")
        || path.starts_with(home.join(".config/autostart"))
        || path.starts_with(home.join(".config/systemd/user"))
        || path.starts_with("/etc/systemd/system")
        || path.starts_with("/etc/systemd/user")
    {
        return Some("a launch agent or auto-start file");
    }
    if path == Path::new("/etc/crontab")
        || text.starts_with("/etc/cron")
        || text.starts_with("/var/spool/cron")
        || text.starts_with("/var/at/tabs")
        || text.starts_with("/usr/lib/cron/tabs")
    {
        return Some("a cron job");
    }
    let components: Vec<String> =
        path.components().filter_map(|c| c.as_os_str().to_str().map(str::to_owned)).collect();
    if components.windows(2).any(|w| w[0] == ".git" && w[1] == "hooks") {
        return Some("a git hook");
    }
    if path.starts_with(home.join(".ssh"))
        || path.starts_with("/root/.ssh")
        || file == "authorized_keys"
        || file == "authorized_keys2"
        || file == "sshd_config"
    {
        return Some("an SSH key, config or authorized_keys file");
    }
    let mut nexus_homes: Vec<PathBuf> = Vec::new();
    if let Ok(value) = std::env::var("NEXUS10_HOME")
        && !value.is_empty()
    {
        nexus_homes.push(normalize_path(&nx_base::paths::expand_user(&value)));
    }
    nexus_homes.push(normalize_path(&home.join(".nexus")));
    if let Ok(actual) = nx_base::paths::home() {
        nexus_homes.push(normalize_path(&actual));
    }
    for nexus in nexus_homes {
        if let Ok(rel) = path.strip_prefix(&nexus) {
            let first = rel.components().next().and_then(|c| c.as_os_str().to_str()).unwrap_or("");
            if first == "config"
                || first.starts_with("config.")
                || matches!(first, "agents" | "general" | "automations" | "hooks")
            {
                return Some("Nexus configuration, agents, general, automations or hooks");
            }
        }
    }
    None
}

fn assess_write(args: &Value, ctx: &RiskContext) -> Option<Risk> {
    let path = args.get("path").and_then(Value::as_str)?;
    if path.is_empty() {
        return None;
    }
    let resolved = resolve_path(ctx, path);
    if let Some(reason) = sensitive_path(&resolved, ctx) {
        return Some(risk(RiskKind::Overwrite, format!("this writes {reason}: {path}")));
    }
    if is_null_or_temp(path, ctx) {
        return None;
    }
    if !non_empty_file(&resolved) || is_clean_tracked(&resolved, ctx) {
        return None;
    }
    Some(risk(RiskKind::Overwrite, format!("this overwrites {path}")))
}

fn assess_edit(args: &Value, ctx: &RiskContext) -> Option<Risk> {
    let path = args.get("path").and_then(Value::as_str)?;
    if path.is_empty() {
        return None;
    }
    let resolved = resolve_path(ctx, path);
    sensitive_path(&resolved, ctx)
        .map(|reason| risk(RiskKind::Overwrite, format!("this edits {reason}: {path}")))
}

fn assess_patch(args: &Value, ctx: &RiskContext) -> Option<Risk> {
    let text = args.get("patch").or_else(|| args.get("input")).and_then(Value::as_str)?;
    for line in text.lines() {
        let path = ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix).map(str::trim));
        let Some(path) = path else { continue };
        if path.is_empty() || is_null_or_temp(path, ctx) {
            continue;
        }
        if let Some(reason) = sensitive_path(&resolve_path(ctx, path), ctx) {
            return Some(risk(RiskKind::Overwrite, format!("this edits {reason}: {path}")));
        }
    }
    for line in text.lines() {
        let Some(raw) = line.strip_prefix("*** Delete File: ") else {
            continue;
        };
        let path = raw.trim();
        if path.is_empty() || is_null_or_temp(path, ctx) {
            continue;
        }
        let resolved = resolve_path(ctx, path);
        if is_clean_tracked(&resolved, ctx) {
            continue;
        }
        return Some(risk(RiskKind::Delete, format!("this deletes {path}")));
    }
    None
}

fn shell_path(raw: &str, ctx: &RiskContext) -> Option<PathBuf> {
    if let Some(path) = literal_path(raw, ctx.cwd, ctx.home) {
        return Some(path);
    }
    let trimmed = raw.trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() { None } else { Some(resolve_path(ctx, trimmed)) }
}

fn sensitive_command_risk(words: &[String], name: &str, cmd: &SimpleCommand, ctx: &RiskContext) -> Option<Risk> {
    let check = |raw: &str, verb: &str| -> Option<Risk> {
        let path = shell_path(raw, ctx)?;
        sensitive_path(&path, ctx).map(|reason| risk(RiskKind::Overwrite, format!("this {verb} {reason}: {path:?}")))
    };
    for (_, target) in &cmd.redirects {
        if let Some(found) = check(target, "writes") {
            return Some(found);
        }
    }
    match name {
        "cp" | "mv" | "install" => {
            let args = &words[1..];
            let mut target_dir: Option<String> = None;
            let mut positionals = Vec::new();
            let mut i = 0;
            while i < args.len() {
                let arg = &args[i];
                if arg == "--" {
                    positionals.extend(args[i + 1..].iter().cloned());
                    break;
                }
                if let Some(dir) = arg.strip_prefix("--target-directory=") {
                    target_dir = Some(dir.to_owned());
                } else if arg == "-t" || arg == "--target-directory" {
                    if i + 1 < args.len() {
                        target_dir = Some(args[i + 1].clone());
                        i += 2;
                        continue;
                    }
                } else if arg.starts_with('-') && arg.len() > 1 {
                    if matches!(arg.as_str(), "-S" | "--suffix" | "-m" | "--mode" | "-o" | "--owner" | "-g" | "--group")
                    {
                        i += 2;
                        continue;
                    }
                } else {
                    positionals.push(arg.clone());
                }
                i += 1;
            }
            if let Some(dir) = target_dir {
                if let Some(found) = check(&dir, "writes") {
                    return Some(found);
                }
                for source in &positionals {
                    if let Some(file) = Path::new(source).file_name() {
                        let dest = Path::new(&dir).join(file);
                        if let Some(found) = check(&dest.to_string_lossy(), "writes") {
                            return Some(found);
                        }
                    }
                }
            } else if positionals.len() >= 2
                && let Some(dest) = positionals.last()
                && let Some(found) = check(dest, "writes")
            {
                return Some(found);
            }
        }
        "tee" => {
            for target in operands(&words[1..], &[]) {
                if let Some(found) = check(&target, "writes") {
                    return Some(found);
                }
            }
        }
        "dd" => {
            for arg in &words[1..] {
                if let Some(target) = arg.strip_prefix("of=")
                    && let Some(found) = check(target, "writes")
                {
                    return Some(found);
                }
            }
        }
        "truncate" => {
            for target in operands(&words[1..], &["-s", "--size", "-r", "--reference"]) {
                if let Some(found) = check(&target, "writes") {
                    return Some(found);
                }
            }
        }
        "touch" => {
            for target in operands(&words[1..], &["-r", "--reference", "-t", "--date", "-d"]) {
                if let Some(found) = check(&target, "writes") {
                    return Some(found);
                }
            }
        }
        "sed" => {
            let in_place = words[1..].iter().any(|arg| {
                arg == "--in-place" || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('i'))
            });
            if in_place {
                for target in operands(&words[1..], &["-e", "--expression", "-f", "--file"]) {
                    if let Some(found) = check(&target, "edits") {
                        return Some(found);
                    }
                }
            }
        }
        "curl" => {
            let mut i = 1;
            while i < words.len() {
                if matches!(words[i].as_str(), "-o" | "--output") && i + 1 < words.len() {
                    if let Some(found) = check(&words[i + 1], "writes") {
                        return Some(found);
                    }
                    i += 2;
                    continue;
                }
                if let Some(target) = words[i].strip_prefix("--output=")
                    && let Some(found) = check(target, "writes")
                {
                    return Some(found);
                }
                i += 1;
            }
        }
        "wget" => {
            let mut i = 1;
            while i < words.len() {
                if matches!(words[i].as_str(), "-O" | "--output-document") && i + 1 < words.len() {
                    if let Some(found) = check(&words[i + 1], "writes") {
                        return Some(found);
                    }
                    i += 2;
                    continue;
                }
                if let Some(target) = words[i].strip_prefix("--output-document=")
                    && let Some(found) = check(target, "writes")
                {
                    return Some(found);
                }
                i += 1;
            }
        }
        "crontab" => {
            let list_only = words[1..].iter().any(|arg| arg == "-l");
            if !list_only {
                return Some(risk(RiskKind::Overwrite, "this edits or installs a cron job"));
            }
        }
        _ => {}
    }
    None
}

// ---------------------------------------------------------------------------
// MCP and browser tools

fn assess_mcp(args: &Value) -> Option<Risk> {
    let tool = args.get("tool").and_then(Value::as_str).unwrap_or("");
    let name = tool.rsplit_once('/').map_or(tool, |(_, name)| name);
    let words = split_words(name);
    if words.iter().any(|w| {
        matches!(w.as_str(), "delete" | "remove" | "rm" | "erase" | "destroy" | "drop" | "trash" | "shred" | "clear")
    }) {
        return Some(risk(RiskKind::Delete, "this deletes data"));
    }
    if words.iter().any(|w| {
        matches!(
            w.as_str(),
            "pay"
                | "payment"
                | "payments"
                | "paypal"
                | "venmo"
                | "transfer"
                | "checkout"
                | "purchase"
                | "purchases"
                | "buy"
                | "place"
                | "charge"
                | "refund"
        )
    }) {
        return Some(risk(RiskKind::Money, "this makes a payment or transfer"));
    }
    if words.iter().any(|w| matches!(w.as_str(), "publish" | "deploy" | "release" | "share")) {
        return Some(risk(RiskKind::Publish, "this publishes content"));
    }
    if words.iter().any(|w| {
        matches!(
            w.as_str(),
            "send"
                | "post"
                | "create"
                | "update"
                | "edit"
                | "write"
                | "add"
                | "insert"
                | "upload"
                | "reply"
                | "comment"
                | "tweet"
                | "forward"
                | "invite"
                | "notify"
        )
    }) {
        return Some(risk(RiskKind::Message, "this sends or creates something outside Nexus"));
    }
    if words
        .iter()
        .any(|w| w == "unlock" || w == "lock" || w == "alarm" || w == "garage" || w == "door" || w == "disarm")
    {
        return Some(risk(RiskKind::Security, "this controls a security device"));
    }
    None
}

fn assess_browser(args: &Value) -> Option<Risk> {
    let code = args.get("code").and_then(Value::as_str)?;
    let lower = code.to_ascii_lowercase();
    let clean = strip_url_tokens(&lower);
    let words = split_words(&clean);
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    let action = lower.contains("click")
        || lower.contains("submit")
        || lower.contains("press")
        || lower.contains("enter")
        || lower.contains("tap");

    if (action && money_words(&clean)) || clean.contains("place order") {
        return Some(risk(RiskKind::Money, "this submits a payment or purchase"));
    }
    if action
        && (words.iter().any(|w| w == "send")
            || words.iter().any(|w| matches!(w.as_str(), "message" | "email" | "mail")))
    {
        return Some(risk(RiskKind::Message, "this sends a message"));
    }
    if compact.contains(".remove(")
        || compact.contains(".delete(")
        || compact.contains("method:'delete'")
        || compact.contains("method:\"delete\"")
        || (action && words.iter().any(|w| matches!(w.as_str(), "delete" | "remove" | "trash" | "erase")))
    {
        return Some(risk(RiskKind::Delete, "this deletes data in the browser"));
    }
    None
}

fn strip_url_tokens(text: &str) -> String {
    text.split_whitespace()
        .filter(|token| !token.contains("://") && !token.starts_with("www."))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Shell parsing

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirKind {
    Write,
    Append,
    Input,
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    Sep,
    Pipe,
    GroupStart,
    GroupEnd,
    Redir(RedirKind),
    Heredoc(String),
    Nested(String),
}

#[derive(Debug, Default, Clone)]
struct SimpleCommand {
    words: Vec<String>,
    redirects: Vec<(bool, String)>,
    heredocs: Vec<String>,
    substitutions: Vec<String>,
    pipe_out: bool,
    pipe_to: Option<String>,
}

#[derive(Debug, Clone)]
enum ShellNode {
    Command(SimpleCommand),
    Group(Vec<ShellNode>),
}

#[derive(Debug, Default)]
struct ParseFrame {
    nodes: Vec<ShellNode>,
    current: SimpleCommand,
    pending: Option<RedirKind>,
}

fn parse_script(input: &str, depth: usize) -> Result<Vec<ShellNode>, ()> {
    if depth > 12 {
        return Ok(Vec::new());
    }
    let toks = lex(input)?;
    let mut stack = vec![ParseFrame::default()];
    for tok in toks {
        match tok {
            Tok::Word(word) => {
                let frame = stack.last_mut().unwrap();
                if let Some(kind) = frame.pending.take() {
                    match kind {
                        RedirKind::Write => frame.current.redirects.push((false, word)),
                        RedirKind::Append => frame.current.redirects.push((true, word)),
                        RedirKind::Input | RedirKind::Ignore => {}
                    }
                } else {
                    frame.current.words.push(word);
                }
            }
            Tok::Redir(kind) => stack.last_mut().unwrap().pending = Some(kind),
            Tok::Heredoc(body) => stack.last_mut().unwrap().current.heredocs.push(body),
            Tok::Nested(script) => stack.last_mut().unwrap().current.substitutions.push(script),
            Tok::Sep => finalize_frame(&mut stack, false),
            Tok::Pipe => finalize_frame(&mut stack, true),
            Tok::GroupStart => {
                finalize_frame(&mut stack, false);
                stack.push(ParseFrame::default());
            }
            Tok::GroupEnd => {
                if stack.len() == 1 {
                    return Err(());
                }
                finalize_frame(&mut stack, false);
                let child = stack.pop().unwrap();
                stack.last_mut().unwrap().nodes.push(ShellNode::Group(child.nodes));
            }
        }
    }
    if stack.len() != 1 {
        return Err(());
    }
    finalize_frame(&mut stack, false);
    Ok(stack.pop().unwrap().nodes)
}

fn finalize_frame(stack: &mut [ParseFrame], pipe_out: bool) {
    let frame = stack.last_mut().unwrap();
    frame.pending = None;
    let current = &mut frame.current;
    if current.words.is_empty()
        && current.redirects.is_empty()
        && current.heredocs.is_empty()
        && current.substitutions.is_empty()
    {
        return;
    }
    let mut cmd = std::mem::take(current);
    cmd.pipe_out = pipe_out;
    if let Some(ShellNode::Command(previous)) = frame.nodes.last_mut()
        && previous.pipe_out
        && previous.pipe_to.is_none()
        && !cmd.words.is_empty()
    {
        previous.pipe_to = Some(base_name(&cmd.words[0]).to_ascii_lowercase());
    }
    frame.nodes.push(ShellNode::Command(cmd));
}

fn lex(input: &str) -> Result<Vec<Tok>, ()> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut awaiting_heredoc: Option<bool> = None;
    let mut pending_heredocs: Vec<(String, bool)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\r' => {
                flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
                i += 1;
            }
            '\n' => {
                flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
                i += 1;
                for (delimiter, strip_tabs) in std::mem::take(&mut pending_heredocs) {
                    let mut lines = Vec::new();
                    loop {
                        if i >= chars.len() {
                            return Err(());
                        }
                        let start = i;
                        while i < chars.len() && chars[i] != '\n' {
                            i += 1;
                        }
                        let mut line: String = chars[start..i].iter().collect();
                        if line.ends_with('\r') {
                            line.pop();
                        }
                        if i < chars.len() && chars[i] == '\n' {
                            i += 1;
                        }
                        let check = if strip_tabs { line.trim_start_matches('\t') } else { line.as_str() };
                        if check == delimiter {
                            break;
                        }
                        lines.push(line);
                    }
                    out.push(Tok::Heredoc(lines.join("\n")));
                }
                out.push(Tok::Sep);
            }
            '\\' => {
                if i + 1 < chars.len() {
                    if chars[i + 1] == '\n' {
                        i += 2;
                    } else {
                        word.push(chars[i + 1]);
                        in_word = true;
                        i += 2;
                    }
                } else {
                    word.push('\\');
                    in_word = true;
                    i += 1;
                }
            }
            '\'' | '"' => {
                let quote = c;
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if quote == '"' && ch == '\\' && i + 1 < chars.len() {
                        let next = chars[i + 1];
                        if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                            if next != '\n' {
                                word.push(next);
                            }
                            i += 2;
                            continue;
                        }
                    }
                    if quote == '"' && ch == '$' && i + 1 < chars.len() && chars[i + 1] == '(' {
                        let (inner, next) = extract_paren(&chars, i + 1)?;
                        out.push(Tok::Nested(inner));
                        word.push_str("$()");
                        i = next;
                        continue;
                    }
                    if quote == '"' && ch == '`' {
                        let (inner, next) = extract_backtick(&chars, i + 1)?;
                        out.push(Tok::Nested(inner));
                        word.push_str("$()");
                        i = next;
                        continue;
                    }
                    word.push(ch);
                    i += 1;
                }
                if !closed {
                    return Err(());
                }
                in_word = true;
            }
            '$' if i + 1 < chars.len() && chars[i + 1] == '(' => {
                let (inner, next) = extract_paren(&chars, i + 1)?;
                out.push(Tok::Nested(inner));
                word.push_str("$()");
                in_word = true;
                i = next;
            }
            '`' => {
                let (inner, next) = extract_backtick(&chars, i + 1)?;
                out.push(Tok::Nested(inner));
                word.push_str("$()");
                in_word = true;
                i = next;
            }
            '#' if !in_word => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ';' => {
                flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
                out.push(Tok::Sep);
                i += 1;
            }
            '|' => {
                flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    out.push(Tok::Sep);
                    i += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '&' {
                    out.push(Tok::Pipe);
                    i += 2;
                } else {
                    out.push(Tok::Pipe);
                    i += 1;
                }
            }
            '&' => {
                flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    out.push(Tok::Sep);
                    i += 2;
                } else if i + 1 < chars.len() && chars[i + 1] == '>' {
                    if i + 2 < chars.len() && chars[i + 2] == '>' {
                        out.push(Tok::Redir(RedirKind::Append));
                        i += 3;
                    } else {
                        out.push(Tok::Redir(RedirKind::Write));
                        i += 2;
                    }
                } else {
                    out.push(Tok::Sep);
                    i += 1;
                }
            }
            '(' | ')' => {
                flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
                out.push(if c == '(' { Tok::GroupStart } else { Tok::GroupEnd });
                i += 1;
            }
            '>' | '<' => {
                if in_word && word.chars().all(|ch| ch.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                } else {
                    flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
                }
                if c == '>' {
                    if i + 1 < chars.len() && chars[i + 1] == '>' {
                        out.push(Tok::Redir(RedirKind::Append));
                        i += 2;
                    } else if i + 1 < chars.len() && chars[i + 1] == '&' {
                        if i + 2 < chars.len() && (chars[i + 2].is_ascii_digit() || chars[i + 2] == '-') {
                            i += 3;
                        } else {
                            out.push(Tok::Redir(RedirKind::Ignore));
                            i += 2;
                        }
                    } else if i + 1 < chars.len() && chars[i + 1] == '|' {
                        out.push(Tok::Redir(RedirKind::Write));
                        i += 2;
                    } else {
                        out.push(Tok::Redir(RedirKind::Write));
                        i += 1;
                    }
                } else if i + 1 < chars.len() && chars[i + 1] == '(' {
                    let (inner, next) = extract_paren(&chars, i + 1)?;
                    out.push(Tok::Nested(inner));
                    word.push_str("$()");
                    in_word = true;
                    i = next;
                } else if i + 1 < chars.len() && chars[i + 1] == '<' {
                    if i + 2 < chars.len() && chars[i + 2] == '<' {
                        out.push(Tok::Redir(RedirKind::Ignore));
                        i += 3;
                    } else {
                        let strip_tabs = i + 2 < chars.len() && chars[i + 2] == '-';
                        out.push(Tok::Redir(RedirKind::Ignore));
                        awaiting_heredoc = Some(strip_tabs);
                        i += if strip_tabs { 3 } else { 2 };
                    }
                } else {
                    out.push(Tok::Redir(RedirKind::Input));
                    i += 1;
                }
            }
            _ => {
                word.push(c);
                in_word = true;
                i += 1;
            }
        }
    }
    flush_word(&mut out, &mut word, &mut in_word, &mut awaiting_heredoc, &mut pending_heredocs);
    if !pending_heredocs.is_empty() {
        return Err(());
    }
    Ok(out)
}

fn flush_word(
    out: &mut Vec<Tok>,
    word: &mut String,
    in_word: &mut bool,
    awaiting_heredoc: &mut Option<bool>,
    pending_heredocs: &mut Vec<(String, bool)>,
) {
    if *in_word {
        let value = std::mem::take(word);
        if let Some(strip_tabs) = awaiting_heredoc.take() {
            pending_heredocs.push((value.clone(), strip_tabs));
        }
        out.push(Tok::Word(value));
        *in_word = false;
    }
}

fn extract_paren(chars: &[char], open: usize) -> Result<(String, usize), ()> {
    let mut depth = 0usize;
    let mut i = open;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' && q == '"' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '\\' => {
                i += 2;
                continue;
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let inner: String = chars[open + 1..i].iter().collect();
                    return Ok((inner, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err(())
}

fn extract_backtick(chars: &[char], start: usize) -> Result<(String, usize), ()> {
    let mut i = start;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if chars[i] == '`' {
            let inner: String = chars[start..i].iter().collect();
            return Ok((inner, i + 1));
        }
        i += 1;
    }
    Err(())
}

// ---------------------------------------------------------------------------
// Shell assessment

#[derive(Debug, Clone)]
struct ShellState {
    cwd: PathBuf,
    unknown: bool,
    downloaded: HashSet<PathBuf>,
}

fn assess_shell(command: &str, ctx: &RiskContext, depth: usize) -> Option<Risk> {
    match parse_script(command, depth) {
        Ok(nodes) => {
            let mut state = ShellState {
                cwd: normalize_path(ctx.cwd),
                unknown: false,
                downloaded: HashSet::new(),
            };
            assess_nodes(&nodes, ctx.home, &mut state, depth)
        }
        Err(()) => fallback_risk(command),
    }
}

fn assess_nodes(nodes: &[ShellNode], home: &Path, state: &mut ShellState, depth: usize) -> Option<Risk> {
    let mut pipeline_untrusted = false;
    for node in nodes {
        match node {
            ShellNode::Command(cmd) => {
                let cwd = state.cwd.clone();
                let ctx = RiskContext { cwd: &cwd, home };
                let substitution_untrusted = cmd
                    .substitutions
                    .iter()
                    .any(|script| shell_source_untrusted(script, &ctx, depth + 1));
                let input_untrusted = pipeline_untrusted || substitution_untrusted;
                if interpreter_runs_untrusted(cmd, input_untrusted, state, &ctx, depth) {
                    return Some(risk(
                        RiskKind::Execute,
                        "this runs downloaded or decoded text in an interpreter",
                    ));
                }
                let output_untrusted = command_output_untrusted(cmd, input_untrusted, substitution_untrusted);
                if output_untrusted {
                    record_downloaded(cmd, state, &ctx);
                }
                if let Some(found) = assess_command(cmd, &ctx, state.unknown, depth) {
                    return Some(found);
                }
                if let Some(next) = cd_effect(cmd, state, home) {
                    let downloaded = std::mem::take(&mut state.downloaded);
                    *state = next;
                    state.downloaded = downloaded;
                }
                pipeline_untrusted = cmd.pipe_out && output_untrusted;
            }
            ShellNode::Group(inner) => {
                let mut inner_state = state.clone();
                if let Some(found) = assess_nodes(inner, home, &mut inner_state, depth) {
                    return Some(found);
                }
                pipeline_untrusted = false;
            }
        }
    }
    None
}

fn command_name(cmd: &SimpleCommand) -> (String, Vec<String>) {
    let words = strip_wrappers(&cmd.words);
    let name = words.first().map(|w| base_name(w).to_ascii_lowercase()).unwrap_or_default();
    (name, words)
}

fn is_network_client(name: &str) -> bool {
    matches!(
        name,
        "curl" | "wget" | "http" | "https" | "xh" | "nc" | "ncat" | "netcat" | "socat" | "ftp" | "tftp" | "fetch"
            | "aria2c" | "lftp"
    )
}

fn is_decoder(name: &str, words: &[String]) -> bool {
    match name {
        "base64" | "base32" => words[1..].iter().any(|w| {
            w == "-d" || w == "-D" || w == "--decode" || (w.starts_with('-') && !w.starts_with("--") && w.contains('d'))
        }),
        "xxd" => words[1..].iter().any(|w| w == "-r" || w == "-revert"),
        "uudecode" | "zcat" | "gunzip" => true,
        "gpg" | "gpg2" => words[1..].iter().any(|w| w == "-d" || w == "--decrypt"),
        "openssl" => words.get(1).is_some_and(|w| w == "enc") && words.iter().any(|w| w == "-d"),
        "bzip2" | "xz" => words[1..].iter().any(|w| w.starts_with('-') && w.contains('d') && w.contains('c')),
        _ => false,
    }
}

fn is_interpreter(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "python" | "python2" | "python3" | "pypy3" | "node"
            | "nodejs" | "perl" | "ruby" | "php" | "lua" | "eval" | "source" | "."
    )
}

fn command_output_untrusted(cmd: &SimpleCommand, input_untrusted: bool, substitution_untrusted: bool) -> bool {
    let (name, words) = command_name(cmd);
    if is_network_client(&name) || is_decoder(&name, &words) {
        return true;
    }
    if substitution_untrusted
        && matches!(name.as_str(), "echo" | "printf" | "cat" | "tee" | "head" | "tail")
    {
        return true;
    }
    if input_untrusted {
        return matches!(
            name.as_str(),
            "cat" | "tee" | "head" | "tail" | "sed" | "awk" | "grep" | "egrep" | "fgrep" | "tr" | "cut" | "sort"
                | "uniq" | "jq" | "xxd" | "base64" | "base32" | "gzip" | "gunzip" | "zcat" | "bzip2" | "xz"
                | "rev" | "fold" | "fmt" | "column" | "od" | "hexdump" | "nl" | "tac"
        );
    }
    false
}

fn shell_source_untrusted(script: &str, _ctx: &RiskContext, depth: usize) -> bool {
    if depth > 12 {
        return false;
    }
    match parse_script(script, depth) {
        Ok(nodes) => nodes.iter().any(|node| match node {
            ShellNode::Command(cmd) => {
                let (name, words) = command_name(cmd);
                is_network_client(&name)
                    || is_decoder(&name, &words)
                    || cmd.substitutions.iter().any(|inner| shell_source_untrusted(inner, _ctx, depth + 1))
            }
            ShellNode::Group(inner) => inner.iter().any(|node| match node {
                ShellNode::Command(cmd) => {
                    let (name, words) = command_name(cmd);
                    is_network_client(&name) || is_decoder(&name, &words)
                }
                _ => false,
            }),
        }),
        Err(()) => {
            let lower = script.to_ascii_lowercase();
            ["curl", "wget", "base64", "xxd", "http://", "https://"].iter().any(|needle| lower.contains(needle))
        }
    }
}

fn interpreter_reads_input(name: &str, words: &[String]) -> bool {
    match name {
        "eval" => true,
        "source" | "." => words.len() >= 2,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => {
            if shell_c_script(&words[1..]).is_some() {
                return false;
            }
            // A script file argument executes that file, not stdin; a placeholder from a process
            // substitution is handled separately as untrusted script text.
            !words[1..].iter().any(|w| !w.starts_with('-') && !w.starts_with('+') && !w.contains("$()"))
        }
        "python" | "python2" | "python3" | "pypy3" | "node" | "nodejs" | "perl" | "ruby" | "php" | "lua" => {
            let code_flag = matches!(name, "python" | "python2" | "python3" | "pypy3")
                && flag_code(&words[1..], &["-c"]).is_some()
                || matches!(name, "node" | "nodejs") && flag_code(&words[1..], &["--eval", "-e"]).is_some()
                || name == "perl" && flag_code(&words[1..], &["-e", "-E"]).is_some()
                || name == "ruby" && flag_code(&words[1..], &["-e"]).is_some();
            if code_flag {
                return false;
            }
            words[1..].iter().all(|w| w.starts_with('-') || w == "--")
                || words[1..].iter().any(|w| w == "-")
        }
        _ => false,
    }
}

fn interpreter_runs_untrusted(
    cmd: &SimpleCommand,
    input_untrusted: bool,
    state: &ShellState,
    ctx: &RiskContext,
    depth: usize,
) -> bool {
    let (name, words) = command_name(cmd);
    if !is_interpreter(&name) {
        return false;
    }
    let script_from_substitution = words[1..].iter().any(|w| w.contains("$()"));
    if script_from_substitution && input_untrusted {
        return true;
    }
    if name == "eval" {
        return input_untrusted
            || cmd.substitutions.iter().any(|script| shell_source_untrusted(script, ctx, depth + 1));
    }
    // A script file that was decoded or downloaded and is now executed.
    for arg in &words[1..] {
        if arg.starts_with('-') || arg.contains("$()") {
            continue;
        }
        if let Some(path) = literal_path(arg, ctx.cwd, ctx.home)
            && state.downloaded.contains(&path)
        {
            return true;
        }
    }
    // Code passed with -c/-e from a substitution is untrusted script text.
    let code_arg = if matches!(name.as_str(), "python" | "python2" | "python3" | "pypy3") {
        flag_code(&words[1..], &["-c"])
    } else if matches!(name.as_str(), "node" | "nodejs") {
        flag_code(&words[1..], &["--eval", "-e"])
    } else if name == "perl" {
        flag_code(&words[1..], &["-e", "-E"])
    } else if name == "ruby" {
        flag_code(&words[1..], &["-e"])
    } else if matches!(name.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish") {
        shell_c_script(&words[1..])
    } else {
        None
    };
    if code_arg.is_some_and(|code| code.contains("$()")) && input_untrusted {
        return true;
    }
    if interpreter_reads_input(&name, &words) && input_untrusted {
        return true;
    }
    false
}

fn record_downloaded(cmd: &SimpleCommand, state: &mut ShellState, ctx: &RiskContext) {
    let (name, words) = command_name(cmd);
    for (_, target) in &cmd.redirects {
        if let Some(path) = literal_path(target, ctx.cwd, ctx.home) {
            state.downloaded.insert(path);
        }
    }
    if name == "tee" || name == "cat" {
        for target in operands(&words[1..], &[]) {
            if let Some(path) = literal_path(&target, ctx.cwd, ctx.home) {
                state.downloaded.insert(path);
            }
        }
    }
    if name == "curl" {
        let mut i = 1;
        while i < words.len() {
            if matches!(words[i].as_str(), "-o" | "--output") && i + 1 < words.len() {
                if let Some(path) = literal_path(&words[i + 1], ctx.cwd, ctx.home) {
                    state.downloaded.insert(path);
                }
                i += 2;
                continue;
            }
            if let Some(target) = words[i].strip_prefix("--output=").or_else(|| words[i].strip_prefix("-o"))
                && !target.is_empty()
                && let Some(path) = literal_path(target, ctx.cwd, ctx.home)
            {
                state.downloaded.insert(path);
            }
            i += 1;
        }
    }
    if name == "wget" {
        let mut i = 1;
        while i < words.len() {
            if matches!(words[i].as_str(), "-O" | "--output-document") && i + 1 < words.len() {
                if let Some(path) = literal_path(&words[i + 1], ctx.cwd, ctx.home) {
                    state.downloaded.insert(path);
                }
                i += 2;
                continue;
            }
            if let Some(target) = words[i].strip_prefix("--output-document=")
                && let Some(path) = literal_path(target, ctx.cwd, ctx.home)
            {
                state.downloaded.insert(path);
            }
            i += 1;
        }
    }
}

fn literal_path(raw: &str, current: &Path, home: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return Some(normalize_path(home));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return Some(normalize_path(&home.join(rest)));
    }
    if trimmed == "$HOME" || trimmed == "${HOME}" {
        return Some(normalize_path(home));
    }
    if let Some(rest) = trimmed.strip_prefix("$HOME/").or_else(|| trimmed.strip_prefix("${HOME}/")) {
        return Some(normalize_path(&home.join(rest)));
    }
    if let Ok(nexus) = std::env::var("NEXUS10_HOME")
        && !nexus.is_empty()
    {
        let nexus = normalize_path(&nx_base::paths::expand_user(&nexus));
        if trimmed == "$NEXUS10_HOME" || trimmed == "${NEXUS10_HOME}" {
            return Some(nexus);
        }
        if let Some(rest) = trimmed
            .strip_prefix("$NEXUS10_HOME/")
            .or_else(|| trimmed.strip_prefix("${NEXUS10_HOME}/"))
        {
            return Some(normalize_path(&nexus.join(rest)));
        }
    }
    if trimmed.starts_with('~')
        || trimmed.contains('$')
        || trimmed.contains('`')
        || trimmed.contains('*')
        || trimmed.contains('?')
        || trimmed.contains('[')
    {
        return None;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() { Some(normalize_path(path)) } else { Some(normalize_path(&current.join(path))) }
}

fn cd_effect(cmd: &SimpleCommand, state: &ShellState, home: &Path) -> Option<ShellState> {
    let words = &cmd.words;
    let name = base_name(words.first()?);
    if !matches!(name, "cd" | "pushd") {
        return None;
    }
    let target = words[1..].iter().find(|arg| !matches!(arg.as_str(), "-L" | "-P" | "--"));
    let Some(target) = target else {
        return Some(if name == "cd" {
            ShellState { cwd: normalize_path(home), unknown: false, downloaded: state.downloaded.clone() }
        } else {
            ShellState { cwd: state.cwd.clone(), unknown: true, downloaded: state.downloaded.clone() }
        });
    };
    if target == "-" {
        return Some(ShellState { cwd: state.cwd.clone(), unknown: true, downloaded: state.downloaded.clone() });
    }
    let absolute = target.starts_with('/')
        || target == "~"
        || target.starts_with("~/")
        || target == "$HOME"
        || target == "${HOME}"
        || target.starts_with("$HOME/")
        || target.starts_with("${HOME}/");
    match literal_path(target, &state.cwd, home) {
        Some(path) if absolute || !state.unknown => Some(ShellState { cwd: path, unknown: false, downloaded: state.downloaded.clone() }),
        Some(path) => Some(ShellState { cwd: path, unknown: true, downloaded: state.downloaded.clone() }),
        None => Some(ShellState { cwd: state.cwd.clone(), unknown: true, downloaded: state.downloaded.clone() }),
    }
}

fn assess_command(cmd: &SimpleCommand, ctx: &RiskContext, unknown_cwd: bool, depth: usize) -> Option<Risk> {
    for script in &cmd.substitutions {
        let nested = RiskContext { cwd: ctx.cwd, home: ctx.home };
        if let Some(found) = assess_shell(script, &nested, depth + 1) {
            return Some(found);
        }
    }
    for (append, target) in &cmd.redirects {
        if !*append && overwrites_existing(target, ctx, unknown_cwd) {
            return Some(risk(RiskKind::Overwrite, format!("this overwrites {target}")));
        }
    }
    let words = strip_wrappers(&cmd.words);
    if words.is_empty() {
        return None;
    }
    let name = base_name(&words[0]).to_ascii_lowercase();
    if let Some(found) = sensitive_command_risk(&words, &name, cmd, ctx) {
        return Some(found);
    }
    if matches!(name.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish") {
        if let Some(script) = shell_c_script(&words[1..]) {
            return assess_shell(script, ctx, depth + 1);
        }
        if !cmd.heredocs.is_empty() && shell_reads_stdin(&words[1..]) {
            let script = cmd.heredocs.join("\n");
            return assess_shell(&script, ctx, depth + 1);
        }
        return None;
    }
    if name == "ssh" {
        if let Some(remote) = ssh_remote_command(&words[1..]) {
            return assess_shell(&remote, ctx, depth + 1);
        }
        return None;
    }
    if name == "find" {
        return assess_find(&words[1..], ctx, unknown_cwd, depth);
    }
    if let Some(found) = check_inline_interpreter(&words, &name, &cmd.heredocs) {
        return Some(found);
    }
    if matches!(name.as_str(), "echo" | "printf") {
        if let Some(target) = cmd.pipe_to.as_deref() {
            if is_shell_name(target) {
                let script = words[1..].join(" ");
                if let Some(found) = assess_shell(&script, ctx, depth + 1) {
                    return Some(found);
                }
            }
            if is_shell_or_http_client(target) {
                let joined = words[1..].join(" ");
                if security_words(&joined) {
                    return Some(risk(RiskKind::Security, "this controls a security device"));
                }
                if money_words(&joined) {
                    return Some(risk(RiskKind::Money, "this makes a payment or transfer"));
                }
            }
        }
    } else if let Some(found) = check_security_money(&words, &name) {
        return Some(found);
    }
    let git_cwd = if name == "git" {
        git_c_directory(&words[1..]).and_then(|dir| literal_path(&dir, ctx.cwd, ctx.home))
    } else {
        None
    };
    let overridden;
    let (effective_ctx, effective_unknown) = if let Some(dir) = &git_cwd {
        overridden = RiskContext { cwd: dir.as_path(), home: ctx.home };
        (&overridden, false)
    } else {
        (ctx, unknown_cwd)
    };
    if let Some(found) = check_delete(&words, &name, effective_ctx) {
        return Some(found);
    }
    if let Some(found) = check_overwrite(&words, &name, effective_ctx, effective_unknown) {
        return Some(found);
    }
    if let Some(found) = check_publish(&words, &name) {
        return Some(found);
    }
    if let Some(found) = check_message(&words, &name) {
        return Some(found);
    }
    None
}

fn shell_reads_stdin(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "-s")
        || args.iter().all(|arg| arg.starts_with('-') || arg.starts_with('+') || arg == "--")
}

fn is_shell_name(target: &str) -> bool {
    matches!(target, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish")
}

fn is_shell_or_http_client(target: &str) -> bool {
    is_shell_name(target) || matches!(target, "curl" | "wget" | "http" | "https" | "xh")
}

fn git_c_directory(args: &[String]) -> Option<String> {
    let value_flags = ["-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env"];
    let mut i = 0;
    let mut found = None;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            break;
        }
        if arg == "-C" {
            found = args.get(i + 1).cloned();
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("-C")
            && !dir.is_empty()
        {
            found = Some(dir.to_owned());
            i += 1;
            continue;
        }
        if arg.starts_with('-') {
            i += if value_flags.contains(&arg.as_str()) { 2 } else { 1 };
            continue;
        }
        break;
    }
    found
}

fn overwrites_existing(raw: &str, ctx: &RiskContext, unknown_cwd: bool) -> bool {
    if is_null_or_temp(raw, ctx) {
        return false;
    }
    let trimmed = raw.trim_matches(|c| c == '"' || c == '\'');
    let relative = !(trimmed.starts_with('/')
        || trimmed == "~"
        || trimmed.starts_with("~/")
        || trimmed == "$HOME"
        || trimmed == "${HOME}"
        || trimmed.starts_with("$HOME/")
        || trimmed.starts_with("${HOME}/"));
    if unknown_cwd && relative {
        return true;
    }
    let path = resolve_path(ctx, raw);
    non_empty_file(&path) && !is_clean_tracked(&path, ctx)
}

fn base_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn strip_wrappers(input: &[String]) -> Vec<String> {
    let mut words: Vec<String> = input.to_vec();
    loop {
        while let Some(first) = words.first() {
            if is_env_assignment(first)
                || matches!(first.as_str(), "!" | "if" | "then" | "else" | "elif" | "while" | "until" | "do")
            {
                words.remove(0);
            } else {
                break;
            }
        }
        let Some(first) = words.first().map(|w| base_name(w).to_owned()) else {
            break;
        };
        match first.as_str() {
            "sudo" => {
                words.remove(0);
                skip_options(
                    &mut words,
                    &["-u", "-g", "-C", "-p", "-h", "-U", "-r", "-t", "--user", "--group", "--chdir"],
                );
            }
            "env" => {
                words.remove(0);
                while let Some(first) = words.first() {
                    if is_env_assignment(first) {
                        words.remove(0);
                    } else {
                        break;
                    }
                }
                skip_options(&mut words, &["-u", "--unset", "-C", "--chdir", "-S", "--split-string"]);
            }
            "xargs" => {
                words.remove(0);
                skip_options(&mut words, &["-I", "-n", "-L", "-P", "-d", "-E", "-s", "-a", "-e", "-i"]);
                if words.is_empty() {
                    break;
                }
            }
            "nohup" => {
                words.remove(0);
                if words.first().is_some_and(|w| w == "--") {
                    words.remove(0);
                }
            }
            "time" => {
                words.remove(0);
                skip_options(&mut words, &["-f", "-o", "--format", "--output"]);
            }
            "nice" => {
                words.remove(0);
                skip_options(&mut words, &["-n", "--adjustment"]);
            }
            "stdbuf" => {
                words.remove(0);
                skip_options(&mut words, &["-i", "-o", "-e"]);
            }
            "timeout" => {
                words.remove(0);
                skip_options(&mut words, &["-k", "--kill-after", "-s", "--signal"]);
                if !words.is_empty() {
                    words.remove(0);
                }
            }
            "command" => {
                let verbose = words[1..].iter().any(|w| w == "-v" || w == "-V");
                if verbose {
                    return Vec::new();
                }
                words.remove(0);
                skip_options(&mut words, &[]);
            }
            "builtin" | "exec" => {
                words.remove(0);
                skip_options(&mut words, &["-a"]);
            }
            _ => break,
        }
    }
    words
}

fn is_env_assignment(word: &str) -> bool {
    let Some((key, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn skip_options(words: &mut Vec<String>, value_flags: &[&str]) {
    while let Some(first) = words.first() {
        if !first.starts_with('-') || first == "-" || first == "--" {
            if first == "--" {
                words.remove(0);
            }
            break;
        }
        let flag = first.clone();
        words.remove(0);
        if value_flags.contains(&flag.as_str()) && !words.is_empty() {
            words.remove(0);
        }
    }
}

fn shell_c_script(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            return None;
        }
        if arg == "-o" || arg == "+o" {
            i += 2;
            continue;
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c') {
            return args.get(i + 1).map(String::as_str);
        }
        if arg.starts_with('-') || arg.starts_with('+') {
            i += 1;
            continue;
        }
        return None;
    }
    None
}

fn ssh_remote_command(args: &[String]) -> Option<String> {
    let value_flags = [
        "-B", "-b", "-c", "-D", "-E", "-e", "-F", "-I", "-i", "-J", "-L", "-l", "-m", "-O", "-o", "-p", "-Q", "-R",
        "-S", "-W", "-w",
    ];
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            i += 1;
            break;
        }
        if arg.starts_with('-') {
            if value_flags.contains(&arg.as_str()) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        break;
    }
    if i >= args.len() {
        return None;
    }
    i += 1;
    if i >= args.len() {
        return None;
    }
    Some(args[i..].join(" "))
}

fn assess_find(args: &[String], ctx: &RiskContext, unknown_cwd: bool, depth: usize) -> Option<Risk> {
    let mut i = 0;
    let mut paths = Vec::new();
    while i < args.len() {
        let arg = &args[i];
        if arg.starts_with('-') || matches!(arg.as_str(), "!" | "(" | ")" | ",") {
            break;
        }
        paths.push(arg.clone());
        i += 1;
    }
    let all_temp =
        if paths.is_empty() { is_temp_path(ctx.cwd) } else { paths.iter().all(|path| is_null_or_temp(path, ctx)) };
    while i < args.len() {
        let arg = &args[i];
        if arg == "-delete" {
            if !all_temp {
                return Some(risk(RiskKind::Delete, "this deletes files found"));
            }
            i += 1;
        } else if matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            let mut exec_words = Vec::new();
            i += 1;
            while i < args.len() && args[i] != ";" && args[i] != "+" {
                exec_words.push(args[i].clone());
                i += 1;
            }
            if i < args.len() {
                i += 1;
            }
            if !exec_words.is_empty() {
                let nested = SimpleCommand { words: exec_words, ..SimpleCommand::default() };
                if let Some(found) = assess_command(&nested, ctx, unknown_cwd, depth + 1)
                    && !(all_temp && found.kind == RiskKind::Delete)
                {
                    return Some(found);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Command checks

fn operands(args: &[String], value_flags: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut literal = false;
    while i < args.len() {
        let arg = &args[i];
        if literal {
            out.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            literal = true;
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            if value_flags.contains(&arg.as_str()) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        out.push(arg.clone());
        i += 1;
    }
    out
}

fn git_sub(args: &[String]) -> Option<(String, Vec<String>)> {
    let value_flags = ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env"];
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            break;
        }
        if arg.starts_with('-') {
            if value_flags.contains(&arg.as_str()) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        return Some((arg.clone(), args[i + 1..].to_vec()));
    }
    None
}

fn first_positional(args: &[String], value_flags: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            out.extend(args[i + 1..].iter().cloned());
            break;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            if value_flags.contains(&arg.as_str()) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        out.push(arg.clone());
        i += 1;
    }
    out
}

fn check_inline_interpreter(words: &[String], name: &str, heredocs: &[String]) -> Option<Risk> {
    let args = &words[1..];
    let code = match name {
        "python" | "python2" | "python3" | "pypy3" => {
            if let Some(code) = flag_code(args, &["-c"]) {
                Some(code.to_owned())
            } else if !heredocs.is_empty() && stdin_interpreter(args) {
                Some(heredocs.join("\n"))
            } else {
                None
            }
        }
        "node" | "nodejs" => {
            if let Some(code) = flag_code(args, &["--eval", "-e"]) {
                Some(code.to_owned())
            } else if !heredocs.is_empty() && stdin_interpreter(args) {
                Some(heredocs.join("\n"))
            } else {
                None
            }
        }
        "perl" => flag_code(args, &["-e", "-E"]).map(str::to_owned),
        "ruby" => flag_code(args, &["-e"]).map(str::to_owned),
        _ => None,
    };
    let code = code?;
    let lower = code.to_ascii_lowercase();
    if inline_deletes(&lower) {
        return Some(risk(RiskKind::Delete, "this deletes files"));
    }
    if inline_sends_data(&lower) {
        for url in http_urls(&code) {
            if let Some(host) = url_host(&url)
                && !is_local_host(&host)
            {
                return Some(risk(RiskKind::Message, format!("sends data to {host}")));
            }
        }
    }
    None
}

fn flag_code<'a>(args: &'a [String], flags: &[&str]) -> Option<&'a str> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        for flag in flags {
            if arg == *flag {
                return args.get(i + 1).map(String::as_str);
            }
            if let Some(value) = arg.strip_prefix(&format!("{flag}=")) {
                return Some(value);
            }
            if !flag.starts_with("--")
                && let Some(value) = arg.strip_prefix(*flag)
                && !value.is_empty()
            {
                return Some(value);
            }
        }
        i += 1;
    }
    None
}

fn stdin_interpreter(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "-") || args.iter().all(|arg| arg.starts_with('-') || arg == "--")
}

fn inline_deletes(lower: &str) -> bool {
    [
        "rmtree",
        "rimraf",
        "rmsync",
        "rmdir",
        "unlink",
        "os.remove",
        "rm_rf",
        "remove_file",
        "remove_dir",
        "file.delete",
        "fs.rm(",
        "promises.rm(",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

fn inline_sends_data(lower: &str) -> bool {
    if lower.contains(".post(") || lower.contains(".put(") || lower.contains(".delete(") {
        return true;
    }
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    for method in ["post", "put", "delete"] {
        for pattern in [
            format!("method:{method}"),
            format!("method:'{method}'"),
            format!("method:\"{method}\""),
            format!("method={method}"),
            format!("method='{method}'"),
            format!("method=\"{method}\""),
            format!("net::http::{method}"),
        ] {
            if compact.contains(&pattern) {
                return true;
            }
        }
    }
    let words = split_words(lower);
    let has_method_word = words.iter().any(|word| matches!(word.as_str(), "post" | "put" | "delete"));
    (lower.contains("requests.request") || lower.contains("http::request") || lower.contains(".request("))
        && has_method_word
}

fn http_urls(code: &str) -> Vec<String> {
    let lower = code.to_ascii_lowercase();
    let mut urls = Vec::new();
    for pattern in ["http://", "https://"] {
        let mut from = 0;
        while let Some(position) = lower[from..].find(pattern) {
            let start = from + position;
            let rest = &code[start..];
            let end = rest
                .find(|c: char| {
                    c == '"' || c == '\'' || c.is_whitespace() || matches!(c, ')' | ']' | '}' | ',' | '`' | ';')
                })
                .unwrap_or(rest.len());
            urls.push(rest[..end].to_owned());
            from = start + pattern.len();
        }
    }
    urls
}

fn check_security_money(words: &[String], name: &str) -> Option<Risk> {
    if security_words(name) {
        return Some(risk(RiskKind::Security, "this controls a security device"));
    }
    if money_words(name) {
        return Some(risk(RiskKind::Money, "this makes a payment or transfer"));
    }
    let args = &words[1..];
    if matches!(name, "stripe" | "pay" | "paypal" | "venmo" | "cashapp" | "gpay" | "shopify" | "checkout")
        && args.iter().any(|arg| money_words(arg))
    {
        return Some(risk(RiskKind::Money, "this makes a payment or transfer"));
    }
    if matches!(name, "hass-cli" | "ha" | "homeassistant" | "homeassistant-cli")
        && args.iter().any(|arg| security_words(arg) || classify_token(arg) == Some(RiskKind::Security))
    {
        return Some(risk(RiskKind::Security, "this controls a security device"));
    }
    let inspect_service_args = matches!(
        name,
        "curl"
            | "wget"
            | "http"
            | "https"
            | "xh"
            | "hass-cli"
            | "ha"
            | "homeassistant"
            | "homeassistant-cli"
            | "open"
            | "xdg-open"
    );
    for arg in args {
        let url_like = arg.contains("://")
            || arg.contains("api/services/")
            || arg.starts_with("localhost:")
            || arg.starts_with("127.");
        let service_like = looks_like_service_token(arg);
        if ((inspect_service_args && (url_like || arg.contains('.'))) || service_like)
            && let Some(kind) = classify_token(arg)
        {
            return Some(match kind {
                RiskKind::Security => risk(RiskKind::Security, "this controls a security device"),
                RiskKind::Money => risk(RiskKind::Money, "this makes a payment or transfer"),
                other => risk(other, "this is risky"),
            });
        }
    }
    None
}

fn check_delete(words: &[String], name: &str, ctx: &RiskContext) -> Option<Risk> {
    match name {
        "rm" | "rmdir" | "unlink" | "trash" | "trash-put" | "shred" => {
            let value_flags: &[&str] = if name == "shred" { &["-n", "--iterations", "-s", "--size"] } else { &[] };
            let targets = operands(&words[1..], value_flags);
            if !targets.is_empty() && targets.iter().all(|target| is_null_or_temp(target, ctx)) {
                None
            } else {
                Some(risk(RiskKind::Delete, "this deletes files"))
            }
        }
        "dropdb" => Some(risk(RiskKind::Delete, "this drops a database")),
        "git" => {
            let (sub, rest) = git_sub(&words[1..])?;
            let sub = sub.to_ascii_lowercase();
            match sub.as_str() {
                "rm" => {
                    if rest.iter().any(|arg| arg == "--cached") {
                        None
                    } else {
                        Some(risk(RiskKind::Delete, "this deletes tracked files"))
                    }
                }
                "clean" => {
                    if rest.iter().any(|arg| arg == "-n" || arg == "--dry-run") || is_temp_path(ctx.cwd) {
                        None
                    } else {
                        Some(risk(RiskKind::Delete, "this deletes untracked files"))
                    }
                }
                "reset" => {
                    if rest.iter().any(|arg| arg == "--hard") {
                        Some(risk(RiskKind::Delete, "this discards uncommitted changes"))
                    } else {
                        None
                    }
                }
                "checkout" => {
                    if git_checkout_discards(&rest, ctx) {
                        Some(risk(RiskKind::Delete, "this discards uncommitted changes"))
                    } else {
                        None
                    }
                }
                "restore" => {
                    if git_restore_discards(&rest) {
                        Some(risk(RiskKind::Delete, "this discards uncommitted changes"))
                    } else {
                        None
                    }
                }
                "branch" => {
                    if git_branch_force_delete(&rest) {
                        Some(risk(RiskKind::Delete, "this deletes a git branch"))
                    } else {
                        None
                    }
                }
                "stash" => {
                    let positionals = first_positional(&rest, &[]);
                    if positionals.first().is_some_and(|p| p == "drop" || p == "clear") {
                        Some(risk(RiskKind::Delete, "this deletes stashed changes"))
                    } else {
                        None
                    }
                }
                "worktree" => {
                    let positionals = first_positional(&rest, &[]);
                    if positionals.first().is_some_and(|p| p == "remove") {
                        Some(risk(RiskKind::Delete, "this removes a git worktree"))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        "mysql" | "mariadb" | "psql" | "sqlite3" | "duckdb" | "clickhouse-client" | "clickhouse" => {
            let joined = words[1..].join(" ").to_ascii_lowercase();
            if [
                "drop table",
                "drop database",
                "drop schema",
                "drop collection",
                "drop index",
                "drop view",
                "delete from",
                "truncate",
            ]
            .iter()
            .any(|pattern| joined.contains(pattern))
            {
                Some(risk(RiskKind::Delete, "this deletes database data"))
            } else {
                None
            }
        }
        "redis-cli" => {
            let joined = words[1..].join(" ").to_ascii_lowercase();
            if split_words(&joined).iter().any(|word| word == "flushall" || word == "flushdb") {
                Some(risk(RiskKind::Delete, "this clears a redis database"))
            } else {
                None
            }
        }
        "mongo" | "mongosh" => {
            let joined = words[1..].join(" ").to_ascii_lowercase();
            if joined.contains("dropdatabase") || joined.contains(".drop(") {
                Some(risk(RiskKind::Delete, "this drops a database"))
            } else {
                None
            }
        }
        "docker" | "podman" => {
            let value_flags =
                ["--context", "--config", "--host", "-H", "--log-level", "-l", "--tlscacert", "--tlscert", "--tlskey"];
            let positionals = first_positional(&words[1..], &value_flags);
            let first = positionals.first().map(String::as_str);
            let deletes = first.is_some_and(|p| matches!(p, "rm" | "rmi" | "prune"))
                || (first.is_some_and(|p| {
                    matches!(
                        p,
                        "container" | "image" | "volume" | "network" | "builder" | "system" | "compose" | "stack"
                    )
                }) && positionals.get(1..).is_some_and(|rest| {
                    rest.iter().any(|p| matches!(p.as_str(), "rm" | "remove" | "prune" | "down" | "delete"))
                }));
            if deletes { Some(risk(RiskKind::Delete, "this deletes docker resources")) } else { None }
        }
        "kubectl" => {
            let value_flags = [
                "-n",
                "--namespace",
                "--context",
                "--kubeconfig",
                "--cluster",
                "--user",
                "--server",
                "--token",
                "-s",
                "--request-timeout",
                "--as",
                "--as-group",
                "--certificate-authority",
                "--client-certificate",
                "--client-key",
            ];
            let positionals = first_positional(&words[1..], &value_flags);
            if positionals.first().is_some_and(|p| p == "delete") {
                Some(risk(RiskKind::Delete, "this deletes kubernetes resources"))
            } else {
                None
            }
        }
        "diskutil" => {
            let positionals = first_positional(&words[1..], &[]);
            if positionals.first().is_some_and(|p| {
                let p = p.to_ascii_lowercase();
                p.contains("erase") || p.starts_with("zero") || p.starts_with("partition") || p.starts_with("reformat")
            }) {
                Some(risk(RiskKind::Delete, "this erases a disk"))
            } else {
                None
            }
        }
        "gh" => {
            let positionals = gh_positionals(&words[1..]);
            if positionals.first().is_some_and(|p| p == "repo") && positionals.get(1).is_some_and(|p| p == "delete") {
                Some(risk(RiskKind::Delete, "this deletes a GitHub repository"))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn git_checkout_discards(rest: &[String], ctx: &RiskContext) -> bool {
    let mut i = 0;
    let mut positional = Vec::new();
    let mut after_dd = false;
    while i < rest.len() {
        let arg = &rest[i];
        if after_dd {
            positional.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if arg == "-f" || arg == "--force" {
            return true;
        }
        if arg.starts_with('-') {
            if matches!(arg.as_str(), "-b" | "-B" | "--orphan" | "--conflict" | "--pathspec-from-file") {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        positional.push(arg.clone());
        i += 1;
    }
    if after_dd && !positional.is_empty() {
        return true;
    }
    positional.iter().any(|p| {
        p == "."
            || p == "./"
            || p.starts_with("./")
            || p.starts_with('/')
            || p.starts_with("..")
            || resolve_path(ctx, p).exists()
    })
}

fn git_restore_discards(rest: &[String]) -> bool {
    let mut staged = false;
    let mut worktree = false;
    let mut targets = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let arg = &rest[i];
        if arg == "--staged" || arg == "-S" {
            staged = true;
        } else if arg == "--worktree" || arg == "-W" {
            worktree = true;
        } else if arg.starts_with('-') {
            if matches!(arg.as_str(), "-s" | "--source" | "--conflict" | "--pathspec-from-file") {
                i += 2;
                continue;
            }
        } else {
            targets.push(arg.clone());
        }
        i += 1;
    }
    if targets.is_empty() {
        return false;
    }
    !staged || worktree
}

fn git_branch_force_delete(rest: &[String]) -> bool {
    let has_delete =
        rest.iter().any(|arg| arg == "-d" || arg == "--delete" || arg.starts_with("-D") || arg.starts_with("-d"));
    let has_force = rest.iter().any(|arg| {
        arg == "-f" || arg == "--force" || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('f'))
    });
    rest.iter().any(|arg| arg == "-D" || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('D')))
        || (has_delete && has_force)
}

fn check_overwrite(words: &[String], name: &str, ctx: &RiskContext, unknown_cwd: bool) -> Option<Risk> {
    match name {
        "mv" | "cp" => {
            let args = &words[1..];
            let mut target_dir: Option<String> = None;
            let mut positionals = Vec::new();
            let mut i = 0;
            let mut literal = false;
            while i < args.len() {
                let arg = &args[i];
                if literal {
                    positionals.push(arg.clone());
                    i += 1;
                    continue;
                }
                if arg == "--" {
                    literal = true;
                    i += 1;
                    continue;
                }
                if let Some(dir) = arg.strip_prefix("--target-directory=") {
                    target_dir = Some(dir.to_owned());
                    i += 1;
                    continue;
                }
                if arg == "-t" || arg == "--target-directory" {
                    if i + 1 < args.len() {
                        target_dir = Some(args[i + 1].clone());
                        i += 2;
                    } else {
                        i += 1;
                    }
                    continue;
                }
                if arg.starts_with('-') && arg.len() > 1 {
                    if matches!(arg.as_str(), "-S" | "--suffix") {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    continue;
                }
                positionals.push(arg.clone());
                i += 1;
            }
            if let Some(dir) = target_dir {
                for source in positionals {
                    let Some(file) = Path::new(&source).file_name() else {
                        continue;
                    };
                    let dest = Path::new(&dir).join(file);
                    if overwrites_existing(&dest.to_string_lossy(), ctx, unknown_cwd) {
                        return Some(risk(RiskKind::Overwrite, format!("this overwrites {}", dest.display())));
                    }
                }
                return None;
            }
            if positionals.len() < 2 {
                return None;
            }
            let dest = positionals.last().unwrap().clone();
            let sources = &positionals[..positionals.len() - 1];
            let dest_path = resolve_path(ctx, &dest);
            if fs::metadata(&dest_path).is_ok_and(|meta| meta.is_dir()) {
                for source in sources {
                    let Some(file) = Path::new(source).file_name() else {
                        continue;
                    };
                    let target = dest_path.join(file);
                    if overwrites_existing(&target.to_string_lossy(), ctx, unknown_cwd) {
                        return Some(risk(RiskKind::Overwrite, format!("this overwrites {}", target.display())));
                    }
                }
                None
            } else if sources.iter().any(|source| resolve_path(ctx, source) != dest_path)
                && overwrites_existing(&dest, ctx, unknown_cwd)
            {
                Some(risk(RiskKind::Overwrite, format!("this overwrites {dest}")))
            } else {
                None
            }
        }
        "tee" => {
            let appends = words[1..].iter().any(|arg| {
                arg == "--append"
                    || arg == "-a"
                    || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('a'))
            });
            if appends {
                return None;
            }
            for target in operands(&words[1..], &[]) {
                if overwrites_existing(&target, ctx, unknown_cwd) {
                    return Some(risk(RiskKind::Overwrite, format!("this overwrites {target}")));
                }
            }
            None
        }
        "dd" => {
            for arg in &words[1..] {
                if let Some(target) = arg.strip_prefix("of=")
                    && !is_null_or_temp(target, ctx)
                {
                    return Some(risk(RiskKind::Overwrite, format!("this overwrites {target}")));
                }
            }
            None
        }
        "truncate" => {
            let targets = operands(&words[1..], &["-s", "--size", "-r", "--reference"]);
            if targets.is_empty() || targets.iter().all(|target| is_null_or_temp(target, ctx)) {
                None
            } else {
                Some(risk(RiskKind::Overwrite, "this truncates a file"))
            }
        }
        "rsync" => {
            let deletes =
                words[1..].iter().any(|arg| arg == "--delete" || arg == "--del" || arg.starts_with("--delete-"));
            if !deletes {
                return None;
            }
            let value_flags = [
                "--exclude",
                "--include",
                "--exclude-from",
                "--include-from",
                "-e",
                "--rsh",
                "--filter",
                "-f",
                "--files-from",
                "--log-file",
                "--password-file",
                "-T",
                "--temp-dir",
                "--backup-dir",
                "--suffix",
            ];
            let targets = operands(&words[1..], &value_flags);
            if targets.last().is_some_and(|dest| is_null_or_temp(dest, ctx)) {
                None
            } else {
                Some(risk(RiskKind::Overwrite, "this deletes files at the destination"))
            }
        }
        _ => None,
    }
}

fn gh_positionals(args: &[String]) -> Vec<String> {
    let value_flags = [
        "-R",
        "--repo",
        "--hostname",
        "--color",
        "--jq",
        "--template",
        "-q",
        "-t",
        "--title",
        "-b",
        "--body",
        "--body-file",
        "-F",
        "--base",
        "-B",
        "--head",
        "-H",
        "--labels",
        "-l",
        "--reviewer",
        "-a",
        "--assignee",
        "-m",
        "--milestone",
        "-d",
        "--desc",
        "--notes",
        "--notes-file",
        "--tag",
        "--target",
    ];
    first_positional(args, &value_flags)
}

fn check_publish(words: &[String], name: &str) -> Option<Risk> {
    match name {
        "git" => {
            let (sub, _) = git_sub(&words[1..])?;
            if sub.eq_ignore_ascii_case("push") {
                Some(risk(RiskKind::Publish, "this pushes commits to a remote"))
            } else {
                None
            }
        }
        "npm" | "yarn" | "pnpm" => {
            let positionals =
                first_positional(&words[1..], &["--registry", "--prefix", "-C", "--workspace", "-w", "--tag"]);
            if positionals.first().is_some_and(|p| p == "publish") {
                Some(risk(RiskKind::Publish, "this publishes a package"))
            } else {
                None
            }
        }
        "cargo" => {
            let filtered: Vec<String> = words[1..].iter().filter(|arg| !arg.starts_with('+')).cloned().collect();
            let positionals = first_positional(&filtered, &["--manifest-path", "-Z", "--config", "--target-dir"]);
            if positionals.first().is_some_and(|p| p == "publish") {
                Some(risk(RiskKind::Publish, "this publishes a package"))
            } else {
                None
            }
        }
        "uv" => {
            let positionals = first_positional(&words[1..], &["--directory", "--project", "-C", "--config-file"]);
            if positionals.first().is_some_and(|p| p == "publish") {
                Some(risk(RiskKind::Publish, "this publishes a package"))
            } else {
                None
            }
        }
        "twine" => {
            let positionals = first_positional(
                &words[1..],
                &["-r", "--repository", "--repository-url", "-u", "--username", "-p", "--password"],
            );
            if positionals.first().is_some_and(|p| p == "publish" || p == "upload") {
                Some(risk(RiskKind::Publish, "this publishes a package"))
            } else {
                None
            }
        }
        "gh" => {
            let positionals = gh_positionals(&words[1..]);
            let first = positionals.first().map(String::as_str);
            let second = positionals.get(1).map(String::as_str);
            match (first, second) {
                (Some("pr"), Some("create")) => Some(risk(RiskKind::Publish, "this creates a pull request")),
                (Some("pr"), Some("merge")) => Some(risk(RiskKind::Publish, "this merges a pull request")),
                (Some("release"), Some("create")) => Some(risk(RiskKind::Publish, "this creates a release")),
                (Some("repo"), Some("create")) => Some(risk(RiskKind::Publish, "this creates a repository")),
                (Some("gist"), Some("create")) => Some(risk(RiskKind::Publish, "this creates a gist")),
                _ => None,
            }
        }
        "docker" | "podman" => {
            let value_flags =
                ["--context", "--config", "--host", "-H", "--log-level", "-l", "--tlscacert", "--tlscert", "--tlskey"];
            let positionals = first_positional(&words[1..], &value_flags);
            if positionals.first().is_some_and(|p| p == "push") {
                Some(risk(RiskKind::Publish, "this pushes an image to a registry"))
            } else {
                None
            }
        }
        "vercel" => {
            let args = &words[1..];
            let positionals = first_positional(args, &["--cwd", "--scope", "-S", "--token", "-t"]);
            let first = positionals.first().map(String::as_str);
            let help = args.iter().any(|a| a == "--help" || a == "-h" || a == "--version" || a == "-v");
            let prod = args.iter().any(|a| a == "--prod" || a == "--prebuilt");
            let deploy =
                first.is_some_and(|p| p == "deploy") || (first.is_none() && !help && (args.is_empty() || prod));
            if deploy { Some(risk(RiskKind::Publish, "this deploys the app")) } else { None }
        }
        "wrangler" => {
            let positionals = first_positional(&words[1..], &["--config", "-c", "--env", "-e", "--cwd"]);
            let first = positionals.first().map(String::as_str);
            let second = positionals.get(1).map(String::as_str);
            if first.is_some_and(|p| p == "deploy" || p == "publish")
                || (first == Some("pages") && second == Some("deploy"))
                || (first == Some("versions") && second == Some("upload"))
            {
                Some(risk(RiskKind::Publish, "this deploys the app"))
            } else {
                None
            }
        }
        "fly" | "flyctl" => {
            let positionals = first_positional(&words[1..], &["-a", "--app", "-c", "--config", "-r", "--region"]);
            if positionals.first().is_some_and(|p| p == "deploy" || p == "launch") {
                Some(risk(RiskKind::Publish, "this deploys the app"))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn check_message(words: &[String], name: &str) -> Option<Risk> {
    match name {
        "mail" | "mailx" | "sendmail" => Some(risk(RiskKind::Message, "this sends an email")),
        "osascript" => {
            let joined = words[1..].join(" ").to_ascii_lowercase();
            let parts = split_words(&joined);
            let app = parts.iter().any(|w| w == "messages" || w == "mail");
            let send = parts.iter().any(|w| w == "send" || w == "sending");
            if app && send { Some(risk(RiskKind::Message, "this sends a message")) } else { None }
        }
        "gh" => {
            let positionals = gh_positionals(&words[1..]);
            let first = positionals.first().map(String::as_str);
            let second = positionals.get(1).map(String::as_str);
            if matches!(first, Some("issue") | Some("pr")) && second == Some("comment") {
                Some(risk(RiskKind::Message, "this posts a comment on GitHub"))
            } else {
                None
            }
        }
        "curl" => curl_risk(&words[1..]),
        "wget" => wget_risk(&words[1..]),
        "http" | "https" | "xh" => httpie_risk(&words[1..]),
        _ => None,
    }
}

fn curl_risk(args: &[String]) -> Option<Risk> {
    let value_flags = [
        "-H",
        "--header",
        "-u",
        "--user",
        "-o",
        "--output",
        "-A",
        "--user-agent",
        "-b",
        "--cookie",
        "-c",
        "--cookie-jar",
        "-e",
        "--referer",
        "--connect-timeout",
        "--max-time",
        "-m",
        "--resolve",
        "--cacert",
        "--capath",
        "--cert",
        "--key",
        "--pass",
        "-w",
        "--write-out",
        "--proxy",
        "-x",
        "--preproxy",
        "--socks5",
        "--retry",
        "--retry-delay",
        "--retry-max-time",
        "--limit-rate",
        "--max-filesize",
        "--interface",
        "--config",
        "-K",
        "--ciphers",
        "--tls-max",
        "--dns-servers",
        "--unix-socket",
        "--abstract-unix-socket",
        "--connect-to",
        "--variable",
    ];
    let mut method: Option<String> = None;
    let mut body = false;
    let mut get = false;
    let mut urls = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            urls.extend(args[i + 1..].iter().cloned());
            break;
        }
        if let Some(value) = arg.strip_prefix("--request=") {
            method = Some(value.to_ascii_uppercase());
            i += 1;
            continue;
        }
        if let Some(value) = arg.strip_prefix("-X")
            && !value.is_empty()
        {
            method = Some(value.to_ascii_uppercase());
            i += 1;
            continue;
        }
        if arg == "-X" || arg == "--request" {
            if i + 1 < args.len() {
                method = Some(args[i + 1].to_ascii_uppercase());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if arg == "--get" || arg == "-G" {
            get = true;
            i += 1;
            continue;
        }
        if arg == "--head" || arg == "-I" {
            method = Some("HEAD".into());
            i += 1;
            continue;
        }
        let body_flag = matches!(
            arg.as_str(),
            "--data"
                | "--data-raw"
                | "--data-binary"
                | "--data-urlencode"
                | "--data-ascii"
                | "--json"
                | "-d"
                | "-F"
                | "--form"
                | "--form-string"
                | "-T"
                | "--upload-file"
        ) || arg.starts_with("--data=")
            || arg.starts_with("--json=")
            || arg.starts_with("--form=")
            || arg.starts_with("--upload-file=")
            || (arg.starts_with("-d") && arg.len() > 2)
            || (arg.starts_with("-F") && arg.len() > 2);
        if body_flag {
            body = true;
            if matches!(
                arg.as_str(),
                "--data"
                    | "--data-raw"
                    | "--data-binary"
                    | "--data-urlencode"
                    | "--data-ascii"
                    | "--json"
                    | "-d"
                    | "-F"
                    | "--form"
                    | "--form-string"
                    | "-T"
                    | "--upload-file"
            ) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if arg == "--url" {
            if i + 1 < args.len() {
                urls.push(args[i + 1].clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if value_flags.contains(&arg.as_str()) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        urls.push(arg.clone());
        i += 1;
    }
    let body = body && !get;
    let non_get = match method.as_deref() {
        None | Some("GET") | Some("HEAD") | Some("OPTIONS") => false,
        Some(_) => true,
    };
    if !body && !non_get {
        return None;
    }
    urls.iter().find_map(|url| {
        let host = url_host(url)?;
        if is_local_host(&host) { None } else { Some(risk(RiskKind::Message, format!("sends data to {host}"))) }
    })
}

fn wget_risk(args: &[String]) -> Option<Risk> {
    let value_flags = [
        "--header",
        "-O",
        "--output-document",
        "-o",
        "--output-file",
        "-P",
        "--directory-prefix",
        "-U",
        "--user-agent",
        "--user",
        "--password",
        "--load-cookies",
        "--save-cookies",
        "-t",
        "--tries",
        "-T",
        "--timeout",
        "-w",
        "--wait",
        "-Q",
        "--quota",
        "-l",
        "--level",
        "-A",
        "--accept",
        "-R",
        "--reject",
        "-e",
        "--execute",
        "-i",
        "--input-file",
        "-a",
        "--append-output",
        "--ca-certificate",
        "--certificate",
        "--private-key",
        "--bind-address",
        "--dns-timeout",
        "--connect-timeout",
        "--read-timeout",
    ];
    let mut method: Option<String> = None;
    let mut body = false;
    let mut urls = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            urls.extend(args[i + 1..].iter().cloned());
            break;
        }
        if let Some(value) = arg.strip_prefix("--method=") {
            method = Some(value.to_ascii_uppercase());
            i += 1;
            continue;
        }
        if arg == "--method" {
            if i + 1 < args.len() {
                method = Some(args[i + 1].to_ascii_uppercase());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let body_flag = matches!(arg.as_str(), "--post-data" | "--post-file" | "--body-data" | "--body-file")
            || arg.starts_with("--post-data=")
            || arg.starts_with("--post-file=")
            || arg.starts_with("--body-data=")
            || arg.starts_with("--body-file=");
        if body_flag {
            body = true;
            if matches!(arg.as_str(), "--post-data" | "--post-file" | "--body-data" | "--body-file") {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if value_flags.contains(&arg.as_str()) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        urls.push(arg.clone());
        i += 1;
    }
    let non_get = match method.as_deref() {
        None | Some("GET") | Some("HEAD") | Some("OPTIONS") => false,
        Some(_) => true,
    };
    if !body && !non_get {
        return None;
    }
    urls.iter().find_map(|url| {
        let host = url_host(url)?;
        if is_local_host(&host) { None } else { Some(risk(RiskKind::Message, format!("sends data to {host}"))) }
    })
}

fn httpie_risk(args: &[String]) -> Option<Risk> {
    let value_flags = [
        "-a",
        "--auth",
        "--session",
        "--session-read-only",
        "-o",
        "--output",
        "--pretty",
        "--style",
        "-p",
        "--print",
        "--verify",
        "--cert",
        "--cert-key",
        "--proxy",
        "--timeout",
        "--boundary",
        "--format-options",
        "--default-scheme",
    ];
    let mut positionals = Vec::new();
    let mut raw_body = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            positionals.extend(args[i + 1..].iter().cloned());
            break;
        }
        if arg == "--raw" {
            raw_body = true;
            i += 2;
            continue;
        }
        if value_flags.contains(&arg.as_str()) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        positionals.push(arg.clone());
        i += 1;
    }
    const METHODS: [&str; 9] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE", "CONNECT"];
    let mut method: Option<String> = None;
    let mut rest = positionals.as_slice();
    if let Some(first) = rest.first() {
        let upper = first.to_ascii_uppercase();
        if METHODS.contains(&upper.as_str()) {
            method = Some(upper);
            rest = &rest[1..];
        }
    }
    let url = rest.first()?;
    let mut body = raw_body;
    for item in &rest[1..] {
        if item.starts_with('@') || item.contains(":=") || (item.contains('=') && !item.contains("==")) {
            body = true;
        }
    }
    let non_get = match method.as_deref() {
        None | Some("GET") | Some("HEAD") | Some("OPTIONS") => false,
        Some(_) => true,
    };
    if !body && !non_get {
        return None;
    }
    let host = url_host(url)?;
    if is_local_host(&host) { None } else { Some(risk(RiskKind::Message, format!("sends data to {host}"))) }
}

fn url_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let without_scheme = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        rest
    } else {
        trimmed
    };
    let authority = without_scheme.split(['/', '?', '#']).next().unwrap_or(without_scheme);
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    if host_port.is_empty() {
        return None;
    }
    if let Some(rest) = host_port.strip_prefix('[') {
        return rest.split(']').next().filter(|host| !host.is_empty()).map(str::to_owned);
    }
    let host = host_port.split(':').next().unwrap_or(host_port);
    if host.is_empty() || host.contains(' ') { None } else { Some(host.to_owned()) }
}

fn is_local_host(host: &str) -> bool {
    let host = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "::1"
        || host == "0:0:0:0:0:0:0:1"
        || host == "::"
        || host == "0.0.0.0"
        || host.starts_with("127.")
}

// ---------------------------------------------------------------------------
// Keyword helpers

fn split_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            current.extend(ch.to_lowercase());
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn security_words(text: &str) -> bool {
    split_words(text).iter().any(|word| {
        word == "lock"
            || word == "locks"
            || word == "unlock"
            || word == "unlocks"
            || word.starts_with("unlock")
            || word == "alarm"
            || word.starts_with("alarm")
            || word == "garage"
            || word.starts_with("garage")
            || word == "door"
            || word.starts_with("door")
    })
}

fn money_words(text: &str) -> bool {
    split_words(text).iter().any(|word| {
        matches!(
            word.as_str(),
            "pay"
                | "payment"
                | "payments"
                | "paypal"
                | "venmo"
                | "cashapp"
                | "gpay"
                | "transfer"
                | "transfers"
                | "checkout"
                | "purchase"
                | "purchases"
                | "buy"
        )
    })
}

const FILE_EXTS: [&str; 38] = [
    "txt", "md", "rst", "rs", "py", "js", "ts", "tsx", "jsx", "json", "toml", "yaml", "yml", "html", "htm", "css",
    "sh", "lock", "log", "csv", "xml", "pdf", "png", "jpg", "jpeg", "gif", "webp", "svg", "zip", "tar", "gz", "sql",
    "db", "sqlite", "bak", "tmp", "ini", "cfg",
];

const SECURITY_DOMAINS: [&str; 9] =
    ["lock", "unlock", "alarm_control_panel", "alarm", "cover", "garage", "garage_door", "door", "siren"];

const MONEY_DOMAINS: [&str; 5] = ["pay", "payment", "transfer", "checkout", "purchase"];

const HA_DOMAINS: [&str; 26] = [
    "lock",
    "unlock",
    "alarm_control_panel",
    "alarm",
    "cover",
    "garage",
    "garage_door",
    "door",
    "siren",
    "switch",
    "light",
    "fan",
    "climate",
    "media_player",
    "scene",
    "script",
    "automation",
    "input_boolean",
    "input_select",
    "button",
    "number",
    "select",
    "camera",
    "vacuum",
    "pay",
    "payment",
];

const SERVICE_WORDS: [&str; 18] = [
    "lock",
    "unlock",
    "turn_on",
    "turn_off",
    "toggle",
    "open",
    "close",
    "open_cover",
    "close_cover",
    "stop",
    "start",
    "arm_away",
    "arm_home",
    "arm_night",
    "disarm",
    "trigger",
    "set_cover_position",
    "set_position",
];

fn looks_like_service_token(raw: &str) -> bool {
    let token = raw.trim_matches(|c| matches!(c, '"' | '\'' | '{' | '}' | '[' | ']' | '(' | ')' | ',' | ';'));
    if token.contains("://")
        || token.starts_with("./")
        || token.starts_with("../")
        || token.starts_with('/')
        || token.starts_with('~')
    {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    let Some((domain, _)) = lower.split_once('.') else {
        return false;
    };
    let domain = domain.split(['/', ':']).next().unwrap_or(domain);
    HA_DOMAINS.contains(&domain) || MONEY_DOMAINS.contains(&domain)
}

fn classify_token(raw: &str) -> Option<RiskKind> {
    let token = raw.trim_matches(|c| matches!(c, '"' | '\'' | '{' | '}' | '[' | ']' | '(' | ')' | ',' | ';'));
    if token.is_empty() {
        return None;
    }
    let lower = token.to_ascii_lowercase();
    if (lower.starts_with('/') || lower.starts_with("./") || lower.starts_with("../") || lower.starts_with('~'))
        && !lower.contains("://")
    {
        return None;
    }
    let first_domain = lower.split(['.', '/', ':', '?']).next().unwrap_or("");
    if lower.contains('.') && SECURITY_DOMAINS.contains(&first_domain) {
        let rest = lower.split_once('.').map_or("", |(_, rest)| rest);
        if first_domain == "cover" {
            if security_words(rest) {
                return Some(RiskKind::Security);
            }
        } else if SERVICE_WORDS.contains(&rest)
            || security_words(rest)
            || !extension(&lower).is_some_and(|ext| FILE_EXTS.contains(&ext.as_str()))
        {
            return Some(RiskKind::Security);
        } else {
            return None;
        }
    }
    if lower.contains('.') && MONEY_DOMAINS.contains(&first_domain) {
        let rest = lower.split_once('.').map_or("", |(_, rest)| rest);
        if money_words(rest) || !extension(&lower).is_some_and(|ext| FILE_EXTS.contains(&ext.as_str())) {
            return Some(RiskKind::Money);
        }
        return None;
    }
    if extension(&lower).is_some_and(|ext| FILE_EXTS.contains(&ext.as_str())) {
        return None;
    }
    if security_words(&lower) {
        return Some(RiskKind::Security);
    }
    if money_words(&lower) {
        return Some(RiskKind::Money);
    }
    None
}

fn extension(lower: &str) -> Option<String> {
    let last = lower.rsplit('.').next()?;
    let end = last.find(['/', ':', '?', '&']).unwrap_or(last.len());
    let ext = &last[..end];
    if ext.is_empty() || ext.len() > 8 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        None
    } else {
        Some(ext.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Unparseable shell fallback

fn fallback_risk(command: &str) -> Option<Risk> {
    let lower = command.to_ascii_lowercase();
    let words = split_words(&lower);
    let has = |word: &str| words.iter().any(|w| w == word);
    let sequence = |pattern: &[&str]| {
        !pattern.is_empty()
            && words
                .windows(pattern.len())
                .any(|window| window.iter().zip(pattern.iter()).all(|(left, right)| left == right))
    };
    if has("unlock") || has("lock") || has("alarm") || has("garage") || has("door") {
        return Some(risk(RiskKind::Security, "this controls a security device"));
    }
    if (has("pay") || has("payment") || has("transfer") || has("checkout") || has("purchase"))
        && !sequence(&["git", "checkout"])
    {
        return Some(risk(RiskKind::Money, "this makes a payment or transfer"));
    }
    if has("rm")
        || has("rmdir")
        || has("unlink")
        || has("trash")
        || has("shred")
        || has("delete")
        || has("remove")
        || has("dropdb")
        || sequence(&["git", "clean"])
        || sequence(&["git", "reset", "hard"])
        || (sequence(&["git", "branch"]) && has("d"))
        || sequence(&["git", "stash", "drop"])
        || sequence(&["git", "stash", "clear"])
        || sequence(&["git", "worktree", "remove"])
        || sequence(&["gh", "repo", "delete"])
        || (has("docker") && (has("rm") || has("rmi") || has("prune")))
        || sequence(&["kubectl", "delete"])
        || sequence(&["diskutil", "erase"])
        || lower.contains("drop table")
        || lower.contains("drop database")
    {
        return Some(risk(RiskKind::Delete, "this deletes data"));
    }
    if lower.contains("dd of=") || has("truncate") || (has("rsync") && has("delete")) {
        return Some(risk(RiskKind::Overwrite, "this overwrites data"));
    }
    if sequence(&["git", "push"])
        || sequence(&["npm", "publish"])
        || sequence(&["cargo", "publish"])
        || sequence(&["uv", "publish"])
        || sequence(&["twine", "publish"])
        || sequence(&["twine", "upload"])
        || sequence(&["gh", "pr", "create"])
        || sequence(&["gh", "pr", "merge"])
        || sequence(&["gh", "release", "create"])
        || sequence(&["gh", "repo", "create"])
        || sequence(&["gh", "gist", "create"])
        || sequence(&["docker", "push"])
        || has("vercel")
        || has("wrangler")
        || (has("fly") && (has("deploy") || has("launch")))
    {
        return Some(risk(RiskKind::Publish, "this publishes or pushes"));
    }
    if has("mail")
        || has("sendmail")
        || has("osascript")
        || sequence(&["gh", "issue", "comment"])
        || sequence(&["gh", "pr", "comment"])
        || ((has("curl") || has("wget") || has("http") || has("https") || has("xh"))
            && (has("post")
                || has("put")
                || has("patch")
                || has("delete")
                || has("data")
                || has("method")
                || has("form")
                || has("upload")))
    {
        return Some(risk(RiskKind::Message, "this sends a message"));
    }
    None
}
