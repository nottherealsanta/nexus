//! Partial line staging, unstaging and discarding built from a regenerated diff (`git_patch.py`).
//!
//! The diff is handled as bytes, so a file that is not UTF-8 is patched without replacement characters.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::bytes::Regex;
use serde_json::{Value, json};

use crate::error::GitError;
use crate::git_ops;
use crate::worktrees::GIT_TIMEOUT;

type Result<T> = std::result::Result<T, GitError>;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Context,
    Plus,
    Minus,
}

#[derive(Clone, Copy)]
struct Line<'a> {
    kind: Kind,
    text: &'a [u8],
    newline: bool,
    index: usize,
}

struct Hunk<'a> {
    old_start: u64,
    new_start: u64,
    lines: Vec<Line<'a>>,
}

#[derive(Default)]
struct Flags<'a> {
    new_file: bool,
    deleted_file: bool,
    binary: bool,
    mode_change: bool,
    new_mode: Option<&'a [u8]>,
    deleted_mode: Option<&'a [u8]>,
    mode: Option<&'a [u8]>,
}

struct Parsed<'a> {
    hunks: Vec<Hunk<'a>>,
    flags: Flags<'a>,
    /// Indexes of the `+` and `-` lines.
    changed: HashSet<usize>,
}

fn last_word(line: &[u8]) -> &[u8] {
    line.rsplit(|b| *b == b' ').next().unwrap_or(line).trim_ascii()
}

fn parse(text: &[u8]) -> Result<Parsed<'_>> {
    static HUNK: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?-u)^@@ -([0-9]+)(?:,([0-9]+))? \+([0-9]+)(?:,([0-9]+))? @@").ok());
    let mut raw: Vec<&[u8]> = text.split(|b| *b == b'\n').collect();
    if raw.last().is_some_and(|l| l.is_empty()) {
        raw.pop();
    }
    let mut parsed = Parsed { hunks: Vec::new(), flags: Flags::default(), changed: HashSet::new() };
    for (index, raw) in raw.into_iter().enumerate() {
        if raw.starts_with(b"@@") {
            let number = |found: &regex::bytes::Captures, group| {
                found.get(group).and_then(|m| std::str::from_utf8(m.as_bytes()).ok()?.parse::<u64>().ok())
            };
            let found = HUNK.as_ref().and_then(|h| h.captures(raw));
            let starts = found.and_then(|f| Some((number(&f, 1)?, number(&f, 3)?)));
            let Some((old_start, new_start)) = starts else {
                return Err(GitError::coded("unrecognized diff hunk", "invalid_diff", 400));
            };
            parsed.hunks.push(Hunk { old_start, new_start, lines: Vec::new() });
            continue;
        }
        let Some(current) = parsed.hunks.last_mut() else {
            let flags = &mut parsed.flags;
            if raw.starts_with(b"Binary files ") || raw.starts_with(b"GIT binary patch") {
                flags.binary = true;
            } else if raw.starts_with(b"old mode ") || raw.starts_with(b"new mode ") {
                flags.mode_change = true;
            } else if raw.starts_with(b"new file mode ") {
                flags.new_file = true;
                flags.new_mode = Some(last_word(raw));
            } else if raw == b"--- /dev/null" {
                flags.new_file = true;
            } else if raw.starts_with(b"deleted file mode ") {
                flags.deleted_file = true;
                flags.deleted_mode = Some(last_word(raw));
            } else if raw == b"+++ /dev/null" {
                flags.deleted_file = true;
            } else if raw.starts_with(b"index ") {
                let mode = last_word(raw);
                if mode.len() == 6 && mode.iter().all(|b| (b'0'..=b'7').contains(b)) {
                    flags.mode = Some(mode);
                }
            }
            continue;
        };
        if raw.starts_with(b"\\ No newline at end of file") {
            if let Some(last) = current.lines.last_mut() {
                last.newline = false;
            }
            continue;
        }
        let kind = match raw.first() {
            Some(b' ') => Kind::Context,
            Some(b'+') => Kind::Plus,
            Some(b'-') => Kind::Minus,
            None => continue,
            Some(_) => return Err(GitError::coded("unrecognized diff line", "invalid_diff", 400)),
        };
        current.lines.push(Line { kind, text: &raw[1..], newline: true, index });
        if kind != Kind::Context {
            parsed.changed.insert(index);
        }
    }
    Ok(parsed)
}

