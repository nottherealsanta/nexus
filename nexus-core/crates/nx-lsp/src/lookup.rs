//! Code lookups through the shared language servers.
//!
//! `lookup` turns one request (symbols, definition, references, implementations, hover or diagnostics) into a
//! JSON object. Every returned location is checked against the caller's read rules, and no request here ever
//! prompts.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use nx_base::compat::py_repr;
use nx_types::ToolError;
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::client::{
    CONTENT_MODIFIED, LspClient, LspError, file_uri, offset_from_position, position_from_offset, resolve, uri_to_path,
};
use crate::manager::{AcquireResult, LspManager, read_text};
use crate::servers::{LanguageTable, ServerSpec, find_root, has_marker, suffix};

const ACTIONS: [&str; 6] = ["symbols", "definition", "references", "implementations", "hover", "diagnostics"];
const ARGUMENTS: [&str; 7] = ["action", "path", "symbol", "query", "line", "language", "limit"];
const SYMBOL_ACTIONS: [&str; 4] = ["definition", "references", "implementations", "hover"];
const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 500;
const TIME_LIMIT: Duration = Duration::from_secs(30);
const ACQUIRE_WAIT: Duration = Duration::from_secs(20);
const RETRY_DELAY: Duration = Duration::from_millis(250);
const SERVER_CANCELLED: i64 = -32802;
const PUSH_DIAGNOSTICS_WAIT: Duration = Duration::from_secs(3);
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PROJECTS: usize = 4;
const MAX_SCANNED_DIRS: usize = 2000;
const TEXT_SEARCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SEARCH_BYTES: usize = 8 * 1024 * 1024;
const TEXT_LIMIT: usize = 200;
const HOVER_LIMIT: usize = 4000;
const MESSAGE_LIMIT: usize = 1000;
const SKIPPED_DIRS: [&str; 8] =
    ["node_modules", "target", "venv", "__pycache__", "build", "dist", "vendor", "site-packages"];
const SYMBOL_KINDS: [&str; 26] = [
    "file",
    "module",
    "namespace",
    "package",
    "class",
    "method",
    "property",
    "field",
    "constructor",
    "enum",
    "interface",
    "function",
    "variable",
    "constant",
    "string",
    "number",
    "boolean",
    "array",
    "object",
    "key",
    "null",
    "enum member",
    "struct",
    "event",
    "operator",
    "type parameter",
];

fn capability(method: &str) -> &'static str {
    match method {
        "textDocument/documentSymbol" => "documentSymbolProvider",
        "workspace/symbol" => "workspaceSymbolProvider",
        "textDocument/definition" => "definitionProvider",
        "textDocument/references" => "referencesProvider",
        "textDocument/implementation" => "implementationProvider",
        _ => "hoverProvider",
    }
}

/// "allow", "ask" or "deny" for reading a path; never prompts.
pub type ReadAction = Arc<dyn Fn(&Path) -> String + Send + Sync>;

#[derive(Clone)]
struct Item {
    path: PathBuf,
    line: i64,
    end_line: i64,
    name: String,
    kind: String,
    severity: Option<&'static str>,
    /// Text that does not come from a source line (diagnostics, hover).
    message: Option<String>,
    /// Tells two references on one line apart.
    column: i64,
}

impl Item {
    fn new(path: PathBuf, line: i64, end_line: i64, name: &str, kind: &str) -> Self {
        Self { path, line, end_line, name: name.into(), kind: kind.into(), severity: None, message: None, column: 0 }
    }
}

#[derive(Clone)]
struct Symbol {
    name: String,
    kind: &'static str,
    /// 0-based lines of the whole declaration.
    start: i64,
    end: i64,
    end_character: i64,
    /// 0-based line of the name, when the server says.
    selection: Option<i64>,
    containers: Vec<String>,
}

impl Symbol {
    fn name_line(&self) -> i64 {
        self.selection.unwrap_or(self.start)
    }
}

#[derive(Clone)]
struct Project {
    language: String,
    root: PathBuf,
}

struct Match {
    project: Project,
    item: Item,
    symbol: Symbol,
    container: Option<String>,
}

enum Fail {
    /// Ends a lookup early with a status and a reason.
    Stop(&'static str, String),
    Tool(String),
    Lsp(LspError),
}

impl From<LspError> for Fail {
    fn from(error: LspError) -> Self {
        Self::Lsp(error)
    }
}

fn stop(status: &'static str, reason: impl Into<String>) -> Fail {
    Fail::Stop(status, reason.into())
}

type Answer<T> = Result<T, Fail>;

// --- arguments -----------------------------------------------------------------------------------------------

#[derive(Debug)]
struct Args {
    action: String,
    path: Option<String>,
    symbol: Option<String>,
    query: Option<String>,
    language: Option<String>,
    line: Option<i64>,
    limit: i64,
}

fn validate(args: &Value) -> Result<Args, ToolError> {
    let fail = |message: String| Err(ToolError(message));
    let Some(args) = args.as_object() else { return fail("lsp arguments must be named".into()) };
    let mut unknown: Vec<&str> = args.keys().map(String::as_str).filter(|k| !ARGUMENTS.contains(k)).collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return fail(format!("lsp: unknown argument(s): {}", unknown.join(", ")));
    }
    let mut texts: HashMap<&str, String> = HashMap::new();
    for key in ["action", "path", "symbol", "query", "language"] {
        match args.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if !nx_base::compat::py_strip(s).is_empty() && !s.contains('\0') => {
                texts.insert(key, s.clone());
            }
            Some(_) => return fail(format!("lsp: {key} must be a non-empty string")),
        }
    }
    let mut numbers: HashMap<&str, i64> = HashMap::new();
    for key in ["line", "limit"] {
        match args.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::Number(n)) if !n.to_string().contains(['.', 'e', 'E']) => {
                let negative = n.to_string().starts_with('-');
                numbers.insert(key, n.as_i64().unwrap_or(if negative { i64::MIN } else { i64::MAX }));
            }
            Some(_) => return fail(format!("lsp: {key} must be an integer")),
        }
    }
    let action = texts.remove("action").unwrap_or_default();
    if !ACTIONS.contains(&action.as_str()) {
        return fail(format!("lsp: action must be one of {}", ACTIONS.join(", ")));
    }
    let line = numbers.get("line").copied();
    if line.is_some_and(|l| l < 1) {
        return fail("lsp: line must be 1 or more".into());
    }
    let limit = numbers.get("limit").copied().unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return fail(format!("lsp: limit must be between 1 and {MAX_LIMIT}"));
    }
    let (path, symbol, query) = (texts.remove("path"), texts.remove("symbol"), texts.remove("query"));
    if action == "symbols" && path.is_none() && query.is_none() {
        return fail("lsp: symbols needs path or query".into());
    }
    if SYMBOL_ACTIONS.contains(&action.as_str()) && symbol.is_none() {
        return fail(format!("lsp: {action} needs symbol"));
    }
    if action == "diagnostics" && path.is_none() {
        return fail("lsp: diagnostics needs path".into());
    }
    Ok(Args { action, path, symbol, query, language: texts.remove("language"), line, limit })
}

// --- text helpers --------------------------------------------------------------------------------------------

