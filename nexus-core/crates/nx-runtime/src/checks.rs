//! Which checks (tests, linters, type checks, builds) really ran, how they ended, and on which code
//! (`checks.py`).
//!
//! This is turn metadata like duration and cost: it is shown to the user and never enters the model's context.
//! The rule throughout is to claim no more than is known. A result is `passed` only when exit status 0 can only
//! mean the check succeeded, `failed` only when a nonzero status can only come from a check, and `unclear`
//! otherwise. Command output is never read to decide.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use parking_lot::Mutex;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use nx_types::{EventSink, Publish, Session, clip};

use crate::Runtime;

const FINGERPRINT: Duration = Duration::from_secs(1); // a tree that takes longer has no fingerprint
const CACHE: Duration = Duration::from_secs(1); // rollups of one directory within this share a fingerprint
const EVENT: Duration = Duration::from_secs(5); // how often watched sessions are looked at for later changes
const MAX_WATCHED: usize = 16;
const MAX_COMMAND: usize = 2000;
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_PARSED: usize = 20_000; // characters of a command that are parsed

fn pattern(text: &str) -> Regex {
    // Every pattern is a constant of this file.
    Regex::new(text).unwrap_or_else(|error| unreachable!("{error}"))
}

// --- Parsing a command ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simple {
    pub words: Vec<String>,
    /// The operator after it: `&&`, `||`, `;`, `|`, `&` or empty (end).
    pub op: String,
    /// Subshell depth, so a `cd` inside parentheses does not outlive them.
    pub depth: usize,
}

#[derive(Default)]
struct Lexer {
    out: Vec<Simple>,
    words: Vec<String>,
    word: Option<String>,
    heredocs: Vec<String>,
    depth: usize,
    /// The next word is not an argument: `Some(true)` for a heredoc marker, `Some(false)` for a redirect.
    skip: Option<bool>,
}

impl Lexer {
    fn push(&mut self, text: &str) {
        self.word.get_or_insert_default().push_str(text);
    }

    fn end_word(&mut self) {
        let Some(value) = self.word.take() else { return };
        match self.skip.take() {
            Some(true) => self.heredocs.push(value),
            Some(false) => {}
            None => self.words.push(value),
        }
    }

    fn end(&mut self, op: &str) {
        self.end_word();
        if !self.words.is_empty() {
            let words = std::mem::take(&mut self.words);
            self.out.push(Simple { words, op: op.to_owned(), depth: self.depth });
        } else if !op.is_empty()
            && let Some(last) = self.out.last_mut()
            && (last.op.is_empty() || (last.op == ";" && op != ";"))
        {
            last.op = op.to_owned(); // `(a) || b`: the operator after a group belongs to its last command
        }
    }
}

/// Split into simple commands. The flag is true when the text holds something this lexer does not follow (a
/// function definition, an unterminated quote), so an exit status of 0 proves nothing.
pub fn parse(command: &str) -> (Vec<Simple>, bool) {
    const REDIRECTS: [&str; 12] = ["<<<", "<<-", "<<", "&>>", "&>", ">>", ">&", "<&", ">|", "<>", "<", ">"];
    let mut odd = command.chars().count() > MAX_PARSED;
    let text: String = command.chars().take(MAX_PARSED).collect();
    let text: Vec<char> = text.replace("\\\n", "").chars().collect();
    let n = text.len();
    let mut lexer = Lexer::default();
    let mut i = 0;
    while i < n {
        let c = text[i];
        let next = text.get(i + 1).copied().unwrap_or('\0');
        match c {
            '\'' | '"' | '`' => {
                let mut j = i + 1;
                while j < n && text[j] != c {
                    j += if text[j] == '\\' && c != '\'' { 2 } else { 1 };
                }
                odd |= j >= n;
                if c == '`' {
                    lexer.push("$()");
                } else {
                    lexer.push(&text[i + 1..j.min(n)].iter().collect::<String>());
                }
                i = j + 1;
            }
            '\\' => {
                lexer.push(&text.get(i + 1).map(char::to_string).unwrap_or_default());
                i += 2;
            }
            '$' if next == '(' => {
                let mut level = 0i64;
                let mut j = i + 1;
                while j < n {
                    level += match text[j] {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    if level == 0 {
                        break;
                    }
                    j += 1;
                }
                lexer.push("$()");
                i = j + 1;
            }
            '#' if lexer.word.is_none() => {
                while i < n && text[i] != '\n' {
                    i += 1;
                }
            }
            ' ' | '\t' | '\r' => {
                lexer.end_word();
                i += 1;
            }
            '\n' => {
                lexer.end(";");
                i += 1;
                // Their bodies are data, not commands.
                for marker in std::mem::take(&mut lexer.heredocs) {
                    while i < n {
                        let j = text[i..].iter().position(|&c| c == '\n').map_or(n, |at| i + at);
                        let line: String = text[i..j].iter().collect();
                        i = j + 1;
                        if line.trim() == marker {
                            break;
                        }
                    }
                }
            }
            _ if c == '<' || c == '>' || (c == '&' && next == '>') => {
                if lexer.word.as_ref().is_some_and(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit())) {
                    lexer.word = None;
                }
                lexer.end_word();
                let ahead: String = text[i..n.min(i + 3)].iter().collect();
                let op = REDIRECTS.iter().find(|op| ahead.starts_with(**op)).copied().unwrap_or("<");
                i += op.len();
                lexer.skip = Some(op == "<<" || op == "<<-");
            }
            ';' | '&' | '|' => {
                let two: String = text[i..n.min(i + 2)].iter().collect();
                let op = if ["&&", "||", "|&", ";;"].contains(&two.as_str()) { two } else { c.to_string() };
                lexer.end(match op.as_str() {
                    "|&" => "|",
                    ";;" => ";",
                    other => other,
                });
                i += op.len();
            }
            '(' => {
                if lexer.word.is_some() || !lexer.words.is_empty() {
                    odd = true; // a function definition or an array
                }
                lexer.end("");
                lexer.depth += 1;
                i += 1;
            }
            ')' => {
                lexer.end("");
                odd |= lexer.depth == 0; // a `case` pattern, or something else this lexer does not follow
                lexer.depth = lexer.depth.saturating_sub(1);
                i += 1;
            }
            _ => {
                lexer.push(c.encode_utf8(&mut [0; 4]));
                i += 1;
            }
        }
    }
    lexer.end("");
    (lexer.out, odd)
}

// --- Recognising a check -------------------------------------------------------------------------------------

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z_][A-Za-z0-9_]*="));
static DURATION: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d+(\.\d+)?[smhd]?$"));
static SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(test|lint|build|check|typecheck|type-check)(:[\w.:-]+)?$"));
static PYTHON: LazyLock<Regex> = LazyLock::new(|| pattern(r"^python(\d(\.\d+)?)?$"));
static TARGET: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(test|check|lint)([-_:][\w-]+)?$"));
static CUTTING: LazyLock<Regex> = LazyLock::new(|| pattern(r"^-[a-zA-Z]*[qm]|^--(quiet|max-count)|^\d*q$"));
const CONTROL: [&str; 13] =
    ["if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac", "select"];
const UV_VALUE: [&str; 9] =
    ["--extra", "--with", "--project", "--directory", "--group", "--python", "-p", "--package", "--env-file"];
const NOT_A_RUN: [&str; 10] =
    ["--help", "-h", "--version", "-V", "--collect-only", "--co", "--fixtures", "--init", "--showConfig", "--list"];

fn is_control(word: &str) -> bool {
    CONTROL.contains(&word) || word == "function"
}