/// The `(source, target)` sides of one hunk with only `selected` applied. `own` is the kind the source holds
/// besides context: `Minus` from the old side (stage), `Plus` from the new side.
fn sides<'a>(hunk: &Hunk<'a>, selected: &HashSet<usize>, own: Kind) -> (Vec<Line<'a>>, Vec<Line<'a>>) {
    let mut source = Vec::new();
    let mut tokens = Vec::new();
    let mut insertions: HashMap<usize, Vec<Line>> = HashMap::new();
    for line in &hunk.lines {
        if line.kind == Kind::Context || line.kind == own {
            source.push(*line);
            tokens.push((*line, line.kind == Kind::Context || !selected.contains(&line.index)));
        } else if selected.contains(&line.index) {
            insertions.entry(tokens.len()).or_default().push(*line);
        }
    }
    let mut target = Vec::new();
    for position in 0..=tokens.len() {
        target.extend(insertions.get(&position).into_iter().flatten().copied());
        if let Some((line, true)) = tokens.get(position) {
            target.push(*line);
        }
    }
    let last = target.len().saturating_sub(1);
    for line in &mut target[..last] {
        line.newline = true;
    }
    (source, target)
}

fn quote(prefix: &str, path: &str) -> String {
    let mut out = String::from("\"");
    for byte in prefix.bytes().chain(path.bytes()) {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            32..127 => out.push(byte as char),
            _ => out.push_str(&format!("\\{byte:03o}")),
        }
    }
    out.push('"');
    out
}

fn emit(out: &mut Vec<u8>, lines: &[Line], prefix: u8) {
    for line in lines {
        out.push(prefix);
        out.extend_from_slice(line.text);
        out.push(b'\n');
        if !line.newline {
            out.extend_from_slice(b"\\ No newline at end of file\n");
        }
    }
}

fn build(text: &[u8], path: &str, op: &str, requested: &[Value]) -> Result<Vec<u8>> {
    let invalid = |message: String| GitError::coded(message, "invalid_lines", 400);
    let Parsed { hunks, flags, changed } = parse(text)?;
    if flags.binary {
        return Err(GitError::coded("binary files cannot be partially patched", "binary", 400));
    }
    if flags.mode_change {
        return Err(GitError::coded("mode changes cannot be partially patched", "mode_change", 400));
    }
    let mut selected = HashSet::new();
    for value in requested {
        let integer = value.as_number().filter(|n| !n.to_string().contains(['.', 'e', 'E']));
        let Some(number) = integer else { return Err(invalid("lines must be integers".into())) };
        match number.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| changed.contains(n)) {
            Some(line) => selected.insert(line),
            None => return Err(invalid(format!("line {number} is not a + or - line in the diff"))),
        };
    }
    if selected.is_empty() {
        return Err(invalid("at least one + or - line is required".into()));
    }
    let from_old = op == "stage";
    let source_absent = if from_old { flags.new_file } else { flags.deleted_file };
    let result_absent_flag = if from_old { flags.deleted_file } else { flags.new_file };
    let built: Vec<_> = hunks
        .iter()
        .filter(|hunk| hunk.lines.iter().any(|l| l.kind != Kind::Context && selected.contains(&l.index)))
        .map(|hunk| {
            let (source, target) = sides(hunk, &selected, if from_old { Kind::Minus } else { Kind::Plus });
            (if from_old { hunk.old_start } else { hunk.new_start }, source, target)
        })
        .collect();
    if built.is_empty() {
        return Err(invalid("no selected line is in a hunk".into()));
    }
    let result_absent = result_absent_flag && built.iter().all(|(_, _, target)| target.is_empty());
    let (a, b) = (quote("a/", path), quote("b/", path));
    let old_label = if source_absent { "/dev/null" } else { &a };
    let new_label = if result_absent { "/dev/null" } else { &b };
    let mut out = format!("diff --git {a} {b}\n").into_bytes();
    let header = |out: &mut Vec<u8>, what: &str, mode: Option<&[u8]>| {
        out.extend_from_slice(format!("{what} file mode ").as_bytes());
        out.extend_from_slice(mode.or(flags.mode).unwrap_or(b"100644"));
        out.push(b'\n');
    };
    if source_absent {
        header(&mut out, "new", flags.new_mode.or(flags.deleted_mode));
    } else if result_absent {
        header(&mut out, "deleted", flags.deleted_mode.or(flags.new_mode));
    }
    out.extend_from_slice(format!("--- {old_label}\n+++ {new_label}\n").as_bytes());
    let mut delta: i64 = 0;
    for (start, source, target) in built {
        let (old_count, new_count) = (source.len() as i64, target.len() as i64);
        let start = start as i64;
        let (old_start, new_start) = if source_absent {
            (0, i64::from(new_count > 0))
        } else if new_count == 0 {
            (start, (start + delta - 1).max(0))
        } else {
            (start, if start == 0 { 1 } else { start + delta })
        };
        out.extend_from_slice(format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n").as_bytes());
        emit(&mut out, &source, b'-');
        emit(&mut out, &target, b'+');
        delta += new_count - old_count;
    }
    Ok(out)
}