/// Lines as `(character offset, text)`, split at `\r\n`, `\r` and `\n`.
fn line_offsets(text: &str) -> Vec<(usize, String)> {
    let mut lines = Vec::new();
    let (mut start, mut offset, mut line) = (0, 0, String::new());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        offset += 1;
        if c == '\n' || c == '\r' {
            if c == '\r' && chars.next_if_eq(&'\n').is_some() {
                offset += 1;
            }
            lines.push((start, std::mem::take(&mut line)));
            start = offset;
        } else {
            line.push(c);
        }
    }
    lines.push((start, line));
    lines
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The byte offset of the first whole-word occurrence of `name` (`(?<!\w)name(?!\w)`).
fn find_word(text: &str, name: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = text.get(from..)?.find(name).map(|at| at + from) {
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            return Some(at);
        }
        from = at + text[at..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

fn chars_before(text: &str, byte: usize) -> usize {
    text.get(..byte).map_or(0, |t| t.chars().count())
}

fn clip(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        None => text.to_owned(),
        Some(_) => text.chars().take(limit - 1).chain(['…']).collect(),
    }
}

/// A symbol's name as (line, character offset); flat symbol answers only give the whole declaration.
fn find_name(lines: &[(usize, String)], symbol: &Symbol) -> Option<(usize, usize)> {
    let (first, last) = match symbol.selection {
        None => (symbol.start, symbol.end),
        Some(line) => (line, line),
    };
    let declaration = Regex::new(&format!(
        r"(?:\b(?:def|class|fn|struct|enum|trait|mod|type|const|static|union)\s+|macro_rules!\s*)({})",
        regex::escape(&symbol.name)
    ))
    .ok()?;
    let mut fallback = None;
    let end = last.saturating_add(1).clamp(0, lines.len() as i64) as usize;
    for (index, (start, line)) in lines.iter().enumerate().take(end).skip(first.max(0) as usize) {
        if !line.contains(&symbol.name) {
            continue;
        }
        let declared = declaration.captures_iter(line).find_map(|c| {
            let name = c.get(1)?;
            (!line[name.end()..].chars().next().is_some_and(is_word)).then(|| name.start())
        });
        if let Some(at) = declared {
            return Some((index, start + chars_before(line, at)));
        }
        let comment = line.trim_start().starts_with("//") || line.trim_start().starts_with('#');
        if fallback.is_none()
            && !comment
            && let Some(at) = find_word(line, &symbol.name)
        {
            fallback = Some((index, start + chars_before(line, at)));
        }
    }
    fallback
}

/// `impl<T> Trait for Foo<T>` and `Foo<T>` both name `Foo`.
fn container_name(name: &str) -> String {
    let mut name = name.to_owned();
    if let (Some(open), Some(close)) = (name.find('<'), name.rfind('>'))
        && open < close
    {
        name.replace_range(open..=close, "");
    }
    let name = name.trim().split(" for ").last().unwrap_or("");
    let name = name.strip_prefix("impl ").unwrap_or(name).trim();
    name.rsplit("::").next().unwrap_or("").rsplit('.').next().unwrap_or("").to_owned()
}

fn containers_match(have: &[String], wanted: &[String]) -> bool {
    wanted.is_empty() || {
        let have: Vec<String> = have.iter().map(|h| container_name(h)).collect();
        have.ends_with(wanted)
    }
}

fn split_name(text: &str) -> Vec<String> {
    text.replace("::", ".").split('.').map(str::to_owned).collect()
}

fn int(value: &Value) -> Option<i64> {
    value.as_i64().filter(|n| (0..=i64::from(u32::MAX)).contains(n))
}

/// The start line of a range, when the range is well formed.
fn valid_span(span: &Value) -> bool {
    int(&span["start"]["line"]).is_some() && int(&span["end"]["line"]).is_some()
}

fn symbol_of(node: &Value, span: &Value, containers: Vec<String>) -> Option<Symbol> {
    Some(Symbol {
        name: node["name"].as_str()?.to_owned(),
        kind: node["kind"]
            .as_u64()
            .and_then(|k| SYMBOL_KINDS.get((k as usize).checked_sub(1)?))
            .copied()
            .unwrap_or("symbol"),
        start: int(&span["start"]["line"])?,
        end: int(&span["end"]["line"])?,
        end_character: int(&span["end"]["character"]).unwrap_or(0),
        selection: int(&node["selectionRange"]["start"]["line"]),
        containers,
    })
}

type Flat = ((i64, i64), (i64, i64), Symbol);

/// Both documentSymbol shapes as a flat list that knows each symbol's containers.
fn outline_of(result: &Value) -> Vec<Symbol> {
    fn walk(node: &Value, containers: Vec<String>, found: &mut Vec<Symbol>, flat: &mut Vec<Flat>) {
        let span = if node["range"].is_object() { &node["range"] } else { &node["location"]["range"] };
        let Some(symbol) = symbol_of(node, span, containers.clone()) else { return };
        if node.get("location").is_some() {
            let start = (symbol.start, int(&span["start"]["character"]).unwrap_or(0));
            flat.push((start, (symbol.end, symbol.end_character), symbol));
            return;
        }
        let mut inner = containers;
        inner.push(symbol.name.clone());
        found.push(symbol);
        for child in node["children"].as_array().into_iter().flatten() {
            walk(child, inner.clone(), found, flat);
        }
    }
    let (mut found, mut flat) = (Vec::new(), Vec::new());
    for node in result.as_array().into_iter().flatten() {
        walk(node, Vec::new(), &mut found, &mut flat);
    }
    // A flat answer (no hierarchy) still nests by range.
    flat.sort_by_key(|(start, end, _)| (*start, (-end.0, -end.1)));
    let mut stack: Vec<((i64, i64), String)> = Vec::new();
    for (_, end, mut symbol) in flat {
        while stack.last().is_some_and(|(open, _)| *open < end) {
            stack.pop();
        }
        symbol.containers = stack.iter().map(|(_, name)| name.clone()).collect();
        stack.push((end, symbol.name.clone()));
        found.push(symbol);
    }
    found
}

/// Location, Location[] or LocationLink[] as (path, range).
fn locations_of(result: &Value) -> Vec<(PathBuf, Value)> {
    let single;
    let entries: &[Value] = match result {
        Value::Object(_) => {
            single = [result.clone()];
            &single
        }
        Value::Array(entries) => entries,
        _ => &[],
    };
    entries
        .iter()
        .filter_map(|entry| {
            let uri = entry["targetUri"].as_str().filter(|u| !u.is_empty()).or_else(|| entry["uri"].as_str())?;
            let span = if entry["targetSelectionRange"].is_object() {
                &entry["targetSelectionRange"]
            } else {
                &entry["range"]
            };
            if !valid_span(span) {
                return None;
            }
            Some((uri_to_path(uri).ok()?, span.clone()))
        })
        .collect()
}

fn lines_of(span: &Value) -> (i64, i64) {
    let start = int(&span["start"]["line"]).unwrap_or(0);
    let mut last = int(&span["end"]["line"]).unwrap_or(start);
    if int(&span["end"]["character"]).unwrap_or(0) == 0 && last > start {
        last -= 1;
    }
    (start + 1, last + 1)
}

fn start_line(span: &Value) -> i64 {
    int(&span["start"]["line"]).unwrap_or(0)
}

fn hover_text(result: &Value) -> String {
    let contents = &result["contents"];
    let parts = match contents.as_array() {
        Some(list) => list.iter().collect::<Vec<_>>(),
        None => vec![contents],
    };
    parts
        .into_iter()
        .filter_map(|part| if part.is_object() { part["value"].as_str() } else { part.as_str() })
        .map(nx_base::compat::py_strip)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

// --- text search ---------------------------------------------------------------------------------------------

/// Workspace-relative files containing `text`, by ripgrep; None when it cannot say.
async fn files_containing(workspace: &Path, text: &str, extensions: &[String], word: bool) -> Option<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    let rg = tokio::task::spawn_blocking(|| nx_base::executables::find("rg")).await.ok()??;
    let mut command = tokio::process::Command::new(rg);
    command.args(["--no-config", "--files-with-matches", "--null", "--no-messages", "--fixed-strings"]);
    if word {
        command.args(["--case-sensitive", "--word-regexp"]);
    } else {
        command.arg("--ignore-case");
    }
    // A type, unlike --glob, does not override .gitignore or include hidden files.
    let mut sorted = extensions.to_vec();
    sorted.sort();
    sorted.dedup();
    for extension in sorted {
        command.arg("--type-add").arg(format!("lsp:*{extension}"));
    }
    command.args(["--type", "lsp", "-e", text, "--", "."]);
    command.current_dir(workspace).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut process = command.kill_on_drop(true).spawn().ok()?;
    let mut stdout = process.stdout.take()?;
    let mut output = Vec::new();
    let code = tokio::time::timeout(TEXT_SEARCH_TIMEOUT, async {
        let mut chunk = vec![0; 64 * 1024];
        loop {
            let n = stdout.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            output.extend_from_slice(&chunk[..n]);
            if output.len() > MAX_SEARCH_BYTES {
                return None;
            }
        }
        process.wait().await.ok()?.code()
    })
    .await
    .ok()
    .flatten();
    let Some(code) = code else {
        let _ = process.kill().await;
        return None;
    };
    if code != 0 && code != 1 {
        return None;
    }
    Some(
        output
            .split(|b| *b == 0)
            .filter(|name| !name.is_empty())
            .map(|name| PathBuf::from(std::ffi::OsString::from_vec(name.to_vec())))
            .collect(),
    )
}

// --- one lookup ----------------------------------------------------------------------------------------------

type Lines = Arc<Vec<(usize, String)>>;
type Location = (PathBuf, Value);

struct Lookup<'a> {
    manager: &'a LspManager,
    workspace: PathBuf,
    args: Args,
    read_action: ReadAction,
    deadline: Instant,
    table: Option<LanguageTable>,
    files: HashMap<PathBuf, (Option<Arc<String>>, Lines)>,
    actions: HashMap<PathBuf, &'static str>,
    servers: Vec<String>,
    notes: Vec<String>,
    hidden: HashSet<(PathBuf, i64)>,
    indexing: bool,
    /// Why an answer may miss something.
    incomplete: Option<String>,
    /// Language and root of the last acquired server.
    current: Option<(Option<String>, Option<String>)>,
    /// A directory given as `path`: which projects to search.
    directory: Option<PathBuf>,
}