/// Look through wrappers. Returns the real command, a directory a wrapper moves to, and `!`.
fn strip(words: &[String]) -> (&[String], Option<String>, bool) {
    let (mut i, mut moved, mut negated) = (0, None, false);
    let n = words.len();
    let options = |i: &mut usize, moved: &mut Option<String>, values: &[&str]| {
        while *i < n && words[*i].starts_with('-') {
            let flag = words[*i].as_str();
            if values.contains(&flag) && *i + 1 < n {
                if flag == "--directory" {
                    *moved = Some(words[*i + 1].clone());
                }
                *i += 1;
            }
            *i += 1;
        }
    };
    while i < n {
        let word = words[i].as_str();
        let following = words.get(i + 1).map_or("", String::as_str);
        if ASSIGNMENT.is_match(word)
            || (CONTROL.contains(&word) && !["for", "case", "select"].contains(&word))
            || word == "{"
            || word == "}"
        {
            i += 1;
        } else if word == "!" {
            negated = true;
            i += 1;
        } else if ["env", "nohup", "command", "exec", "time", "nice", "stdbuf", "caffeinate"].contains(&word) {
            if word == "command" && (following == "-v" || following == "-V") {
                break;
            }
            i += 1;
            options(&mut i, &mut moved, &["-n", "-u"]);
        } else if word == "timeout" || word == "gtimeout" {
            i += 1;
            options(&mut i, &mut moved, &["-k", "-s", "--signal", "--kill-after"]);
            if i < n && DURATION.is_match(&words[i]) {
                i += 1;
            }
        } else if word == "rustup" && following == "run" {
            i += 2;
            options(&mut i, &mut moved, &[]);
            i += 1; // the toolchain
        } else if (word == "uv" || word == "poetry") && following == "run" {
            i += 2;
            options(&mut i, &mut moved, &UV_VALUE);
        } else if word == "npx" || word == "bunx" || (word == "pnpm" && following == "exec") {
            i += if word == "pnpm" { 2 } else { 1 };
            options(&mut i, &mut moved, &["-p", "--package"]);
        } else {
            break;
        }
    }
    (&words[i.min(n)..], moved, negated)
}

fn dirname(path: &str) -> String {
    let head = &path[..path.rfind('/').map_or(0, |at| at + 1)];
    let trimmed = head.trim_end_matches('/');
    let head = if trimmed.is_empty() { head } else { trimmed };
    if head.is_empty() { ".".to_owned() } else { head.to_owned() }
}

type Recognized = (&'static str, String, Option<String>);

/// `(kind, short name, directory option)` for one unwrapped simple command.
fn recognize_words(words: &[String]) -> Option<Recognized> {
    let first_word = words.first()?;
    let mut base = first_word.rsplit('/').next().unwrap_or_default().to_owned();
    let mut args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let mut moved: Option<String> = None;
    if args.iter().any(|arg| NOT_A_RUN.contains(arg) || *arg == "--dry-run") {
        return None;
    }
    if PYTHON.is_match(&base) {
        while args.first().is_some_and(|a| ["-u", "-B", "-I", "-O", "-E"].contains(a)) {
            args.remove(0);
        }
        if args.len() < 2 || args[0] != "-m" || !["pytest", "unittest", "mypy", "ruff", "pyright"].contains(&args[1]) {
            return None;
        }
        base = args[1].to_owned();
        args.drain(..2);
    }
    let first = args.first().copied().unwrap_or("");
    let found = |kind, name: &str| Some((kind, name.to_owned(), None));
    match base.as_str() {
        "pytest" | "py.test" => found("test", "pytest"),
        "unittest" => found("test", "unittest"),
        "vitest" | "jest" => {
            if first == "list" || first == "init" {
                None
            } else {
                found("test", &base)
            }
        }
        "tsc" => {
            if args.iter().any(|a| ["-v", "-w", "--watch"].contains(a)) {
                None
            } else {
                found("types", "tsc")
            }
        }
        "mypy" | "pyright" => found("types", &base),
        "ty" => {
            if first == "check" {
                found("types", "ty")
            } else {
                None
            }
        }
        "eslint" => found("lint", "eslint"),
        "ruff" => {
            if first == "check" && !args.contains(&"--show-settings") {
                found("lint", "ruff")
            } else if first == "format" && args.contains(&"--check") {
                found("lint", "ruff format")
            } else {
                None
            }
        }
        "cargo" => {
            let mut i = 0;
            while i < args.len() && args[i].starts_with(['+', '-']) {
                if args[i] == "--manifest-path" && i + 1 < args.len() {
                    moved = Some(dirname(args[i + 1]));
                }
                i += if ["--manifest-path", "--config", "--color", "-Z", "-C"].contains(&args[i]) { 2 } else { 1 };
            }
            let (sub, rest): (&str, &[&str]) = if i < args.len() { (args[i], &args[i + 1..]) } else { ("", &[]) };
            if let Some(at) = rest.iter().position(|a| *a == "--manifest-path")
                && at + 1 < rest.len()
            {
                moved = Some(dirname(rest[at + 1]));
            }
            let (kind, name) = match sub {
                "nextest" if rest.first() == Some(&"run") => ("test", "cargo test".to_owned()),
                "fmt" if rest.contains(&"--check") => ("lint", "cargo fmt".to_owned()),
                "test" if rest.contains(&"--no-run") => ("build", "cargo build".to_owned()),
                "test" => ("test", "cargo test".to_owned()),
                "check" => ("types", "cargo check".to_owned()),
                "clippy" => ("lint", "cargo clippy".to_owned()),
                "build" => ("build", "cargo build".to_owned()),
                _ => return None,
            };
            Some((kind, name, moved))
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            let mut i = 0;
            while i < args.len() && args[i].starts_with('-') {
                if ["--prefix", "-C", "--dir", "--cwd"].contains(&args[i]) && i + 1 < args.len() {
                    moved = Some(args[i + 1].to_owned());
                    i += 1;
                } else if ["--filter", "-w", "--workspace"].contains(&args[i]) && i + 1 < args.len() {
                    i += 1;
                }
                i += 1;
            }
            let mut rest: &[&str] = &args[i.min(args.len())..];
            let ran = matches!(rest.first(), Some(&"run" | &"run-script"));
            if ran {
                rest = &rest[1..];
            }
            let mut script = rest.first().copied().unwrap_or("");
            if script == "t" && base == "npm" && !ran {
                script = "test";
            }
            if !SCRIPT.is_match(script) || (base == "bun" && !ran && script != "test") {
                return None;
            }
            let root = script.split(':').next().unwrap_or_default();
            let kind = match root {
                "test" => "test",
                "lint" => "lint",
                "build" => "build",
                _ if root.contains("type") => "types",
                _ => "test",
            };
            Some((kind, format!("{base} {script}"), moved))
        }
        "go" | "swift" => {
            let kind = match first {
                "test" => "test",
                "vet" if base == "go" => "lint",
                "build" => "build",
                _ => return None,
            };
            Some((kind, format!("{base} {first}"), None))
        }
        "make" | "just" => {
            if args.iter().any(|a| *a == "-n" || *a == "-q") {
                return None;
            }
            let mut targets = Vec::new();
            let mut i = 0;
            while i < args.len() {
                if (args[i] == "-C" || args[i] == "--directory") && i + 1 < args.len() {
                    moved = Some(args[i + 1].to_owned());
                    i += 2;
                    continue;
                }
                if !args[i].starts_with('-') && !args[i].contains('=') {
                    targets.push(args[i]);
                }
                i += 1;
            }
            targets.into_iter().find_map(|target| {
                let found = TARGET.captures(target)?;
                let kind = if &found[1] == "lint" { "lint" } else { "test" };
                Some((kind, format!("{base} {target}"), moved.clone()))
            })
        }
        "nexus" if first == "check" => found("test", "nexus check"),
        "node" if args.contains(&"--test") => found("test", "node --test"),
        _ => None,
    }
}

const NOISE: [&str; 16] = [
    "--",
    "-q",
    "-qq",
    "-v",
    "-vv",
    "-s",
    "-x",
    "--quiet",
    "--verbose",
    "--no-header",
    "--nocapture",
    "--locked",
    "--frozen",
    "--offline",
    "--release",
    "--no-fail-fast",
];
const NOISE_VALUE: [&str; 10] = [
    "--tb",
    "-j",
    "--jobs",
    "--color",
    "--config",
    "--message-format",
    "--durations",
    "--maxfail",
    "--timeout",
    "--target-dir",
];
const WIDEN: [&str; 5] = ["--all-targets", "--workspace", "--all", "--all-features", "--strict"];

/// `(targets, widen, scope)` of a recognised command. An unknown flag counts as narrowing.
fn narrowing(kind: &str, name: &str, words: &[String]) -> (Vec<String>, Vec<String>, Option<&'static str>) {
    let tool = name.split_whitespace().next().unwrap_or_default();
    let last = name.split_whitespace().last().unwrap_or_default();
    let bases: Vec<&str> = words.iter().map(|w| w.rsplit('/').next().unwrap_or_default()).collect();
    let at = [last, tool].iter().find_map(|token| bases.iter().position(|base| base == token)).unwrap_or(0);
    let (mut targets, mut widen) = (Vec::new(), Vec::new());
    let mut args = words.iter().skip(at + 1).map(String::as_str);
    while let Some(arg) = args.next() {
        let flag = arg.split('=').next().unwrap_or_default();
        if NOISE_VALUE.contains(&flag)
            || flag == "--manifest-path"
            || (tool == "pytest" && (flag == "-n" || flag == "-p"))
        {
            if !arg.contains('=') {
                args.next();
            }
        } else if ["-D", "-F", "--deny", "--forbid", "--features"].contains(&arg) {
            widen.push(format!("{arg} {}", args.next().unwrap_or("")));
        } else if WIDEN.contains(&arg) || arg == "./..." || flag == "--features" {
            widen.push(arg.to_owned());
        } else if tool == "tsc" && (arg == "-p" || arg == "--project") {
            let value = args.next().unwrap_or(".");
            if value != "." {
                targets.push(format!("{arg} {value}"));
            }
        } else if !(NOISE.contains(&arg)
            || ["--fail-fast", "--noEmit", "--check"].contains(&arg)
            || (arg == "." && ["ruff", "eslint", "pytest"].contains(&tool))
            || (arg == "check" && (tool == "ruff" || tool == "ty"))
            || (arg == "run" && tool == "vitest"))
        {
            targets.push(arg.to_owned());
        }
    }
    let scope = if !targets.is_empty() {
        Some("part")
    } else if kind == "custom"
        || ["make", "just", "npm", "pnpm", "yarn", "bun", "nexus", "node"].contains(&tool)
        || (tool == "go" && !widen.iter().any(|w| w == "./..."))
    {
        None
    } else {
        Some("all")
    };
    targets.sort();
    widen.sort();
    (targets, widen, scope)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub kind: &'static str,
    pub name: String,
    /// `None`: the command moved somewhere that cannot be worked out.
    pub directory: Option<String>,
    pub index: usize,
    /// What narrows it: paths, filters, packages.
    pub targets: Vec<String>,
    /// What makes it cover or demand more.
    pub widen: Vec<String>,
    /// `all`, `part` or unknown.
    pub scope: Option<&'static str>,
}

#[derive(Debug, Default)]
pub struct Found {
    pub commands: Vec<Simple>,
    pub checks: Vec<Check>,
    pub odd: bool,
    pub missing_directory: bool,
    pub negated: bool,
    /// Commands whose failure would also make the status nonzero.
    pub others: HashSet<usize>,
}

fn expanduser(path: &str) -> String {
    if (path == "~" || path.starts_with("~/"))
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{}{}", home.trim_end_matches('/'), &path[1..]);
    }
    path.to_owned()
}

fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

fn moved_to(directory: Option<&str>, target: &str) -> Option<String> {
    let expanded = expanduser(target);
    if directory.is_none() && !expanded.starts_with('/') {
        return None;
    }
    if target.contains('$') || target.contains('*') || target == "-" {
        return None;
    }
    if expanded.starts_with('/') {
        return Some(normpath(&expanded));
    }
    Some(normpath(&format!("{}/{expanded}", directory.unwrap_or("/"))))
}

/// Commands whose own failure is not a realistic reason for a nonzero status.
fn harmless(words: &[String]) -> bool {
    let Some(first) = words.first() else { return true };
    let first = first.as_str();
    ["cd", "export", "echo", "printf", "set", "true", "pwd", "unset", "sleep", "}", "{"].contains(&first)
        || ((first == "source" || first == ".") && words.get(1).is_some_and(|w| w.ends_with("activate")))
}

/// The checks in `command`. `listed` is the project's `[checks]`: name -> command prefix.
pub fn find(command: &str, directory: &str, listed: &[(String, String)]) -> Found {
    let (commands, odd) = parse(command);
    let mut found = Found { odd, ..Found::default() };
    let prefixes: Vec<(&str, Vec<String>)> = listed
        .iter()
        .map(|(name, prefix)| (name.as_str(), parse(prefix).0.into_iter().next().map(|s| s.words).unwrap_or_default()))
        .collect();
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut here: Option<String> = Some(directory.to_owned());
    for (index, simple) in commands.iter().enumerate() {
        while stack.len() < simple.depth {
            stack.push(here.clone());
        }
        while stack.len() > simple.depth {
            here = stack.pop().flatten();
        }
        let (mut words, moved, negated) = strip(&simple.words);
        found.negated |= negated;
        let first = words.first().map_or("", String::as_str);
        if simple.words.first().is_some_and(|w| is_control(w))
            || ["trap", "eval", "exit", "return", "break", "continue"].contains(&first)
            || (words.len() >= 2 && words[0] == "set" && words[1] == "+e")
        {
            found.odd = true;
        }
        if first == "cd" || first == "pushd" {
            let target =
                words[1..].iter().find(|w| *w != "--" && !w.starts_with('-') || *w == "-").map_or("~", String::as_str);
            here = moved_to(here.as_deref(), target);
            if here.as_deref().is_some_and(|here| !Path::new(here).is_dir()) {
                found.missing_directory = true;
            }
            continue;
        }
        let at = match moved.as_deref().filter(|moved| !moved.is_empty()) {
            Some(moved) => moved_to(here.as_deref(), moved),
            None => here.clone(),
        };
        let mut custom = None;
        for (name, prefix) in &prefixes {
            if !prefix.is_empty() && (words.starts_with(prefix) || simple.words.starts_with(prefix)) {
                if !words.starts_with(prefix) {
                    words = &simple.words;
                }
                let mut extra = words[prefix.len()..].to_vec();
                extra.sort();
                custom = Some(((*name).to_owned(), extra));
                break;
            }
        }
        let check = match custom {
            Some((name, targets)) => {
                let scope = (!targets.is_empty()).then_some("part");
                Some(Check { kind: "custom", name, directory: at.clone(), index, targets, widen: Vec::new(), scope })
            }
            None => recognize_words(words).map(|(kind, name, option)| {
                let (targets, widen, scope) = narrowing(kind, &name, words);
                let directory = match option.filter(|option| !option.is_empty()) {
                    Some(option) => moved_to(at.as_deref(), &option),
                    None => at.clone(),
                };
                Check { kind, name, directory, index, targets, widen, scope }
            }),
        };
        match check {
            Some(check) => found.checks.push(check),
            None => {
                let filter = index > 0
                    && commands[index - 1].op == "|"
                    && words.first().is_some_and(|w| ["tail", "head", "cat", "tee"].contains(&w.as_str()));
                if !harmless(words) && !filter {
                    found.others.insert(index);
                }
            }
        }
    }
    found.commands = commands;
    found
}