/// Stage, unstage or discard selected `+` and `-` lines of one file's diff.
pub async fn patch(project: &Path, target: &Path, body: &Value) -> Result<Value> {
    let root = git_ops::registered(project, target).await?;
    let name = git_ops::changed_path(&body["path"])?;
    let fail = |message: &str| Err(GitError::new(message));
    let area = body["area"].as_str().unwrap_or("");
    let op = body["op"].as_str().unwrap_or("");
    if !matches!(area, "unstaged" | "staged") {
        return fail("area must be unstaged or staged");
    }
    if !matches!(op, "stage" | "unstage" | "discard") {
        return fail("op must be stage, unstage or discard");
    }
    if op == "stage" && area != "unstaged" {
        return fail("stage requires area unstaged");
    }
    if op == "unstage" && area != "staged" {
        return fail("unstage requires area staged");
    }
    if op == "discard" && area != "unstaged" {
        return fail("discard requires area unstaged");
    }
    let Some(diff_id) = body["diff_id"].as_str().filter(|d| !d.is_empty()) else {
        return fail("diff_id is required");
    };
    let Some(lines) = body["lines"].as_array().filter(|l| !l.is_empty() && l.len() <= 10000) else {
        return fail("lines must contain 1 to 10000 diff line numbers");
    };
    git_ops::ensure_normal(&root).await?;
    let (text, _, current) = git_ops::read_diff_section(&root, name, area == "staged", None).await?;
    if current != diff_id {
        return Err(GitError::coded("diff changed; refresh it before patching", "stale_diff", 409));
    }
    let bytes = build(&text, name, op, lines)?;
    let cached: &[&str] = if op == "discard" { &[] } else { &["--cached"] };
    let base = ["--unidiff-zero", "--whitespace=nowarn"];
    let check = [&["apply", "--check"][..], cached, &base].concat();
    git_ops::run_action(&root, "patch", &check, GIT_TIMEOUT, Some(&bytes))
        .await
        .map_err(|e| GitError::coded(format!("patch check failed: {e}"), "patch_check_failed", 400))?;
    let apply = [&["apply"][..], cached, &base].concat();
    let output = git_ops::run_action(&root, "patch", &apply, GIT_TIMEOUT, Some(&bytes))
        .await
        .map_err(|e| GitError::coded(format!("patch apply failed: {e}"), "patch_failed", 400))?;
    Ok(json!({"output": output, "status": git_ops::status(project, &root).await?}))
}