fn supports(client: &LspClient, method: &str) -> bool {
    !matches!(client.server_capabilities().get(capability(method)), None | Some(Value::Null | Value::Bool(false)))
        || client.registrations().iter().any(|item| item["method"] == method)
}

impl Lookup<'_> {
    // --- shared plumbing ----------------------------------------------------------------------------------

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    async fn load(&mut self, path: &Path) -> (Option<Arc<String>>, Lines) {
        if let Some(found) = self.files.get(path) {
            return found.clone();
        }
        let owned = path.to_path_buf();
        let loaded = tokio::task::spawn_blocking(move || {
            let small = std::fs::metadata(&owned).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE_BYTES);
            match small.then(|| read_text(&owned)).flatten() {
                Some(text) => {
                    let lines = line_offsets(&text);
                    (Some(Arc::new(text)), Arc::new(lines))
                }
                None => (None, Lines::default()),
            }
        })
        .await
        .unwrap_or_default();
        self.files.insert(path.to_path_buf(), loaded.clone());
        loaded
    }

    async fn text(&mut self, path: &Path) -> Option<Arc<String>> {
        self.load(path).await.0
    }

    /// The file's lines, split once per lookup; empty when it cannot be read.
    async fn lines(&mut self, path: &Path) -> Lines {
        self.load(path).await.1
    }

    fn permission(&mut self, path: &Path) -> &'static str {
        if let Some(action) = self.actions.get(path) {
            return action;
        }
        let action = match (self.read_action)(path).as_str() {
            "allow" => "allow",
            "ask" => "ask",
            _ => "deny",
        };
        self.actions.insert(path.to_path_buf(), action);
        action
    }

    /// Drop denied locations, counting them without naming the file.
    fn visible(&mut self, items: Vec<Item>) -> Vec<Option<Item>> {
        items
            .into_iter()
            .map(|mut item| {
                let path = resolve(&item.path);
                if self.permission(&path) == "deny" {
                    self.hidden.insert((path, item.line));
                    return None;
                }
                item.path = path;
                Some(item)
            })
            .collect()
    }

    fn display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.workspace) {
            Ok(relative) if relative.as_os_str().is_empty() => ".".into(),
            Ok(relative) => relative.to_string_lossy().into_owned(),
            Err(_) => path.to_string_lossy().into_owned(),
        }
    }

    fn folder(&self, path: &Path) -> String {
        if path == self.workspace { "the workspace root".into() } else { self.display(path) }
    }

    async fn acquire(&mut self, path: &Path, language: Option<&str>) -> AcquireResult {
        let wait = ACQUIRE_WAIT.min(self.remaining());
        let result = self.manager.acquire(path, language, Some(wait)).await;
        if let Some(server) = &result.server {
            let mut name = Path::new(server).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(client) = &result.client
                && let Some(reported) = client.server_info().get("name").and_then(Value::as_str)
                && !reported.is_empty()
            {
                name = reported.to_owned();
            }
            if !self.servers.contains(&name) {
                self.servers.push(name);
            }
        }
        if result.status == "indexing" {
            self.indexing = true;
        }
        if !result.fresh {
            self.incomplete = Some("the project could not be checked for changes made on disk in time".into());
        }
        self.current = Some((result.language.clone(), result.root.clone()));
        result
    }

    fn usable(&mut self, result: &AcquireResult) -> Answer<Arc<LspClient>> {
        match &result.client {
            Some(client) if result.status != "unavailable" => {
                if result.status == "indexing"
                    && let Some(reason) = &result.reason
                {
                    self.notes.push(format!("{}.", reason.trim_end_matches('.')));
                }
                Ok(client.clone())
            }
            _ => {
                let status = if result.status == "indexing" { "indexing" } else { "unavailable" };
                Err(stop(status, result.reason.clone().unwrap_or_else(|| "no language server is available".into())))
            }
        }
    }

    /// rust-analyzer answers "content modified" or "server cancelled" while it is still loading.
    async fn request(&self, client: &LspClient, method: &str, params: Value) -> Answer<Value> {
        if !supports(client, method) {
            return Err(stop("unsupported", format!("the language server does not support {method}")));
        }
        loop {
            let timeout = self.remaining().max(Duration::from_millis(100));
            match client.request(method, params.clone(), Some(timeout)).await {
                Err(LspError::JsonRpc { code: Some(CONTENT_MODIFIED | SERVER_CANCELLED), .. }) => {
                    if self.remaining() <= RETRY_DELAY {
                        return Err(stop("indexing", "the language server is still updating (content modified)"));
                    }
                }
                other => return Ok(other?),
            }
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }

    async fn open(&mut self, client: &LspClient, path: &Path, language: &str) -> Answer<()> {
        self.manager.sync_file(path).await;
        if !client.has_document(&file_uri(path))
            && let Some(text) = self.text(path).await
            && !client.has_document(&file_uri(path))
        {
            client.open_document(path, &text, language, 1).await?;
        }
        Ok(())
    }

    async fn outline(&self, client: &LspClient, path: &Path) -> Answer<Vec<Symbol>> {
        let params = json!({"textDocument": {"uri": file_uri(path)}});
        Ok(outline_of(&self.request(client, "textDocument/documentSymbol", params).await?))
    }

    /// The item for a symbol, on the name's line rather than a decorator or doc comment.
    async fn symbol_item(&mut self, path: &Path, symbol: &Symbol) -> Item {
        let mut line = symbol.name_line();
        let end = symbol.end - i64::from(symbol.end_character == 0 && symbol.end > symbol.start);
        if symbol.selection.is_none()
            && self.permission(path) == "allow"
            && let Some((found, _)) = find_name(&self.lines(path).await, symbol)
        {
            line = found as i64;
        }
        Item::new(path.to_path_buf(), line + 1, end.max(line) + 1, &symbol.name, symbol.kind)
    }

    // --- projects (no path) -------------------------------------------------------------------------------

    async fn projects(&mut self, text: &str, word: bool) -> Answer<Vec<Project>> {
        let Some(table) = self.table.as_ref() else { return Err(stop("unavailable", "no table")) };
        let language = self.args.language.clone();
        if !table.enabled {
            return Err(stop("unavailable", "LSP is disabled ([lsp] enabled = false)"));
        }
        let specs: Vec<ServerSpec> = table
            .specs
            .iter()
            .filter(|s| s.enabled && language.as_ref().is_none_or(|l| *l == s.language))
            .cloned()
            .collect();
        if specs.is_empty() {
            let name = language.unwrap_or_else(|| "any language".into());
            return Err(stop("unavailable", format!("no enabled language server for {name}")));
        }
        let mut running = self.manager.running();
        running.retain(|(language, _)| specs.iter().any(|s| &s.language == language));
        let base = self.directory.clone().unwrap_or_else(|| self.workspace.clone());
        let mut candidates = {
            let (specs, running, base, directory) =
                (specs.clone(), running.clone(), base.clone(), self.directory.is_some());
            tokio::task::spawn_blocking(move || scan(&specs, running, &base, directory)).await.unwrap_or_default()
        };
        if candidates.is_empty() {
            let place = match &self.directory {
                None => "in the workspace".into(),
                Some(_) => format!("at {}", self.folder(&base)),
            };
            return Err(stop("unavailable", format!("no project for an enabled language was found {place}")));
        }
        let mut narrowed = true;
        if candidates.len() > 1 {
            let extensions: Vec<String> = specs.iter().flat_map(|s| s.extensions.clone()).collect();
            match files_containing(&base, text, &extensions, word).await {
                None => narrowed = false,
                Some(files) => {
                    let running: HashSet<(String, PathBuf)> =
                        running.iter().map(|(l, r)| (l.clone(), resolve(r))).collect();
                    let files: Vec<PathBuf> =
                        files.iter().map(|f| base.join(f.strip_prefix(".").unwrap_or(f))).collect();
                    candidates = narrow(&candidates, &specs, &running, &files);
                    if candidates.is_empty() {
                        return Err(stop("not_found", "no project file contains the name"));
                    }
                }
            }
        }
        let skipped = candidates.len().saturating_sub(MAX_PROJECTS);
        candidates.truncate(MAX_PROJECTS);
        let listed: Vec<String> =
            candidates.iter().map(|p| format!("{} at {}", p.language, self.folder(&p.root))).collect();
        let mut note = format!("Searched projects: {}", listed.join(", "));
        if skipped > 0 {
            note.push_str(&format!("; {skipped} more were skipped"));
        }
        note.push('.');
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
        if !narrowed {
            self.notes.push("Projects were not narrowed by text search.".into());
        }
        Ok(candidates)
    }

    async fn search_project(
        &mut self,
        project: &Project,
        query: &str,
        exact: bool,
        matches: &mut Vec<Match>,
        answered: &mut bool,
    ) -> Answer<()> {
        let result = self.acquire(&project.root, Some(&project.language)).await;
        let client = self.usable(&result)?;
        self.rust_note(&project.language, &project.root);
        let mut sent = query.to_owned();
        // rust-analyzer only returns types unless the query ends in `#`.
        let server = result.server.as_deref().map(Path::new).and_then(Path::file_name);
        if server.is_some_and(|n| n.to_string_lossy().contains("rust-analyzer")) {
            sent.push('#');
        }
        let response = self.request(&client, "workspace/symbol", json!({"query": sent})).await?;
        *answered = true;
        for node in response.as_array().into_iter().flatten() {
            let location = &node["location"];
            let span = &location["range"];
            let Some(uri) = location["uri"].as_str().filter(|u| u.starts_with("file:")) else { continue };
            if exact && node["name"].as_str() != Some(query) {
                continue;
            }
            let (Some(symbol), Ok(path)) = (symbol_of(node, span, Vec::new()), uri_to_path(uri)) else { continue };
            let item = Item::new(path, symbol.start + 1, symbol.end + 1, &symbol.name, symbol.kind);
            let container = node["containerName"].as_str().filter(|c| !c.is_empty()).map(str::to_owned);
            matches.push(Match { project: project.clone(), item, symbol, container });
        }
        Ok(())
    }

    /// workspace/symbol over the chosen projects; denied files are dropped here.
    async fn search(&mut self, query: &str, exact: bool) -> Answer<Vec<Match>> {
        let mut matches = Vec::new();
        let mut failures: Vec<(&'static str, String)> = Vec::new();
        let mut answered = false;
        for project in self.projects(query, exact).await? {
            match self.search_project(&project, query, exact, &mut matches, &mut answered).await {
                Ok(()) => {}
                Err(Fail::Stop(status, reason)) => failures.push((status, reason)),
                Err(Fail::Lsp(error)) => failures.push((self.failure_status(&error), error.to_string())),
                Err(other) => return Err(other),
            }
        }
        if let Some((first, reason)) = failures.first() {
            let indexing = failures.iter().any(|(status, _)| *status == "indexing");
            if !answered {
                return Err(stop(if indexing { "indexing" } else { first }, reason.clone()));
            }
            self.indexing = self.indexing || indexing;
            self.notes.push(format!("{} project(s) could not be searched: {reason}.", failures.len()));
        }
        let visible = self.visible(matches.iter().map(|m| m.item.clone()).collect());
        let mut seen = HashSet::new();
        Ok(matches
            .into_iter()
            .zip(visible)
            .filter_map(|(mut found, item)| {
                found.item = item?;
                let key = (found.item.path.clone(), found.item.line, found.item.name.clone());
                seen.insert(key).then_some(found)
            })
            .collect())
    }

    // --- actions ------------------------------------------------------------------------------------------

    fn failure_status(&self, error: &LspError) -> &'static str {
        // A server that is still loading may simply not have answered yet.
        if self.indexing && matches!(error, LspError::Timeout(_)) { "indexing" } else { "unavailable" }
    }

    async fn run(&mut self) -> Answer<Value> {
        let path = self.argument_path().await?;
        let table =
            self.manager.table().await.map_err(|e| stop("unavailable", format!("could not read [lsp] config: {e}")))?;
        self.table = Some(table);
        if self.directory.is_some() {
            let action = self.args.action.clone();
            self.args.query = self.args.query.take().or_else(|| self.args.symbol.clone());
            if action == "diagnostics" || (action == "symbols" && self.args.query.is_none()) {
                let need = if action == "diagnostics" { "diagnostics" } else { "a symbols outline (without query)" };
                let reason = format!("{need} needs one file; pass a file as path, not a directory");
                return Err(stop("unsupported", reason));
            }
        }
        let language = self.args.language.clone();
        let spec = language.as_deref().and_then(|l| self.table.as_ref()?.spec(l));
        if let (Some(path), Some(spec)) = (&path, spec)
            && !spec.extensions.contains(&suffix(path))
        {
            let reason = format!(
                "{} is not a {} file; leave out language= or pass a matching file",
                self.display(path),
                spec.language
            );
            return Err(stop("unsupported", reason));
        }
        let Some(path) = path else {
            return if self.args.action == "symbols" { self.project_symbols().await } else { self.pathless().await };
        };
        let result = self.acquire(&path, language.as_deref()).await;
        let client = self.usable(&result)?;
        let found = result.language.clone().unwrap_or_default();
        if let Some(root) = &result.root {
            self.rust_note(&found, Path::new(root));
        }
        match self.args.action.as_str() {
            "diagnostics" => {
                if found == "rust" {
                    // Compiler errors are pushed, never part of the pulled report.
                    self.incomplete = Some(
                        "only rust-analyzer's own checks are included; run `cargo check` for compiler errors".into(),
                    );
                }
                self.diagnostics(&client, &path).await
            }
            "symbols" => self.document_symbols(&client, &path).await,
            _ => self.in_file(&client, &result, &path).await,
        }
    }

    /// The file given as `path`, or None without one; a directory is kept in `self.directory`.
    async fn argument_path(&mut self) -> Answer<Option<PathBuf>> {
        self.workspace = resolve(&self.workspace);
        let Some(raw) = self.args.path.clone() else { return Ok(None) };
        let mut lexical = nx_base::paths::expand_user(&raw);
        if !lexical.is_absolute() {
            lexical = self.workspace.join(lexical);
        }
        let path = resolve(&lexical);
        let (is_file, is_directory) = (path.is_file(), path.is_dir());
        let both = [self.permission(&lexical), self.permission(&path)];
        if both.contains(&"deny") {
            return Err(Fail::Tool("lsp: reading this path is denied by the permission rules".into()));
        }
        if is_directory {
            self.directory = Some(path);
            return Ok(None);
        }
        if !is_file {
            return Err(stop("not_found", format!("no such file or directory: {raw}")));
        }
        if both.contains(&"ask") {
            self.actions.insert(path.clone(), "ask");
        }
        Ok(Some(path))
    }

    async fn document_symbols(&mut self, client: &LspClient, path: &Path) -> Answer<Value> {
        let query = self.args.query.as_ref().or(self.args.symbol.as_ref()).cloned().unwrap_or_default();
        let query = query.to_lowercase().replace("::", ".");
        let mut items = Vec::new();
        for symbol in self.outline(client, path).await? {
            let name = if query.contains('.') {
                let mut parts: Vec<String> = symbol.containers.iter().map(|c| container_name(c)).collect();
                parts.push(symbol.name.clone());
                parts.join(".")
            } else {
                symbol.name.clone()
            };
            if name.to_lowercase().contains(&query) {
                items.push(self.symbol_item(path, &symbol).await);
            }
        }
        Ok(self.answer(items, "not_found", "ok").await)
    }

    async fn project_symbols(&mut self) -> Answer<Value> {
        let query = self.args.query.clone().unwrap_or_default();
        let matches = self.search(&query, false).await?;
        let mut items = Vec::new();
        for found in matches {
            items.push(self.symbol_item(&found.item.path, &found.symbol).await);
        }
        Ok(self.answer(items, "not_found", "ok").await)
    }

    async fn pathless(&mut self) -> Answer<Value> {
        let symbol = self.args.symbol.clone().unwrap_or_default();
        let mut containers = split_name(&symbol);
        let name = containers.pop().unwrap_or_default();
        if containers.first().is_some_and(|c| c == "crate") {
            containers.remove(0);
        }
        let matches =
            if containers.is_empty() { self.search(&name, true).await? } else { self.search_exact(&name).await? };
        let mut found = Vec::new();
        for candidate in matches {
            if containers.is_empty() || self.qualifies(&candidate, &containers).await? {
                found.push(candidate);
            }
        }
        if found.is_empty() && !containers.is_empty() {
            found = self.members_of(&containers, &name).await?;
        }
        if found.len() > 1 {
            // A re-export or import line is not another definition.
            let mut own = Vec::new();
            for candidate in &found {
                own.push(!self.reexport(&candidate.item).await);
            }
            if own.contains(&true) {
                let mut keep = own.into_iter();
                found.retain(|_| keep.next().unwrap_or(false));
            }
        }
        if found.len() > 1 {
            let mut items = Vec::new();
            for candidate in &found {
                items.push(self.symbol_item(&candidate.item.path, &candidate.symbol).await);
            }
            return Ok(self.answer(items, "ok", "ambiguous").await);
        }
        let Some(found) = found.pop() else {
            let reason = format!(
                "{symbol} was not found. Try symbols with query={}, pass path= the file that defines it, or use grep",
                py_repr(&name)
            );
            return Ok(self.finish("not_found", Vec::new(), 0, Some(&reason)));
        };
        let path = found.item.path.clone();
        let result = self.acquire(&found.project.root, Some(&found.project.language)).await;
        let client = self.usable(&result)?;
        self.open(&client, &path, &found.project.language).await?;
        let text = self.text(&path).await;
        let lines = self.lines(&path).await;
        match (text, find_name(&lines, &found.symbol)) {
            (Some(text), Some((_, offset))) => self.at(&client, &result, &path, &text, offset, &name).await,
            _ => {
                let reason = format!("could not find the name {name} in its file");
                Ok(self.finish("not_found", Vec::new(), 0, Some(&reason)))
            }
        }
    }

    async fn search_exact(&mut self, name: &str) -> Answer<Vec<Match>> {
        match self.search(name, true).await {
            Err(Fail::Stop("not_found", _)) => Ok(Vec::new()),
            other => other,
        }
    }

    /// Whether the match is `containers.name`, by its classes and the module its file is.
    async fn qualifies(&mut self, found: &Match, containers: &[String]) -> Answer<bool> {
        if let Some(container) = &found.container {
            let parts: Vec<String> = split_name(container).into_iter().filter(|p| !p.is_empty()).collect();
            if containers_match(&parts, containers) {
                return Ok(true);
            }
        }
        let result = self.acquire(&found.project.root, Some(&found.project.language)).await;
        let client = self.usable(&result)?;
        self.open(&client, &found.item.path, &found.project.language).await?;
        let root = resolve(&found.project.root);
        let relative = found
            .item
            .path
            .strip_prefix(&root)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| found.item.path.file_name().map(PathBuf::from).unwrap_or_default());
        let unnamed: &[&str] = if found.project.language == "rust" { &["lib", "main", "mod"] } else { &["__init__"] };
        let module: Vec<String> = relative
            .with_extension("")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .filter(|part| !unnamed.contains(&part.as_str()))
            .collect();
        Ok(self.outline(&client, &found.item.path).await?.into_iter().any(|node| {
            let mut all = module.clone();
            all.extend(node.containers.clone());
            node.name == found.symbol.name && node.start == found.symbol.start && containers_match(&all, containers)
        }))
    }

    async fn reexport(&mut self, item: &Item) -> bool {
        if self.permission(&item.path) != "allow" {
            return false;
        }
        let lines = self.lines(&item.path).await;
        let end = (item.line.max(0) as usize).min(lines.len());
        let start = (item.line - 30).max(0) as usize;
        let before: Vec<&str> = lines[start.min(end)..end].iter().map(|(_, l)| l.as_str()).collect();
        let before = before.join("\n");
        let Ok(statement) = Regex::new(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:use|from\s+\S+\s+import|import)\b")
        else {
            return false;
        };
        let Some(last) = statement.find_iter(&before).last() else { return false };
        let tail = &before[last.end()..];
        // On the statement's own line, or inside its still open brackets.
        let count = |a, b| tail.matches([a, b]).count();
        !tail.contains('\n') || count('{', '(') > count('}', ')')
    }

    /// `Owner.name` for what a symbol search leaves out: fields and inherited members.
    async fn members_of(&mut self, containers: &[String], name: &str) -> Answer<Vec<Match>> {
        let mut found: Vec<((PathBuf, i64), Match)> = Vec::new();
        let (last, rest) = match containers.split_last() {
            Some(split) => split,
            None => return Ok(Vec::new()),
        };
        for owner in self.search_exact(last).await? {
            if !rest.is_empty() && !self.qualifies(&owner, rest).await? {
                continue;
            }
            let result = self.acquire(&owner.project.root, Some(&owner.project.language)).await;
            let client = self.usable(&result)?;
            let members =
                self.members(&client, &owner.item.path, &owner.project.language, &owner.symbol, name, 0).await?;
            for (path, node) in members {
                let key = (path.clone(), node.start);
                if found.iter().any(|(known, _)| *known == key) {
                    continue;
                }
                let item = Item::new(path, node.name_line() + 1, node.end + 1, &node.name, node.kind);
                let entry = Match { project: owner.project.clone(), item, symbol: node, container: None };
                found.push((key, entry));
            }
        }
        Ok(found.into_iter().map(|(_, m)| m).collect())
    }

    /// The member `name` of a class or type: its own, else the nearest one of its bases or traits.
    async fn members(
        &mut self,
        client: &LspClient,
        path: &Path,
        language: &str,
        owner: &Symbol,
        name: &str,
        depth: u32,
    ) -> Answer<Vec<(PathBuf, Symbol)>> {
        self.open(client, path, language).await?;
        let outline = self.outline(client, path).await?;
        let type_name = container_name(&owner.name);
        let own: Vec<(PathBuf, Symbol)> = outline
            .iter()
            .filter(|n| n.name == name && n.containers.last().is_some_and(|c| container_name(c) == type_name))
            .map(|n| (path.to_path_buf(), n.clone()))
            .collect();
        if !own.is_empty() || depth >= 5 || self.permission(path) != "allow" {
            return Ok(own);
        }
        let Some(text) = self.text(path).await else { return Ok(Vec::new()) };
        let lines = self.lines(path).await;
        let mut positions = Vec::new();
        if language == "rust" {
            let Ok(implemented) = Regex::new(r"\b(\w+)\s*(?:<[^<>]*>)?\s+for\s") else { return Ok(Vec::new()) };
            for node in &outline {
                if !(node.name.starts_with("impl")
                    && node.name.contains(" for ")
                    && container_name(&node.name) == type_name)
                {
                    continue;
                }
                let Some((start, line)) = lines.get(node.name_line() as usize) else { continue };
                if let Some(found) = implemented.captures(line).and_then(|c| c.get(1)) {
                    positions.push(start + chars_before(line, found.start()));
                }
            }
        } else if let Some((start, _)) = lines.get(owner.start as usize) {
            let from = text.char_indices().nth(*start).map_or(text.len(), |(at, _)| at);
            let header = Regex::new(&format!(r"class\s+{}\s*\(([^)]*)\)", regex::escape(&type_name))).ok();
            if let Some(bases) = header.and_then(|h| h.captures_at(&text, from).and_then(|c| c.get(1))) {
                let header_start = chars_before(&text, bases.start());
                let mut offset = 0;
                for base in bases.as_str().split(',') {
                    let head = base.split('[').next().unwrap_or("");
                    let last = head.split(|c| !is_word(c)).rfind(|w| !w.is_empty());
                    if let Some(word) = last
                        && !base.contains('=')
                    {
                        let at = head.rfind(word).unwrap_or(0);
                        positions.push(header_start + offset + chars_before(head, at));
                    }
                    offset += base.chars().count() + 1;
                }
            }
        }
        let mut found = Vec::new();
        for offset in positions {
            let params = json!({
                "textDocument": {"uri": file_uri(path)},
                "position": position_from_offset(&text, offset, &client.position_encoding()),
            });
            let declared = locations_of(&self.request(client, "textDocument/definition", params).await?);
            for (target, span) in declared {
                let target = resolve(&target);
                if self.permission(&target) == "deny" {
                    continue;
                }
                self.open(client, &target, language).await?;
                let wanted = start_line(&span);
                for node in self.outline(client, &target).await? {
                    let line = node.name_line();
                    if node.start <= wanted
                        && wanted <= line.max(node.start) + 3
                        && wanted <= node.end
                        && matches!(node.kind, "class" | "interface" | "struct")
                    {
                        found.extend(Box::pin(self.members(client, &target, language, &node, name, depth + 1)).await?);
                        break;
                    }
                }
            }
        }
        Ok(found)
    }

    async fn in_file(&mut self, client: &LspClient, result: &AcquireResult, path: &Path) -> Answer<Value> {
        let symbol = self.args.symbol.clone().unwrap_or_default();
        let mut containers = split_name(&symbol);
        let name = containers.pop().unwrap_or_default();
        let Some(text) = self.text(path).await else {
            return Ok(self.finish("unavailable", Vec::new(), 0, Some("the file is not UTF-8 text or is too large")));
        };
        let current = self.current.clone().unwrap_or_default();
        let mut offset = None;
        if let Some(line) = self.args.line {
            let lines = self.lines(path).await;
            if let Some((start, content)) = usize::try_from(line - 1).ok().and_then(|i| lines.get(i))
                && let Some(at) = find_word(content, &name)
            {
                offset = Some(start + chars_before(content, at));
            }
        } else {
            let mut symbols = Vec::new();
            if supports(client, "textDocument/documentSymbol") {
                symbols = self.outline(client, path).await?;
                symbols.retain(|n| n.name == name && containers_match(&n.containers, &containers));
            }
            if symbols.len() > 1 {
                let mut items = Vec::new();
                for node in &symbols {
                    items.push(self.symbol_item(path, node).await);
                }
                return Ok(self.answer(items, "ok", "ambiguous").await);
            }
            if let Some(only) = symbols.first() {
                offset = find_name(&self.lines(path).await, only).map(|(_, offset)| offset);
            }
            if offset.is_none()
                && let (Some(language), Some((last, rest))) = (&current.0, containers.split_last())
            {
                let mut inherited = Vec::new();
                for owner in self.outline(client, path).await? {
                    if &owner.name == last && containers_match(&owner.containers, rest) {
                        inherited.extend(self.members(client, path, language, &owner, &name, 0).await?);
                    }
                }
                if inherited.len() > 1 {
                    let mut items = Vec::new();
                    for (target, node) in &inherited {
                        items.push(self.symbol_item(target, node).await);
                    }
                    return Ok(self.answer(items, "ok", "ambiguous").await);
                }
                if let Some((target, node)) = inherited.first() {
                    let found = find_name(&self.lines(target).await, node);
                    let target_text = self.text(target).await;
                    if let (Some((_, at)), Some(target_text)) = (found, target_text) {
                        return self.at(client, result, target, &target_text, at, &name).await;
                    }
                }
            }
            if offset.is_none()
                && let Some(at) = find_word(&text, &symbol)
            {
                offset = Some((chars_before(&text, at) + symbol.chars().count()).saturating_sub(name.chars().count()));
            }
        }
        let Some(offset) = offset else {
            let reason = format!(
                "{symbol} was not found in the file. Pass the file that defines it or a line= holding the name, \
                 or use symbols with path= to list names"
            );
            return Ok(self.finish("not_found", Vec::new(), 0, Some(&reason)));
        };
        self.at(client, result, path, &text, offset, &name).await
    }

    async fn at(
        &mut self,
        client: &LspClient,
        result: &AcquireResult,
        path: &Path,
        text: &str,
        offset: usize,
        name: &str,
    ) -> Answer<Value> {
        let action = self.args.action.clone();
        let mut params = json!({
            "textDocument": {"uri": file_uri(path)},
            "position": position_from_offset(text, offset, &client.position_encoding()),
        });
        if action == "hover" {
            return self.hover(client, path, text, offset, name, params).await;
        }
        let method = match action.as_str() {
            "definition" => "textDocument/definition",
            "references" => "textDocument/references",
            _ => "textDocument/implementation",
        };
        // ty leaves import lines out without the declaration, so ask for it and drop the declaration ourselves.
        let python = matches!(suffix(path).as_str(), ".py" | ".pyi");
        let position_params = params.clone();
        if action == "references" {
            params["context"] = json!({"includeDeclaration": python});
        }
        let mut locations = locations_of(&self.request(client, method, params.clone()).await?);
        if self.outdated(client, &locations, name, &action).await {
            result.refresh().await;
            self.files.clear();
            locations = locations_of(&self.request(client, method, params).await?);
            if self.outdated(client, &locations, name, &action).await {
                self.incomplete = Some("some results do not match the files on disk; try again".into());
            }
        }
        if client.server_status().get("quiescent") == Some(&Value::Bool(false)) {
            self.indexing = true;
        }
        if action == "references" && python && !locations.is_empty() {
            locations = self.without_declarations(client, &locations, &position_params).await?.0;
        }
        if action == "references" && python {
            self.check_untied(&locations, name).await;
        }
        if action == "implementations" && !locations.is_empty() && suffix(path) != ".rs" {
            // ty lists the declaration among its implementations; rust-analyzer does not, and there the
            // definition at a call site is itself an implementation.
            let (others, declared) = self.without_declarations(client, &locations, &position_params).await?;
            let here = (path.to_path_buf(), int(&position_params["position"]["line"]).unwrap_or(0));
            if !others.is_empty() || declared.contains(&here) {
                locations = others;
            }
        }
        let kind = action.strip_suffix('s').unwrap_or(&action).to_owned();
        let items = locations
            .into_iter()
            .map(|(target, span)| {
                let (line, end) = lines_of(&span);
                let mut item = Item::new(target, line, end, name, &kind);
                item.column = int(&span["start"]["character"]).unwrap_or(0);
                item
            })
            .collect();
        let empty = if action == "definition" { "not_found" } else { "ok" };
        Ok(self.answer(items, empty, "ok").await)
    }

    /// A server cannot follow `.name` on an untyped value, so such uses keep the answer from being `ok`.
    async fn check_untied(&mut self, locations: &[Location], name: &str) {
        let Some(root) = self.current.as_ref().and_then(|c| c.1.clone()).map(PathBuf::from) else { return };
        let extensions = [".py".to_owned(), ".pyi".to_owned()];
        let Some(files) = files_containing(&root, &format!(".{name}"), &extensions, false).await else {
            self.incomplete =
                Some(format!("the project could not be searched for other `.{name}` uses; check with grep"));
            return;
        };
        let found: HashSet<(PathBuf, i64)> =
            locations.iter().map(|(target, span)| (resolve(target), start_line(span))).collect();
        let Ok(usage) = Regex::new(&format!(r"\.{}\b", regex::escape(name))) else { return };
        let mut untied = 0;
        for file in files {
            let path = resolve(&root.join(file));
            if self.permission(&path) != "allow" || self.text(&path).await.is_none() {
                continue;
            }
            for (number, (_, line)) in self.lines(&path).await.iter().enumerate() {
                let stripped = line.trim_start();
                if usage.is_match(line)
                    && !found.contains(&(path.clone(), number as i64))
                    && !["#", "import ", "from "].iter().any(|p| stripped.starts_with(p))
                {
                    untied += 1;
                }
            }
        }
        if untied > 0 {
            self.incomplete = Some(format!(
                "{untied} other line(s) use `.{name}` without a type that ties them to this symbol or not; \
                 check them with grep"
            ));
        }
    }

    async fn without_declarations(
        &mut self,
        client: &LspClient,
        locations: &[Location],
        params: &Value,
    ) -> Answer<(Vec<Location>, HashSet<(PathBuf, i64)>)> {
        let declared = locations_of(&self.request(client, "textDocument/definition", params.clone()).await?);
        let drop: HashSet<(PathBuf, i64)> =
            declared.iter().map(|(target, span)| (resolve(target), start_line(span))).collect();
        let others = locations
            .iter()
            .filter(|(target, span)| !drop.contains(&(resolve(target), start_line(span))))
            .cloned()
            .collect();
        Ok((others, drop))
    }

    /// Whether a location no longer points at what it should in the file on disk.
    async fn outdated(&mut self, client: &LspClient, locations: &[Location], name: &str, action: &str) -> bool {
        for (target, span) in locations {
            if self.permission(&resolve(target)) != "allow" {
                continue;
            }
            let Some(text) = self.text(target).await else {
                if !target.is_file() {
                    return true;
                }
                continue;
            };
            let lines = self.lines(target).await;
            let Some((_, line)) = lines.get(start_line(span) as usize) else { return true };
            let position = json!({"line": 0, "character": span["start"]["character"]});
            let start = offset_from_position(line, &position, &client.position_encoding());
            let chars: Vec<char> = line.chars().collect();
            if start > 0 && start < chars.len() && is_word(chars[start - 1]) && is_word(chars[start]) {
                return true;
            }
            if action != "references" {
                continue;
            }
            let word: String = chars.iter().skip(start).take_while(|c| is_word(**c)).collect();
            if !word.is_empty() && [name, "self", "Self", "super", "crate"].contains(&word.as_str()) {
                continue;
            }
            let renamed = !word.is_empty()
                && Regex::new(&format!(r"\bas\s+{}\b", regex::escape(&word))).is_ok_and(|r| r.is_match(&text));
            if !renamed {
                return true;
            }
        }
        false
    }

    async fn hover(
        &mut self,
        client: &LspClient,
        path: &Path,
        text: &str,
        offset: usize,
        name: &str,
        params: Value,
    ) -> Answer<Value> {
        let mut content = hover_text(&self.request(client, "textDocument/hover", params.clone()).await?);
        if content.is_empty() {
            return Ok(self.answer(Vec::new(), "not_found", "ok").await);
        }
        let line = int(&position_from_offset(text, offset, "utf-16")["line"]).unwrap_or(0) + 1;
        let mut permissions = vec![self.permission(path)];
        if supports(client, "textDocument/definition") {
            let declared = locations_of(&self.request(client, "textDocument/definition", params).await?);
            let mut denied = Vec::new();
            for (target, span) in &declared {
                let target = resolve(target);
                let action = self.permission(&target);
                if action == "deny" {
                    denied.push((target, start_line(span) + 1));
                }
                permissions.push(action);
            }
            if !denied.is_empty() {
                self.hidden.extend(denied);
                return Ok(self.finish("ok", Vec::new(), 0, None));
            }
        } else {
            permissions.push("ask");
            self.notes.push("Hover text is withheld: the server cannot say where the symbol is defined.".into());
        }
        let length = content.chars().count();
        if permissions.contains(&"ask") {
            self.actions.insert(path.to_path_buf(), "ask");
        } else if length > HOVER_LIMIT {
            self.notes.push(format!("Hover text was clipped to {HOVER_LIMIT} of {length} characters."));
            content = clip(&content, HOVER_LIMIT);
        }
        let mut item = Item::new(path.to_path_buf(), line, line, name, "hover");
        item.message = Some(content);
        Ok(self.answer(vec![item], "ok", "ok").await)
    }

    async fn diagnostics(&mut self, client: &LspClient, path: &Path) -> Answer<Value> {
        let pulls = !matches!(
            client.server_capabilities().get("diagnosticProvider"),
            None | Some(Value::Null | Value::Bool(false))
        ) || client.registrations().iter().any(|item| item["method"] == "textDocument/diagnostic");
        let uri = file_uri(path);
        let found: Vec<Value> = if pulls {
            let report = loop {
                let timeout = self.remaining().max(Duration::from_millis(100));
                match client.pull_diagnostics(path, None, None, Some(timeout)).await {
                    Err(LspError::JsonRpc { code: Some(CONTENT_MODIFIED | SERVER_CANCELLED), .. }) => {
                        if self.remaining() <= RETRY_DELAY {
                            return Err(stop("indexing", "the language server is still updating (content modified)"));
                        }
                    }
                    other => break other?,
                }
                tokio::time::sleep(RETRY_DELAY).await;
            };
            report["items"].as_array().cloned().unwrap_or_default()
        } else {
            let document = client.document(&uri);
            let until = self.deadline.min(Instant::now() + PUSH_DIAGNOSTICS_WAIT);
            let current = || {
                client.diagnostics(&uri).and_then(|(items, version)| {
                    let new = match (version, &document) {
                        (Some(version), Some(document)) => version >= document.version,
                        _ => true,
                    };
                    new.then_some(items)
                })
            };
            let mut found = current();
            while found.is_none() && client.returncode().is_none() && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(50)).await;
                found = current();
            }
            if client.returncode().is_some() {
                return Err(stop("unavailable", "the language server exited"));
            }
            match found {
                Some(found) => found,
                None => {
                    let status = if self.indexing { "indexing" } else { "unsupported" };
                    return Err(stop(status, "the language server published no diagnostics for this file"));
                }
            }
        };
        let mut items = Vec::new();
        for entry in &found {
            if !valid_span(&entry["range"]) {
                continue;
            }
            let (line, end) = lines_of(&entry["range"]);
            let code = match &entry["code"] {
                Value::String(code) => code.clone(),
                Value::Number(code) if code.as_f64() != Some(0.0) => code.to_string(),
                _ => String::new(),
            };
            let mut item = Item::new(path.to_path_buf(), line, end, &code, "diagnostic");
            item.severity = Some(match entry["severity"].as_i64() {
                Some(2) => "warning",
                Some(3) => "information",
                Some(4) => "hint",
                _ => "error",
            });
            item.message = Some(clip(entry["message"].as_str().unwrap_or(""), MESSAGE_LIMIT));
            items.push(item);
        }
        Ok(self.answer(items, "ok", "ok").await)
    }

    // --- results ------------------------------------------------------------------------------------------

    fn rust_note(&mut self, language: &str, root: &Path) {
        if language != "rust" {
            return;
        }
        let Some(spec) = self.table.as_ref().and_then(|t| t.spec("rust")) else { return };
        let options = &spec.initialization_options;
        let off_at = |value: Option<&Value>| value == Some(&Value::Bool(false));
        let mut off = Vec::new();
        if off_at(options.get("cargo").and_then(|c| c.get("buildScripts")?.get("enable"))) {
            off.push("build scripts");
        }
        if off_at(options.get("procMacro").and_then(|p| p.get("enable"))) {
            off.push("proc macros");
        }
        let mut note = format!("Rust: Cargo workspace at {} only", self.folder(&resolve(root)));
        if !off.is_empty() {
            note.push_str(&format!("; {} are off", off.join(" and ")));
        }
        note.push('.');
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    async fn answer(&mut self, items: Vec<Item>, empty: &'static str, status: &'static str) -> Value {
        type Key = (PathBuf, i64, String, String, Option<&'static str>, Option<String>);
        // Items that differ only by column are one row with a count.
        let mut rows: Vec<(Item, usize)> = Vec::new();
        let mut at: HashMap<Key, usize> = HashMap::new();
        let mut seen: HashSet<(Key, i64)> = HashSet::new();
        for item in self.visible(items).into_iter().flatten() {
            let key = (
                item.path.clone(),
                item.line,
                item.name.clone(),
                item.kind.clone(),
                item.severity,
                item.message.clone(),
            );
            if !seen.insert((key.clone(), item.column)) {
                continue;
            }
            match at.get(&key) {
                Some(&index) => rows[index].1 += 1,
                None => {
                    at.insert(key, rows.len());
                    rows.push((item, 1));
                }
            }
        }
        let total = seen.len();
        rows.sort_by_cached_key(|(item, _)| (self.display(&item.path), item.line, item.end_line));
        let found = !rows.is_empty();
        let mut shared = None;
        let mut out = Vec::new();
        for (item, count) in rows.into_iter().take(self.args.limit as usize) {
            let mut row = Map::new();
            row.insert("path".into(), self.display(&item.path).into());
            row.insert("line".into(), item.line.into());
            if item.end_line != item.line {
                row.insert("end_line".into(), item.end_line.into());
            }
            if item.kind == "reference" {
                shared = Some((item.name.clone(), item.kind.clone()));
            } else {
                row.insert("name".into(), item.name.clone().into());
                row.insert("kind".into(), item.kind.clone().into());
            }
            if count > 1 {
                row.insert("count".into(), count.into());
            }
            if let Some(severity) = item.severity {
                row.insert("severity".into(), severity.into());
            }
            if self.permission(&item.path) == "allow" {
                if let Some(message) = item.message {
                    row.insert("text".into(), message.into());
                } else {
                    let lines = self.lines(&item.path).await;
                    if let Some((_, line)) = usize::try_from(item.line - 1).ok().and_then(|i| lines.get(i)) {
                        row.insert("text".into(), clip(nx_base::compat::py_strip(line), TEXT_LIMIT).into());
                    }
                }
            }
            out.push(Value::Object(row));
        }
        let mut result = self.finish(if found { status } else { empty }, out, total, None);
        if let Some((name, kind)) = shared {
            result["name"] = name.into();
            result["kind"] = kind.into();
        }
        result
    }

    fn finish(&mut self, status: &str, items: Vec<Value>, total: usize, reason: Option<&str>) -> Value {
        let mut status = status;
        if self.indexing && matches!(status, "ok" | "not_found" | "ambiguous") {
            status = "indexing";
        } else if self.incomplete.is_some() && matches!(status, "ok" | "not_found") {
            status = "partial";
        }
        let mut notes = self.notes.clone();
        if let Some(incomplete) = &self.incomplete {
            let mut chars = incomplete.chars();
            let first: String = chars.next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            notes.push(format!("{first}{}.", chars.as_str()));
        }
        if let Some(reason) = reason.filter(|r| !r.is_empty()) {
            let sentence = format!("{}.", reason.trim_end_matches('.'));
            if !notes.contains(&sentence) {
                notes.push(sentence);
            }
        }
        if !self.hidden.is_empty() {
            notes.push(format!("{} result(s) hidden by the read permission rules.", self.hidden.len()));
        }
        if status == "indexing" {
            notes.push("Results may be incomplete while the server is indexing; try again.".into());
        }
        if status == "unavailable" {
            notes.push("Use grep instead.".into());
        }
        let server = (!self.servers.is_empty()).then(|| self.servers.join(", "));
        json!({"status": status, "server": server, "items": items, "total": total, "note": notes.join(" ")})
    }
}

/// Projects owning a matching file: running ones first, then by number of files.
fn narrow(
    candidates: &[Project],
    specs: &[ServerSpec],
    running: &HashSet<(String, PathBuf)>,
    files: &[PathBuf],
) -> Vec<Project> {
    let mut counts = vec![0usize; candidates.len()];
    for path in files {
        for spec in specs.iter().filter(|s| s.extensions.contains(&suffix(path))) {
            let owner = path.ancestors().skip(1).find_map(|directory| {
                candidates.iter().position(|p| p.language == spec.language && p.root == directory)
            });
            if let Some(owner) = owner {
                counts[owner] += 1;
            }
        }
    }
    let mut ordered: Vec<usize> = (0..candidates.len()).filter(|&i| counts[i] > 0).collect();
    ordered.sort_by_cached_key(|&i| {
        let p = &candidates[i];
        let idle = !running.contains(&(p.language.clone(), p.root.clone()));
        (idle, std::cmp::Reverse(counts[i]), p.root.to_string_lossy().into_owned(), p.language.clone())
    });
    ordered.into_iter().map(|i| candidates[i].clone()).collect()
}

/// Running roots first, then marker folders up to two levels down. A directory given as `path` also takes the
/// project that contains it. Blocking.
fn scan(specs: &[ServerSpec], mut running: Vec<(String, PathBuf)>, base: &Path, directory: bool) -> Vec<Project> {
    fn add(found: &mut Vec<Project>, language: &str, root: PathBuf) {
        if !found.iter().any(|p| p.language == language && p.root == root) {
            found.push(Project { language: language.to_owned(), root });
        }
    }
    let mut found = Vec::new();
    running.sort();
    for (language, root) in running {
        let root = resolve(&root);
        if root.starts_with(base) {
            add(&mut found, &language, root);
        }
    }
    if directory {
        for spec in specs {
            let root = find_root(spec, base);
            if has_marker(&root, &spec.root_markers) {
                add(&mut found, &spec.language, resolve(&root));
            }
        }
    }
    let mut level = vec![base.to_path_buf()];
    let mut scanned = 0;
    for depth in 0..3 {
        let mut below = Vec::new();
        for folder in &level {
            for spec in specs {
                if has_marker(folder, &spec.root_markers) {
                    add(&mut found, &spec.language, resolve(&find_root(spec, folder)));
                }
            }
            if depth == 2 || scanned >= MAX_SCANNED_DIRS {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(folder) else { continue };
            let mut children: Vec<String> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.') && !SKIPPED_DIRS.contains(&n.as_str()))
                .collect();
            children.sort();
            scanned += children.len();
            below.extend(children.into_iter().map(|name| folder.join(name)));
        }
        level = below;
    }
    found
}

/// Answer one code lookup; `read_action` returns "allow", "ask" or "deny" and never prompts.
pub async fn lookup(
    manager: &LspManager,
    workspace: &Path,
    args: &Value,
    read_action: ReadAction,
) -> Result<Value, ToolError> {
    let args = validate(args)?;
    let mut lookup = Lookup {
        manager,
        workspace: workspace.to_path_buf(),
        args,
        read_action,
        deadline: Instant::now() + TIME_LIMIT,
        table: None,
        files: HashMap::new(),
        actions: HashMap::new(),
        servers: Vec::new(),
        notes: Vec::new(),
        hidden: HashSet::new(),
        indexing: false,
        incomplete: None,
        current: None,
        directory: None,
    };
    Ok(match lookup.run().await {
        Ok(result) => result,
        Err(Fail::Tool(message)) => return Err(ToolError(message)),
        Err(Fail::Stop(status, reason)) => lookup.finish(status, Vec::new(), 0, Some(&reason)),
        Err(Fail::Lsp(error)) => {
            let status = match &error {
                LspError::JsonRpc { code: Some(crate::client::METHOD_NOT_FOUND), .. } => "unsupported",
                LspError::JsonRpc { .. } => "unavailable",
                _ => lookup.failure_status(&error),
            };
            lookup.finish(status, Vec::new(), 0, Some(&error.to_string()))
        }
    })
}