/// Why exit status 0 does not prove that every check in the command succeeded.
fn hidden_by(found: &Found) -> Option<String> {
    if found.odd {
        return Some("shell control flow can hide the check's status".into());
    }
    if found.negated {
        return Some("the status is negated with `!`".into());
    }
    let commands = &found.commands;
    let first = found.checks.first()?.index;
    if commands[..first].iter().any(|s| s.op == "||") {
        return Some("an earlier `||` may have skipped the check".into());
    }
    let pipefail = commands[..first]
        .iter()
        .any(|s| s.words.first().is_some_and(|w| w == "set") && s.words.iter().any(|w| w == "pipefail"));
    let mut last_pipeline = commands.len().saturating_sub(1);
    while last_pipeline > 0 && commands[last_pipeline - 1].op == "|" {
        last_pipeline -= 1;
    }
    for check in &found.checks {
        for index in check.index..commands.len().saturating_sub(1) {
            let op = commands[index].op.as_str();
            if [";", "||", "&"].contains(&op) {
                return Some(format!("a later `{op}` can hide its status"));
            }
            if op != "|" {
                continue;
            }
            let reader = &commands[index + 1].words;
            let cut = reader.first().is_some_and(|w| w == "head")
                || (reader.first().is_some_and(|w| ["grep", "rg", "sed"].contains(&w.as_str()))
                    && reader[1..].iter().any(|w| CUTTING.is_match(w)));
            if cut {
                return Some("its output was cut off by the next command in the pipe".into());
            }
            if index < last_pipeline && !pipefail {
                return Some("it ran in an earlier pipeline whose status is not seen".into());
            }
        }
        if commands[check.index].op == "&" {
            return Some("it was started in the background".into());
        }
    }
    None
}

type Judgement = (&'static str, Option<String>);

fn unclear(reason: impl Into<String>) -> Judgement {
    ("unclear", Some(reason.into()))
}

fn one_of(found: &Found) -> Judgement {
    if found.checks.len() > 1 {
        let names: Vec<&str> = found.checks.iter().map(|c| c.name.as_str()).collect();
        return ("failed", Some(format!("one of {} failed", names.join(", "))));
    }
    ("failed", None)
}

/// The result read from the last pipeline's own exit codes, when they are known to be that pipeline's.
fn from_codes(found: &Found, exit_code: i64, codes: &[i64]) -> Option<Judgement> {
    let commands = &found.commands;
    let mut start = commands.len().checked_sub(1)?;
    while start > 0 && commands[start - 1].op == "|" {
        start -= 1;
    }
    let stages = commands.len() - start;
    if found.odd
        || found.negated
        || (exit_code != 0 && found.missing_directory)
        || stages < 2
        || codes.len() != stages
        || commands[start..].iter().any(|s| s.depth > 0)
        || commands.iter().any(|s| s.op == "||" || s.op == "&")
    {
        return None;
    }
    // After a failure an earlier pipeline may be the last that ran, and have as many stages.
    if exit_code != 0 && commands[..start].iter().any(|s| s.op == "|") {
        return None;
    }
    let mut last = found.checks.iter().filter(|c| c.index >= start).peekable();
    let skipped =
        found.checks.iter().filter(|c| c.index < start).any(|c| commands[c.index..start].iter().any(|s| s.op != "&&"));
    if last.peek().is_none() || skipped {
        return None;
    }
    let Some(code) = last.map(|c| codes[c.index - start]).find(|code| *code != 0) else {
        return Some(("passed", None));
    };
    Some(if code == 141 {
        unclear("its output was cut off by the next command in the pipe")
    } else if code > 128 {
        unclear("killed by a signal")
    } else if [124, 126, 127].contains(&code) {
        unclear(format!("exit code {code}: timed out or could not be run"))
    } else {
        one_of(found)
    })
}

/// How a command ended.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub timed_out: bool,
    pub killed: bool,
    pub hidden: String,
    pub pipestatus: String,
}

/// `(result, reason)` from the process facts and the command's shape only.
pub fn judge(found: &Found, exit_code: Option<i64>, facts: &Facts) -> (&'static str, Option<String>) {
    if facts.timed_out {
        return unclear("timed out");
    }
    if facts.killed {
        return unclear("killed");
    }
    let Some(code) = exit_code else { return unclear("no exit code") };
    if !(0..=128).contains(&code) {
        return unclear("killed by a signal");
    }
    let codes: Vec<i64> = facts
        .pipestatus
        .split_whitespace()
        .filter(|c| c.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|c| c.parse().ok())
        .collect();
    if let Some(known) = from_codes(found, code, &codes) {
        return known;
    }
    if code == 0 {
        let hidden = facts.hidden.strip_prefix(" · ").unwrap_or(&facts.hidden);
        let reason = if hidden.is_empty() { hidden_by(found) } else { Some(hidden.to_owned()) };
        return match reason {
            Some(reason) => unclear(reason),
            None => ("passed", None),
        };
    }
    if [124, 126, 127].contains(&code) {
        return unclear(format!("exit code {code}: timed out or could not be run"));
    }
    if found.missing_directory {
        return unclear("a `cd` target is missing, so the check may not have run");
    }
    if !found.others.is_empty() || found.odd || found.negated {
        return unclear(format!("exit code {code} may come from another command"));
    }
    one_of(found)
}

// --- Project settings ----------------------------------------------------------------------------------------

/// `[checks]` of `<project>/.nexus/config.toml`: `name = "command prefix"`. Project files are trusted
/// configuration, as for project MCP; these entries are only compared with commands, never run.
pub fn project_checks(project: &Path) -> Vec<(String, String)> {
    let path = project.join(".nexus").join("config.toml");
    match std::fs::metadata(&path) {
        Ok(info) if info.is_file() && info.len() <= MAX_CONFIG_BYTES => {}
        _ => return Vec::new(),
    }
    let document = std::fs::read_to_string(&path)
        .map_err(|error| error.to_string())
        .and_then(|text| text.parse::<toml_edit::DocumentMut>().map_err(|error| error.to_string()));
    let document = match document {
        Ok(document) => document,
        Err(error) => {
            tracing::warn!("ignoring {}: {error}", path.display());
            return Vec::new();
        }
    };
    let Some(table) = document.get("checks").and_then(|item| item.as_table_like()) else { return Vec::new() };
    let mut out = IndexMap::new();
    for (name, value) in table.iter() {
        if let Some(value) = value.as_str().filter(|value| !value.trim().is_empty()) {
            out.insert(name.chars().take(80).collect::<String>(), value.to_owned());
        }
    }
    out.into_iter().collect()
}

// --- The working tree ----------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Tree {
    pub commit: Option<String>,
    pub dirty: bool,
    pub full: String,
    /// Without untracked files, which a check may itself create.
    pub tracked: String,
}

