//! Which checks really ran, how they ended, and on which code.
//!
//! This first section ports the shell command lexer and wrapper stripping. A result is only evidence;
//! command output is never read to decide whether a check succeeded.

const MAX_PARSED: usize = 20_000;

/// One simple shell command and the operator after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simple {
    pub words: Vec<String>,
    /// `&&`, `||`, `;`, `|`, `&`, or empty at end.
    pub op: String,
    /// Subshell depth, so a `cd` inside parentheses does not outlive them.
    pub depth: usize,
}

/// Recognized check metadata; populated by the recognition portion of this module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub kind: String,
    pub name: String,
    /// `None` means the command moved somewhere whose directory cannot be worked out.
    pub directory: Option<String>,
    pub index: usize,
    pub targets: Vec<String>,
    pub widen: Vec<String>,
    /// `all`, `part`, or unknown.
    pub scope: Option<String>,
}

/// Command analysis for the checks module.
pub struct Checks;

impl Checks {
    /// Split into simple commands. The flag is true when the text holds something this lexer does not follow
    /// (a function definition, an unterminated quote), so an exit status of 0 proves nothing.
    pub fn parse(command: &str) -> (Vec<Simple>, bool) {
        let mut out: Vec<Simple> = Vec::new();
        let mut words: Vec<String> = Vec::new();
        let mut word: Option<String> = None;
        let mut heredocs: Vec<String> = Vec::new();
        let chars: Vec<char> = command.chars().collect();
        let mut odd = chars.len() > MAX_PARSED;
        let mut text = String::new();
        let mut at = 0;
        while at < chars.len() && text.chars().count() < MAX_PARSED {
            if chars[at] == '\\' && chars.get(at + 1) == Some(&'\n') {
                at += 2;
            } else {
                text.push(chars[at]);
                at += 1;
            }
        }
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        let mut depth = 0usize;
        let mut skip = 0u8; // 1: redirect; 2: heredoc; the next word is not an argument.

        fn end_word(word: &mut Option<String>, skip: &mut u8, words: &mut Vec<String>, heredocs: &mut Vec<String>) {
            if let Some(value) = word.take() {
                if *skip == 2 {
                    heredocs.push(value);
                } else if *skip == 0 {
                    words.push(value);
                }
                *skip = 0;
            }
        }
        fn end(op: &str, word: &mut Option<String>, skip: &mut u8, words: &mut Vec<String>,
               heredocs: &mut Vec<String>, out: &mut Vec<Simple>, depth: usize) {
            end_word(word, skip, words, heredocs);
            if !words.is_empty() {
                out.push(Simple { words: std::mem::take(words), op: op.to_owned(), depth });
            } else if !op.is_empty() {
                if let Some(last) = out.last_mut() {
                    if last.op.is_empty() || (last.op == ";" && op != ";") { last.op = op.to_owned(); }
                }
            }
        }

        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied().unwrap_or('\0');
            if matches!(c, '\'' | '"' | '`') {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != c {
                    if chars[j] == '\\' && c != '\'' { j += 2; } else { j += 1; }
                }
                odd |= j >= chars.len();
                let content = if c == '`' { "$()".to_owned() } else { chars[i + 1..j.min(chars.len())].iter().collect() };
                word.get_or_insert_with(String::new).push_str(&content);
                i = (j + 1).min(chars.len());
            } else if c == '\\' {
                word.get_or_insert_with(String::new).push(next);
                i += 2;
            } else if c == '$' && next == '(' {
                let mut level = 0isize;
                let mut j = i + 1;
                while j < chars.len() {
                    if chars[j] == '(' { level += 1; }
                    if chars[j] == ')' { level -= 1; if level == 0 { break; } }
                    j += 1;
                }
                word.get_or_insert_with(String::new).push_str("$()");
                i = (j + 1).min(chars.len());
            } else if c == '#' && word.is_none() {
                while i < chars.len() && chars[i] != '\n' { i += 1; }
            } else if matches!(c, ' ' | '\t' | '\r') {
                end_word(&mut word, &mut skip, &mut words, &mut heredocs);
                i += 1;
            } else if c == '\n' {
                end(";", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                i += 1;
                while !heredocs.is_empty() {
                    let marker = heredocs.remove(0);
                    while i < chars.len() {
                        let start = i;
                        while i < chars.len() && chars[i] != '\n' { i += 1; }
                        let line: String = chars[start..i].iter().collect();
                        i = (i + 1).min(chars.len());
                        if line.trim() == marker { break; }
                    }
                }
            } else if c == '<' || c == '>' || (c == '&' && next == '>') {
                if word.as_ref().is_some_and(|s| !s.is_empty() && s.chars().all(|x| x.is_ascii_digit())) { word = None; }
                end_word(&mut word, &mut skip, &mut words, &mut heredocs);
                let candidates = ["<<<", "<<-", "<<", "&>>", "&>", ">>", ">&", "<&", ">|", "<>", ">", "<"];
                let op = candidates.iter().find(|op| chars[i..].starts_with(&op.chars().collect::<Vec<_>>())).copied().unwrap_or("<");
                i += op.chars().count();
                skip = if op == "<<" || op == "<<-" { 2 } else { 1 };
            } else if matches!(c, ';' | '&' | '|') {
                let op = if i + 1 < chars.len() && matches!((c, next), ('&','&') | ('|','|') | ('|','&') | (';',';')) {
                    chars[i..i+2].iter().collect::<String>()
                } else { c.to_string() };
                let normalized = if op == "|&" { "|" } else if op == ";;" { ";" } else { &op };
                end(normalized, &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                i += op.chars().count();
            } else if c == '(' {
                if word.is_some() || !words.is_empty() { odd = true; }
                end("", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                depth += 1;
                i += 1;
            } else if c == ')' {
                end("", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                odd |= depth == 0;
                depth = depth.saturating_sub(1);
                i += 1;
            } else {
                word.get_or_insert_with(String::new).push(c);
                i += 1;
            }
        }
        end("", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
        (out, odd)
    }

    /// Look through command wrappers. Returns the real command, a wrapper-provided directory, and `!`.
    pub fn strip(words: &[String]) -> (Vec<String>, Option<String>, bool) {
        const UV_VALUE: &[&str] = &["--extra", "--with", "--project", "--directory", "--group", "--python", "-p", "--package", "--env-file"];
        let mut i = 0usize;
        let mut moved = None;
        let mut negated = false;
        let n = words.len();
        let mut options = |i: &mut usize, value_options: &[&str], moved: &mut Option<String>| {
            while *i < n && words[*i].starts_with('-') {
                let flag = words[*i].as_str();
                if value_options.contains(&flag) && *i + 1 < n {
                    if flag == "--directory" { *moved = Some(words[*i + 1].clone()); }
                    *i += 1;
                }
                *i += 1;
            }
        };
        while i < n {
            let w = words[i].as_str();
            let following = words.get(i + 1).map(String::as_str).unwrap_or("");
            if (w.contains('=') && w.split_once('=').is_some_and(|(k,_)| !k.is_empty() && k.chars().enumerate().all(|(j,c)| if j == 0 { c.is_ascii_alphabetic() || c == '_' } else { c.is_ascii_alphanumeric() || c == '_' })))
                || ["if","then","elif","else","fi","while","until","do","done","esac"].contains(&w) || ["{","}"].contains(&w) { i += 1; }
            else if w == "!" { negated = true; i += 1; }
            else if ["env","nohup","command","exec","time","nice","stdbuf","caffeinate"].contains(&w) {
                if w == "command" && ["-v","-V"].contains(&following) { break; }
                i += 1; options(&mut i, &["-n","-u"], &mut moved);
            } else if ["timeout","gtimeout"].contains(&w) {
                i += 1; options(&mut i, &["-k","-s","--signal","--kill-after"], &mut moved);
                if i < n && words[i].chars().next().is_some_and(|c| c.is_ascii_digit()) { i += 1; }
            } else if w == "rustup" && following == "run" {
                i += 2; options(&mut i, &[], &mut moved); i += usize::from(i < n);
            } else if ["uv","poetry"].contains(&w) && following == "run" {
                i += 2; options(&mut i, UV_VALUE, &mut moved);
            } else if ["npx","bunx"].contains(&w) || (w == "pnpm" && following == "exec") {
                i += if w == "pnpm" { 2 } else { 1 }; options(&mut i, &["-p","--package"], &mut moved);
            } else { break; }
        }
        (words[i..].to_vec(), moved, negated)
    }
}

#[cfg(test)]
mod tests {
    use super::{Checks, Simple};

    #[test]
    fn parse_splits_operators_and_ignores_redirect_targets() {
        let (commands, odd) = Checks::parse("cargo test && echo done > log");
        assert!(!odd);
        assert_eq!(commands, vec![
            Simple { words: vec!["cargo".into(), "test".into()], op: "&&".into(), depth: 0 },
            Simple { words: vec!["echo".into(), "done".into()], op: String::new(), depth: 0 },
        ]);
    }

    #[test]
    fn strip_unwraps_env_and_tracks_negation() {
        let words = ["!", "env", "A=1", "cargo", "test"].map(str::to_owned);
        assert_eq!(Checks::strip(&words), (vec!["cargo".into(), "test".into()], None, true));
    }
}


// Port of checks.py:343-524. Recognition and record persistence are supplied by the other checks helpers.
const NOISE: &[&str] = &["--", "-q", "-qq", "-v", "-vv", "-s", "-x", "--quiet", "--verbose", "--no-header", "--nocapture", "--locked", "--frozen", "--offline", "--release", "--no-fail-fast", "--fail-fast", "--noEmit", "--check"];
const NOISE_VALUE: &[&str] = &["--tb", "-j", "--jobs", "--color", "--config", "--message-format", "--durations", "--maxfail", "--timeout", "--target-dir", "--manifest-path"];
const WIDEN: &[&str] = &["--all-targets", "--workspace", "--all", "--all-features", "--strict", "./..."];

/// `(targets, widen, scope)` of a recognized command. Unknown flags count as narrowing.
pub fn narrowing(kind: &str, name: &str, words: &[String]) -> (Vec<String>, Vec<String>, Option<String>) {
    let tokens: Vec<&str> = name.split_whitespace().collect();
    let tool = tokens.first().copied().unwrap_or("");
    let last = tokens.last().copied().unwrap_or("");
    let bases: Vec<&str> = words.iter().map(|word| word.rsplit('/').next().unwrap_or(word)).collect();
    let at = [last, tool].iter().find_map(|token| bases.iter().position(|base| base == token)).unwrap_or(0);
    let mut targets = Vec::new();
    let mut widen = Vec::new();
    let args = &words[at.saturating_add(1).min(words.len())..];
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let flag = arg.split('=').next().unwrap_or(arg);
        if NOISE_VALUE.contains(&flag) || (tool == "pytest" && matches!(flag, "-n" | "-p")) {
            if !arg.contains('=') { i += 1; }
        } else if matches!(arg, "-D" | "-F" | "--deny" | "--forbid" | "--features") {
            widen.push(format!("{} {}", arg, args.get(i + 1).map(String::as_str).unwrap_or("")));
            i += 1;
        } else if WIDEN.contains(&arg) || flag == "--features" {
            widen.push(arg.to_owned());
        } else if tool == "tsc" && matches!(arg, "-p" | "--project") {
            let value = args.get(i + 1).map(String::as_str).unwrap_or(".");
            if value != "." { targets.push(format!("{} {}", arg, value)); }
            i += 1;
        } else if !NOISE.contains(&arg)
            && !(arg == "." && matches!(tool, "ruff" | "eslint" | "pytest"))
            && !(arg == "check" && matches!(tool, "ruff" | "ty"))
            && !(arg == "run" && tool == "vitest") { targets.push(arg.to_owned()); }
        i += 1;
    }
    targets.sort(); targets.dedup(); widen.sort(); widen.dedup();
    let scope = if !targets.is_empty() { Some("part".to_owned()) }
        else if kind == "custom" || matches!(tool, "make" | "just" | "npm" | "pnpm" | "yarn" | "bun" | "nexus" | "node")
            || (tool == "go" && !widen.iter().any(|value| value == "./...")) { None }
        else { Some("all".to_owned()) };
    (targets, widen, scope)
}

/// Commands whose own failure is not a realistic reason for a nonzero status.
pub fn harmless(words: &[String]) -> bool {
    let Some(command) = words.first().map(String::as_str) else { return true; };
    if ["cd", "export", "echo", "printf", "set", "true", "pwd", "unset", "sleep", "}", "{"].contains(&command) { return true; }
    matches!(command, "source" | ".") && words.get(1).is_some_and(|word| word.ends_with("activate"))
}

/// Facts extracted from a shell command by `find`.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub commands: Vec<Simple>,
    pub checks: Vec<Check>,
    pub odd: bool,
    pub negated: bool,
    pub missing_directory: bool,
    pub others: std::collections::BTreeSet<usize>,
}

/// Why exit status zero does not prove that every check in the command succeeded.
pub fn hidden_by(found: &Found) -> Option<String> {
    if found.odd { return Some("shell control flow can hide the check's status".into()); }
    if found.negated { return Some("the status is negated with `!`".into()); }
    let first = found.checks.first()?.index;
    if found.commands.iter().take(first).any(|command| command.op == "||") { return Some("an earlier `||` may have skipped the check".into()); }
    let pipefail = found.commands.iter().take(first).any(|command| command.words.first().is_some_and(|word| word == "set") && command.words.iter().any(|word| word == "pipefail"));
    let mut last_pipeline = found.commands.len().saturating_sub(1);
    while last_pipeline > 0 && found.commands[last_pipeline - 1].op == "|" { last_pipeline -= 1; }
    for check in &found.checks {
        for index in check.index..found.commands.len().saturating_sub(1) {
            let op = found.commands[index].op.as_str();
            if matches!(op, ";" | "||" | "&") { return Some(format!("a later `{op}` can hide its status")); }
            if op != "|" { continue; }
            let reader = &found.commands[index + 1].words;
            if reader.first().is_some_and(|word| word == "head") || reader.first().is_some_and(|word| ["grep", "rg", "sed"].contains(&word.as_str()) && reader.iter().skip(1).any(|word| word.starts_with('-') && (word.contains('q') || word.contains('m')) || word.ends_with("q"))) {
                return Some("its output was cut off by the next command in the pipe".into());
            }
            if index < last_pipeline && !pipefail { return Some("it ran in an earlier pipeline whose status is not seen".into()); }
        }
        if found.commands.get(check.index).is_some_and(|command| command.op == "&") { return Some("it was started in the background".into()); }
    }
    None
}

/// Judge a recorded command using only its process facts and shape.
pub fn judge(found: &Found, exit_code: Option<i32>, timed_out: bool, killed: bool, hidden: &str, pipestatus: &str) -> (String, Option<String>) {
    if timed_out { return ("unclear".into(), Some("timed out".into())); }
    if killed { return ("unclear".into(), Some("killed".into())); }
    let Some(code) = exit_code else { return ("unclear".into(), Some("no exit code".into())); };
    if code < 0 || code > 128 { return ("unclear".into(), Some("killed by a signal".into())); }
    let codes: Vec<i32> = pipestatus.split_whitespace().filter_map(|value| value.parse().ok()).collect();
    let commands = &found.commands;
    let mut start = commands.len().saturating_sub(1);
    while start > 0 && commands[start - 1].op == "|" { start -= 1; }
    if !found.odd && !found.negated && !(code != 0 && found.missing_directory) && commands.len().saturating_sub(start) >= 2
        && codes.len() == commands.len() - start && !commands[start..].iter().any(|command| command.depth != 0)
        && !commands.iter().any(|command| matches!(command.op.as_str(), "||" | "&"))
        && !(code != 0 && commands[..start].iter().any(|command| command.op == "|")) {
        let last: Vec<&Check> = found.checks.iter().filter(|check| check.index >= start).collect();
        let prior_ok = found.checks.iter().filter(|check| check.index < start).all(|check| commands[check.index..start].iter().all(|command| command.op == "&&"));
        if !last.is_empty() && prior_ok {
            let bad: Vec<(&Check, i32)> = last.iter().filter_map(|check| codes.get(check.index - start).copied().filter(|value| *value != 0).map(|value| (*check, value))).collect();
            if bad.is_empty() { return ("passed".into(), None); }
            let failure = bad[0].1;
            if failure == 141 { return ("unclear".into(), Some("its output was cut off by the next command in the pipe".into())); }
            if failure > 128 { return ("unclear".into(), Some("killed by a signal".into())); }
            if [124, 126, 127].contains(&failure) { return ("unclear".into(), Some(format!("exit code {failure}: timed out or could not be run"))); }
            if found.checks.len() > 1 { return ("failed".into(), Some(format!("one of {} failed", found.checks.iter().map(|check| check.name.as_str()).collect::<Vec<_>>().join(", ")))); }
            return ("failed".into(), None);
        }
    }
    if code == 0 {
        let reason = hidden.strip_prefix(" · ").filter(|value| !value.is_empty()).map(str::to_owned).or_else(|| hidden_by(found));
        return reason.map_or(("passed".into(), None), |reason| ("unclear".into(), Some(reason)));
    }
    if [124, 126, 127].contains(&code) { return ("unclear".into(), Some(format!("exit code {code}: timed out or could not be run"))); }
    if found.missing_directory { return ("unclear".into(), Some("a `cd` target is missing, so the check may not have run".into())); }
    if !found.others.is_empty() || found.odd || found.negated { return ("unclear".into(), Some(format!("exit code {code} may come from another command"))); }
    if found.checks.len() > 1 { return ("failed".into(), Some(format!("one of {} failed", found.checks.iter().map(|check| check.name.as_str()).collect::<Vec<_>>().join(", ")))); }
    ("failed".into(), None)
}

// Last complete Python function ported: judge.

/// Find recognized checks. Recognition requires the ported command recognizer, which is not yet available.
pub fn find(_command: &str, _directory: &str, _listed: Option<&std::collections::HashMap<String, String>>) -> Result<Found, nx_types::CoreError> {
    Err(nx_types::CoreError::bad_request("check command recognition is unavailable"))
}

/// Read the project's configured check prefixes.
pub fn project_checks(_project: &str) -> Result<std::collections::HashMap<String, String>, nx_types::CoreError> {
    Err(nx_types::CoreError::bad_request("project check settings are unavailable"))
}

/// Capture the working-tree fingerprint used to distinguish pre-check code from current code.
pub fn fingerprint(_directory: &str) -> Result<Option<Tree>, nx_types::CoreError> {
    Err(nx_types::CoreError::bad_request("working-tree fingerprinting is unavailable"))
}

/// Working-tree fingerprint data. Untracked files are excluded from `tracked`.
#[derive(Clone, Debug)]
pub struct Tree { pub commit: Option<String>, pub dirty: bool, pub full: String, pub tracked: String }

// Last complete Python function ported: judge.
/// One check item stored in a run's `items` column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunItem {
    pub name: String,
    pub directory: String,
    pub targets: Vec<String>,
    pub widen: Vec<String>,
}

/// Stored run data needed when determining which runs remain current.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRecord {
    pub result: String,
    pub items: Vec<RunItem>,
}

/// Whether one item in a later run supersedes an item from an earlier run.
/// A passing or narrower run never hides a broader failure or unclear result.
pub fn covers(later: &RunItem, earlier: &RunItem, failed: bool) -> bool {
    if later.name != earlier.name || later.directory != earlier.directory {
        return false;
    }
    !failed || (earlier.widen.iter().all(|value| later.widen.contains(value))
        && (later.targets == earlier.targets || later.targets.is_empty()))
}

/// Return the oldest-first runs that no later finished run supersedes.
pub fn current(rows: &[RunRecord]) -> Vec<RunRecord> {
    rows.iter().enumerate().filter_map(|(i, row)| {
        let failed = row.result != "passed";
        let superseded = rows.iter().skip(i + 1)
            .filter(|later| later.result != "running")
            .flat_map(|later| later.items.iter())
            .collect::<Vec<_>>();
        if row.result == "running" || !row.items.iter().all(|earlier| {
            superseded.iter().any(|later| covers(later, earlier, failed))
        }) {
            Some(row.clone())
        } else {
            None
        }
    }).collect()
}

// Last Python function ported: _current.