fn git(directory: &Path, args: &[&str], deadline: Instant) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .args(["--no-optional-locks", "-C"])
        .arg(directory)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let mut pause = Duration::from_micros(200);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.join().ok()?.ok()?;
    status.filter(|status| status.success()).map(|_| out)
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// HEAD, `git status` and the size and mtime of changed files; `None` outside a repository or when slow.
/// Blocks: call it through `spawn_blocking`.
pub fn fingerprint(directory: &Path) -> Option<Tree> {
    fingerprint_by(directory, Instant::now() + FINGERPRINT)
}

fn fingerprint_by(directory: &Path, deadline: Instant) -> Option<Tree> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let top = git(directory, &["rev-parse", "--show-toplevel"], deadline)?;
    let top = PathBuf::from(std::ffi::OsStr::from_bytes(top.strip_suffix(b"\n").unwrap_or(&top)));
    let raw = git(directory, &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"], deadline)?;
    let (mut full, mut tracked) = (Sha256::new(), Sha256::new());
    let (mut commit, mut dirty) = (None, false);
    let mut entries = raw.split(|&b| b == 0);
    while let Some(entry) = entries.next() {
        let Some(&kind) = entry.first() else { continue };
        if kind == b'#' {
            if let Some(oid) = entry.strip_prefix(b"# branch.oid ") {
                let oid = std::str::from_utf8(oid).ok()?;
                commit = (oid != "(initial)").then(|| oid.to_owned());
                full.update(entry);
                tracked.update(entry);
            }
            continue;
        }
        dirty = true;
        let fields = match kind {
            b'1' => 8,
            b'2' => 9,
            b'u' => 10,
            _ => 1,
        };
        let parts: Vec<&[u8]> = entry.splitn(fields + 1, |&b| b == b' ').collect();
        let path = top.join(std::ffi::OsStr::from_bytes(parts.last()?));
        let mut extra = entry.to_vec();
        if kind == b'2' {
            extra.extend_from_slice(entries.next().unwrap_or_default());
        }
        if matches!(kind, b'1' | b'2' | b'u') && parts.get(2)?.starts_with(b"S") {
            if path.is_dir() {
                extra.extend_from_slice(fingerprint_by(&path, deadline)?.full.as_bytes());
            }
        } else {
            match std::fs::symlink_metadata(&path) {
                Ok(info) => {
                    let mtime = i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec());
                    extra.extend_from_slice(format!(" {} {mtime}", info.size()).as_bytes());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => extra.extend_from_slice(b" gone"),
                Err(_) => return None,
            }
        }
        extra.push(0);
        full.update(&extra);
        if kind != b'?' {
            tracked.update(&extra);
        }
        if Instant::now() > deadline {
            return None;
        }
    }
    Some(Tree { commit, dirty, full: hex(full), tracked: hex(tracked) })
}

async fn tree_of(directory: PathBuf) -> Option<Tree> {
    tokio::task::spawn_blocking(move || fingerprint(&directory)).await.ok().flatten()
}

// --- The record ----------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Row {
    id: String,
    session_id: String,
    root: String,
    turn_id: Option<String>,
    call_id: Option<String>,
    kind: &'static str,
    name: String,
    items: String,
    command: String,
    directory: String,
    started: f64,
}

#[derive(Default)]
struct Outcome {
    finished: Option<f64>,
    result: &'static str,
    exit_code: Option<i64>,
    reason: Option<String>,
    commit: Option<String>,
    dirty: Option<bool>,
    fingerprint: Option<String>,
}

/// A recognised command that has started. `finish` writes its one row; dropping it unfinished records it as
/// killed (the call was cancelled).
pub struct Pending {
    owner: Arc<Checks>,
    found: Found,
    row: Row,
    before: Option<Tree>,
    done: bool,
}

impl Pending {
    fn judged(&self, exit_code: Option<i64>, after: Option<&Tree>, facts: &Facts) -> Outcome {
        let (result, reason) = judge(&self.found, exit_code, facts);
        let mut outcome = Outcome {
            finished: Some(nx_base::time::now()),
            result,
            reason,
            exit_code: exit_code.filter(|code| *code >= 0),
            ..Outcome::default()
        };
        if let (Some(after), Some(before)) = (after, &self.before) {
            // Tracked files changed while it ran: it did not necessarily see what is there now.
            let seen = if before.tracked != after.tracked { before } else { after };
            outcome.commit = seen.commit.clone();
            outcome.dirty = Some(seen.dirty);
            outcome.fingerprint = Some(seen.full.clone());
        }
        outcome
    }

    /// The command never started.
    pub fn discard(mut self) {
        self.done = true;
        let id = self.row.id.clone();
        self.owner.write(move |db| db.execute("delete from check_run where id = ?", [id]).map(|_| ()));
    }

    pub async fn finish(mut self, exit_code: Option<i64>, facts: Facts) {
        let directory = self.found.checks.first().and_then(|check| check.directory.clone());
        let after = match directory {
            Some(directory) => tree_of(directory.into()).await,
            None => None,
        };
        let outcome = self.judged(exit_code, after.as_ref(), &facts);
        self.done = true;
        let row = self.row.clone();
        self.owner.run(move |db| save(db, &row, &outcome)).await;
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.done {
            // Recorded now, without waiting for the working tree.
            let outcome = self.judged(None, None, &Facts { killed: true, ..Facts::default() });
            let row = self.row.clone();
            self.owner.write(move |db| save(db, &row, &outcome));
        }
    }
}

fn save(db: &Connection, row: &Row, outcome: &Outcome) -> rusqlite::Result<()> {
    let exists = db.query_row("select 1 from session where id = ?", [&row.session_id], |_| Ok(())).optional()?;
    if exists.is_none() {
        return Ok(());
    }
    db.execute(
        "insert or replace into check_run (id, session_id, root, turn_id, call_id, kind, name, items, command, \
         directory, started, finished, result, exit_code, reason, commit_oid, dirty, fingerprint) \
         values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            row.id,
            row.session_id,
            row.root,
            row.turn_id,
            row.call_id,
            row.kind,
            row.name,
            row.items,
            row.command,
            row.directory,
            row.started,
            outcome.finished,
            outcome.result,
            outcome.exit_code,
            outcome.reason,
            outcome.commit,
            outcome.dirty.map(i64::from),
            outcome.fingerprint
        ],
    )?;
    Ok(())
}

const SCHEMA: &str = "
        create table if not exists check_run (
          id text primary key, session_id text not null references session(id) on delete cascade,
          root text not null, turn_id text, call_id text, kind text not null, name text not null,
          items text not null, command text not null, directory text not null, started real not null,
          finished real, result text not null, exit_code integer, reason text, commit_oid text,
          dirty integer, fingerprint text
        );
        create index if not exists check_run_root on check_run(root, started);
        create index if not exists check_run_session on check_run(session_id);
        create table if not exists check_turn (
          turn_id text primary key, session_id text not null references session(id) on delete cascade,
          directory text not null, started real not null, request integer not null, before text, changed integer
        );
        create index if not exists check_turn_session on check_turn(session_id);
        ";

struct RunRow {
    name: String,
    kind: String,
    items: Vec<Value>,
    command: String,
    directory: String,
    result: String,
    reason: Option<String>,
    exit_code: Option<i64>,
    finished: Option<f64>,
    commit: Option<String>,
    dirty: Option<i64>,
    fingerprint: Option<String>,
    session_id: String,
}

/// Whether one item of a later run supersedes one of an earlier run. A passing or narrower run never hides a
/// broader failure or unclear result. Items are `[name, directory, targets, widen, scope]`.
fn covers(later: &Value, earlier: &Value, failed: bool) -> bool {
    if later[0] != earlier[0] || later[1] != earlier[1] {
        return false;
    }
    let wider = |item: &Value| item[3].as_array().cloned().unwrap_or_default();
    let later_widen = wider(later);
    !failed
        || (wider(earlier).iter().all(|value| later_widen.contains(value))
            && (later[2] == earlier[2] || later[2].as_array().is_none_or(Vec::is_empty)))
}

/// The rows (oldest first) that no later finished runs supersede.
fn current(mut rows: Vec<RunRow>) -> Vec<RunRow> {
    let keep: Vec<bool> = (0..rows.len())
        .map(|i| {
            let row = &rows[i];
            let failed = row.result != "passed";
            row.result == "running"
                || !row.items.iter().all(|earlier| {
                    rows[i + 1..]
                        .iter()
                        .filter(|later| later.result != "running")
                        .flat_map(|later| &later.items)
                        .any(|later| covers(later, earlier, failed))
                })
        })
        .collect();
    let mut keep = keep.into_iter();
    rows.retain(|_| keep.next() == Some(true));
    rows
}

struct Loaded {
    rows: Vec<RunRow>,
    status: &'static str,
    /// For a turn still running: the fingerprint to compare the tree with, and where.
    before: Option<(String, String)>,
}

pub struct Checks {
    runtime: Weak<Runtime>,
    /// A connection of its own: the tables are this module's, and SQLite serializes it with the store's writer.
    db: Mutex<Option<Connection>>,
    /// Root session id -> what it was last told.
    watched: Mutex<IndexMap<String, String>>,
    /// Root session id -> its turn's first fingerprint is being taken.
    starting: Mutex<HashMap<String, watch::Receiver<()>>>,
    cache: Mutex<HashMap<String, (Instant, Option<Tree>)>>,
    poller: Mutex<Option<tokio::task::JoinHandle<()>>>,
    jobs: Mutex<HashMap<String, Pending>>,
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("pragma foreign_keys = on; pragma synchronous = normal; pragma wal_autocheckpoint = 0")?;
    db.execute_batch(SCHEMA)?;
    db.execute(
        "update check_run set result = 'unclear', reason = 'Core stopped while it ran' where result = 'running'",
        [],
    )?;
    Ok(db)
}

impl Runtime {
    /// Created on first use; startup calls it so that runs a stopped Core left `running` are closed.
    pub fn checks(&self) -> Arc<Checks> {
        let any = self.checks.get_or_init(|| {
            let db = open(self.store.path()).map_err(|error| tracing::warn!("checks are not recorded: {error}")).ok();
            Arc::new(Arc::new(Checks {
                runtime: self.weak(),
                db: Mutex::new(db),
                watched: Mutex::default(),
                starting: Mutex::default(),
                cache: Mutex::default(),
                poller: Mutex::default(),
                jobs: Mutex::default(),
            }))
        });
        match any.downcast_ref::<Arc<Checks>>() {
            Some(checks) => checks.clone(),
            None => unreachable!("only this function fills the slot"),
        }
    }
}

impl Checks {
    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
        let db = self.db.lock();
        f(db.as_ref()?).map_err(|error| tracing::warn!("checks: {error}")).ok()
    }

    async fn run<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Option<T> {
        let checks = self.clone();
        tokio::task::spawn_blocking(move || checks.with(f)).await.ok().flatten()
    }

    /// A write from a place that cannot await (a drop).
    fn write(self: &Arc<Self>, f: impl FnOnce(&Connection) -> rusqlite::Result<()> + Send + 'static) {
        let checks = self.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(move || checks.with(f));
            }
            Err(_) => {
                checks.with(f);
            }
        }
    }

    /// The recognised checks of a command that is about to run.
    pub async fn begin(
        self: &Arc<Self>,
        session: &Session,
        root: &str,
        command: &str,
        directory: &str,
        call_id: Option<&str>,
    ) -> Option<Pending> {
        let runtime = self.runtime.upgrade()?;
        let project = runtime.store.peek(|db| db.project(&session.project_id)).ok().flatten();
        let (command_text, place) = (command.to_owned(), directory.to_owned());
        let found = tokio::task::spawn_blocking(move || {
            let listed = project.map(|p| project_checks(Path::new(&p.path))).unwrap_or_default();
            find(&command_text, &place, &listed)
        })
        .await
        .ok()?;
        let first = found.checks.first()?.clone();
        let session_id = session.id.clone();
        let turn_id: Option<String> = self
            .run(move |db| {
                db.query_row(
                    "select id from turn where session_id = ? and status = 'running' order by started desc limit 1",
                    [session_id],
                    |row| row.get(0),
                )
                .optional()
            })
            .await
            .flatten();
        let started = nx_base::time::now();
        let before = match &first.directory {
            Some(path) => tree_of(path.into()).await,
            None => None,
        };
        let items: Vec<Value> = found
            .checks
            .iter()
            .map(|c| json!([c.name, c.directory.as_deref().unwrap_or(directory), c.targets, c.widen, c.scope]))
            .collect();
        let row = Row {
            id: nx_base::ids::new_id("chk"),
            session_id: session.id.clone(),
            root: root.to_owned(),
            turn_id,
            call_id: call_id.map(str::to_owned),
            kind: first.kind,
            name: first.name,
            items: nx_base::json::py_dumps(&items.into(), &Default::default()),
            command: clip(command, MAX_COMMAND),
            directory: first.directory.unwrap_or_else(|| directory.to_owned()),
            started,
        };
        let pending = Pending { owner: self.clone(), found, row, before, done: false };
        let outcome = Outcome {
            result: "running",
            commit: pending.before.as_ref().and_then(|tree| tree.commit.clone()),
            dirty: pending.before.as_ref().map(|tree| tree.dirty),
            ..Outcome::default()
        };
        let row = pending.row.clone();
        self.run(move |db| save(db, &row, &outcome)).await;
        Some(pending)
    }

    /// Keep a background command's record until its job ends.
    pub fn job_started(&self, job_id: &str, pending: Pending) {
        self.jobs.lock().insert(job_id.to_owned(), pending);
    }

    pub async fn job_finished(&self, job_id: &str, exit_code: Option<i64>, facts: Facts) {
        let pending = self.jobs.lock().remove(job_id);
        if let Some(pending) = pending {
            pending.finish(exit_code, facts).await;
        }
    }

    /// `request`: the user typed the message that starts this turn, so earlier checks are no longer its own.
    pub fn turn_started(self: &Arc<Self>, session: &Session, turn_id: &str, request: bool) {
        self.with(|db| {
            db.execute(
                "insert or replace into check_turn (turn_id, session_id, directory, started, request) \
                 select id, ?, ?, started, ? from turn where id = ?",
                params![session.id, session.directory, i64::from(request), turn_id],
            )
        });
        let (done, waiting) = watch::channel(());
        self.starting.lock().insert(session.id.clone(), waiting.clone());
        let (checks, directory, turn_id) = (self.clone(), PathBuf::from(&session.directory), turn_id.to_owned());
        let session_id = session.id.clone();
        tokio::spawn(async move {
            if let Some(tree) = tree_of(directory).await {
                checks
                    .run(move |db| {
                        db.execute("update check_turn set before = ? where turn_id = ?", params![tree.full, turn_id])
                    })
                    .await;
            }
            // As `checks.py`: forget this turn's entry, unless a newer turn has replaced it.
            {
                let mut starting = checks.starting.lock();
                if starting.get(&session_id).is_some_and(|current| current.same_channel(&waiting)) {
                    starting.remove(&session_id);
                }
            }
            drop(done);
        });
    }

    /// Before a command may change files: the turn's first fingerprint has been taken.
    pub async fn ready(&self, root: &str) {
        let waiting = self.starting.lock().get(root).cloned();
        if let Some(mut waiting) = waiting {
            // The sender is only ever dropped, when the fingerprint is stored.
            while waiting.changed().await.is_ok() {}
        }
    }

    /// Note whether a root turn left the working tree changed. Other sessions' turns have no row.
    pub async fn turn_finished(self: &Arc<Self>, session_id: &str, turn_id: &str) {
        self.ready(session_id).await;
        let id = turn_id.to_owned();
        let row = self
            .run(move |db| {
                db.query_row("select changed, before, directory from check_turn where turn_id = ?", [id], |row| {
                    Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?))
                })
                .optional()
            })
            .await
            .flatten();
        let Some((None, Some(before), directory)) = row else { return };
        let Some(tree) = tree_of(PathBuf::from(&directory)).await else { return };
        let changed = tree.full != before;
        // Some session in the tree works elsewhere, where the turn's fingerprint does not look.
        if !changed {
            let root = session_id.to_owned();
            let moved = self
                .run(move |db| {
                    let mut moved = false;
                    for id in tree_sessions(db, &root)? {
                        let other: Option<String> = db
                            .query_row("select directory from session where id = ?", [id], |row| row.get(0))
                            .optional()?;
                        moved |= other.is_some_and(|other| other != directory);
                    }
                    Ok(moved)
                })
                .await;
            if moved != Some(false) {
                return;
            }
        }
        let id = turn_id.to_owned();
        self.run(move |db| {
            db.execute("update check_turn set changed = ? where turn_id = ?", params![i64::from(changed), id])
        })
        .await;
    }

    // --- Rollup ----------------------------------------------------------------------------------------------

    async fn now(&self, directory: &str) -> Option<Tree> {
        if let Some((at, tree)) = self.cache.lock().get(directory)
            && at.elapsed() < CACHE
        {
            return tree.clone();
        }
        let tree = tree_of(directory.into()).await;
        let mut cache = self.cache.lock();
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(directory.to_owned(), (Instant::now(), tree.clone()));
        tree
    }

    /// The stored part of a rollup: its rows and the status without looking at the tree now.
    fn load(db: &Connection, runtime: &Runtime, root: &str, turn_id: &str) -> rusqlite::Result<Option<Loaded>> {
        let turn: Option<f64> = db
            .query_row("select started from turn where id = ? and session_id = ?", [turn_id, root], |r| r.get(0))
            .optional()?;
        let Some(started) = turn else { return Ok(None) };
        let since: f64 = db
            .query_row(
                "select max(started) from check_turn where session_id = ? and request = 1 and started <= ?",
                params![root, started],
                |r| r.get::<_, Option<f64>>(0),
            )?
            .unwrap_or(0.0);
        let until: f64 = db
            .query_row(
                "select min(started) from turn where session_id = ? and started > ?",
                params![root, started],
                |r| r.get::<_, Option<f64>>(0),
            )?
            .unwrap_or(f64::INFINITY);
        let mut statement = db.prepare_cached(
            "select name, kind, items, command, directory, result, reason, exit_code, finished, commit_oid, dirty, \
             fingerprint, session_id from check_run where root = ? and started >= ? and started < ? \
             order by started, rowid",
        )?;
        let rows = statement
            .query_map(params![root, since, until], |r| {
                Ok(RunRow {
                    name: r.get(0)?,
                    kind: r.get(1)?,
                    items: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                    command: r.get(3)?,
                    directory: r.get(4)?,
                    result: r.get(5)?,
                    reason: r.get(6)?,
                    exit_code: r.get(7)?,
                    finished: r.get(8)?,
                    commit: r.get(9)?,
                    dirty: r.get(10)?,
                    fingerprint: r.get(11)?,
                    session_id: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let rows = current(rows);
        let loaded = |rows, status, before| Ok(Some(Loaded { rows, status, before }));
        if rows.iter().any(|row| row.result == "running") {
            return loaded(rows, "running", None);
        }
        if !rows.is_empty() {
            return loaded(rows, "ran", None);
        }
        let sessions = tree_sessions(db, root)?;
        // Only sub agents can be external workers; their launch facts are frozen in the snapshot.
        let external = sessions.iter().skip(1).any(|id| {
            let snapshot = runtime.store.peek(|db| db.snapshot(id)).ok().flatten();
            snapshot.is_some_and(|s| !s["worker"].is_null())
        });
        if external {
            return loaded(rows, "unknown", None);
        }
        let mut edited = false;
        for id in &sessions {
            edited |= db
                .query_row(
                    "select 1 from turn_tool where session_id = ? and name in ('edit', 'write', 'patch') \
                     and is_error = 0 and started >= ? and started < ? limit 1",
                    params![id, since, until],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
        }
        if edited {
            return loaded(rows, "none", None);
        }
        let mut statement = db.prepare_cached(
            "select turn_id, before, changed, directory from check_turn where session_id = ? and started >= ? \
             and started < ?",
        )?;
        let turns = statement
            .query_map(params![root, since, until], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if turns.iter().any(|turn| turn.2.is_some_and(|changed| changed != 0)) {
            return loaded(rows, "none", None);
        }
        let mine = turns.iter().find(|turn| turn.0 == turn_id);
        let unknown = turns.iter().any(|t| t.1.is_none() || (t.2.is_none() && t.0 != turn_id));
        let Some(mine) = mine.filter(|_| !unknown) else { return loaded(rows, "unknown", None) };
        if mine.2.is_none() {
            let before = mine.1.clone().filter(|_| runtime.has_turn(root)).map(|b| (b, mine.3.clone()));
            return loaded(rows, "unknown", before);
        }
        loaded(rows, "not_needed", None)
    }

    /// The checks of a root's tree since the user's last message, as of one of its turns.
    pub async fn rollup(self: &Arc<Self>, root: &str, turn_id: &str) -> Option<Value> {
        let runtime = self.runtime.upgrade()?;
        let (id, turn) = (root.to_owned(), turn_id.to_owned());
        let loaded = self.run(move |db| Self::load(db, &runtime, &id, &turn)).await.flatten()?;
        let mut status = loaded.status;
        if let Some((before, directory)) = &loaded.before
            && let Some(tree) = self.now(directory).await
        {
            status = if &tree.full != before { "none" } else { "not_needed" };
        }
        let mut checks: Vec<(usize, bool, Value)> = Vec::new();
        for row in loaded.rows {
            let mut stale = None;
            if let Some(print) = &row.fingerprint
                && let Some(now) = self.now(&row.directory).await
            {
                stale = Some(&now.full != print);
            }
            let also: Vec<Value> = row.items.iter().skip(1).map(|item| item[0].clone()).collect();
            let scopes: Vec<&Value> = row.items.iter().map(|item| &item[4]).collect();
            let scope = if scopes.iter().any(|s| *s == "part") {
                json!("part")
            } else if scopes.iter().any(|s| s.is_null()) {
                Value::Null
            } else {
                json!("all")
            };
            let order = ["failed", "running", "unclear", "passed"];
            let rank = order.iter().position(|o| *o == row.result).unwrap_or(order.len());
            checks.push((
                rank,
                stale == Some(true),
                json!({"name": row.name, "kind": row.kind, "also": also, "scope": scope, "command": row.command,
                       "directory": row.directory, "result": row.result, "reason": row.reason,
                       "exit_code": row.exit_code, "finished": row.finished, "commit": row.commit,
                       "dirty": row.dirty.map(|d| d != 0), "stale": stale, "session_id": row.session_id}),
            ));
        }
        checks.sort_by_key(|check| (check.0, check.1)); // stable: oldest first
        let checks: Vec<Value> = checks.into_iter().map(|check| check.2).collect();
        Some(json!({"status": status, "checks": checks}))
    }

    async fn latest_turn(self: &Arc<Self>, root: &str) -> Option<String> {
        let root = root.to_owned();
        self.run(move |db| {
            db.query_row("select id from turn where session_id = ? order by started desc limit 1", [root], |r| r.get(0))
                .optional()
        })
        .await
        .flatten()
    }

    /// Add `checks` to a root session's turn summaries.
    pub async fn attach(self: &Arc<Self>, session_id: &str, turns: &mut [Value]) {
        let Some(runtime) = self.runtime.upgrade() else { return };
        let session = runtime.store.peek(|db| db.session(session_id)).ok().flatten();
        if turns.is_empty() || session.is_none_or(|s| s.parent_id.is_some()) {
            return;
        }
        for turn in turns.iter_mut() {
            let Some(id) = turn["id"].as_str().map(str::to_owned) else { continue };
            if let Some(rollup) = self.rollup(session_id, &id).await {
                turn["checks"] = rollup;
            }
        }
        let newest = self.latest_turn(session_id).await;
        for turn in turns.iter() {
            if turn["id"].as_str() == newest.as_deref() && !turn["checks"].is_null() {
                self.watch(session_id, &turn["checks"]);
            }
        }
    }

    /// `GET /api/session/{id}/checks`: the tree's rollup for the root's newest turn.
    pub async fn latest(self: &Arc<Self>, session_id: &str) -> Result<Value, nx_types::CoreError> {
        let missing = || nx_types::CoreError::NotFound(format!("no session {session_id}"));
        let runtime = self.runtime.upgrade().ok_or_else(missing)?;
        let mut root = runtime.store.peek(|db| db.session(session_id)).ok().flatten().ok_or_else(missing)?;
        let mut seen = HashSet::new();
        while let Some(parent) = root.parent_id.clone().filter(|_| seen.insert(root.id.clone())) {
            root = runtime.store.peek(|db| db.session(&parent)).ok().flatten().ok_or_else(missing)?;
        }
        let turn_id = self.latest_turn(&root.id).await;
        let rollup = match &turn_id {
            Some(turn_id) => self.rollup(&root.id, turn_id).await,
            None => None,
        };
        if let Some(rollup) = &rollup {
            self.watch(&root.id, rollup);
        }
        Ok(json!({"session_id": root.id, "turn_id": turn_id, "checks": rollup}))
    }

    // --- Later changes ---------------------------------------------------------------------------------------

    fn signature(rollup: &Value) -> String {
        nx_base::json::py_dumps(rollup, &nx_base::json::PyOptions::default().sorted())
    }

    pub fn watch(self: &Arc<Self>, root: &str, rollup: &Value) {
        let mut watched = self.watched.lock();
        watched.shift_remove(root);
        watched.insert(root.to_owned(), Self::signature(rollup));
        while watched.len() > MAX_WATCHED {
            watched.shift_remove_index(0);
        }
        drop(watched);
        let mut poller = self.poller.lock();
        if poller.as_ref().is_none_or(|task| task.is_finished()) {
            *poller = Some(tokio::spawn(self.clone().poll()));
        }
    }

    async fn poll(self: Arc<Self>) {
        while !self.watched.lock().is_empty() {
            tokio::time::sleep(EVENT).await;
            let Some(runtime) = self.runtime.upgrade() else { return };
            if runtime.bus.subscriber_count() == 0 {
                continue;
            }
            let roots: Vec<String> = self.watched.lock().keys().cloned().collect();
            for root in roots {
                let turn_id = self.latest_turn(&root).await;
                let rollup = match &turn_id {
                    Some(turn_id) => self.rollup(&root, turn_id).await,
                    None => None,
                };
                let Some(rollup) = rollup else {
                    self.watched.lock().shift_remove(&root);
                    continue;
                };
                let seen = Self::signature(&rollup);
                let changed = match self.watched.lock().get_mut(&root) {
                    Some(last) if *last != seen => {
                        *last = seen;
                        true
                    }
                    _ => false,
                };
                if changed {
                    let data = json!({"session_id": root, "turn_id": turn_id, "checks": rollup});
                    let to = Publish { durable: false, ..Publish::session(root.as_str()) };
                    if let Err(error) = runtime.bus.publish("session.checks", data, to) {
                        tracing::warn!("could not refresh checks: {error}");
                    }
                }
            }
        }
    }

    pub async fn stop(&self) {
        let poller = self.poller.lock().take();
        if let Some(task) = poller {
            task.abort();
            // Aborted: the result only says so.
            let _ = task.await;
        }
    }
}

fn tree_sessions(db: &Connection, root: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = db.prepare_cached(
        "with recursive t(id) as (select ? union all select s.id from session s join t on s.parent_id = t.id) \
         select id from t",
    )?;
    statement.query_map([root], |row| row.get(0))?.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found_json(found: &Found) -> Value {
        let checks: Vec<Value> = found
            .checks
            .iter()
            .map(|c| json!([c.kind, c.name, c.directory, c.index, c.targets, c.widen, c.scope]))
            .collect();
        let mut others: Vec<usize> = found.others.iter().copied().collect();
        others.sort();
        json!({"checks": checks, "odd": found.odd, "missing": found.missing_directory, "negated": found.negated,
               "others": others})
    }

    #[tokio::test]
    async fn a_finished_first_fingerprint_is_forgotten() {
        let runtime = crate::test_support::new_runtime();
        let work = tempfile::tempdir().unwrap();
        let session = {
            let db = runtime.store.db();
            let project = db.project_for_path(&work.path().to_string_lossy(), None, false).unwrap().0;
            db.create_session(&project, nx_store::NewSession::new("t", "build")).unwrap()
        };
        let checks = runtime.checks();
        checks.turn_started(&session, "trn_first", true);
        checks.turn_started(&session, "trn_second", true);
        checks.ready(&session.id).await;
        assert!(checks.starting.lock().is_empty());
    }

    /// Written by `tests/fixtures/generate.py` from `checks.py`.
    #[test]
    fn recognition_and_results_match_python() {
        let data: Value = serde_json::from_str(include_str!("../tests/fixtures/checks.json")).unwrap();
        let listed = vec![("e2e".to_owned(), "node e2e.mjs".to_owned()), ("ci".to_owned(), "./ci.sh --all".to_owned())];
        for case in data["cases"].as_array().unwrap() {
            let command = case["command"].as_str().unwrap();
            let found = find(command, "/", &listed);
            assert_eq!(found_json(&found), case["found"], "{command:?}");
            if found.checks.is_empty() {
                continue;
            }
            for (run, expected) in data["runs"].as_array().unwrap().iter().zip(case["judged"].as_array().unwrap()) {
                let facts = Facts {
                    timed_out: run[1].as_bool().unwrap(),
                    killed: run[2].as_bool().unwrap(),
                    hidden: run[3].as_str().unwrap().to_owned(),
                    pipestatus: run[4].as_str().unwrap().to_owned(),
                };
                let (result, reason) = judge(&found, run[0].as_i64(), &facts);
                assert_eq!(&json!([result, reason]), expected, "{command:?} {run}");
            }
        }
    }
}
