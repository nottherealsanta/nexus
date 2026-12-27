//! `patch`: a multi-file change in the Codex `apply_patch` format.
//!
//! The format GPT models are trained on: `*** Begin Patch` … `*** End Patch` with `Add File`, `Delete File` and
//! `Update File` (optionally `Move to`) sections and `@@ [anchor]` context hunks. Every operation is checked
//! before any file is written, so a patch applies completely or not at all.

use std::io::Write;
use std::path::PathBuf;

use nx_base::compat::{is_py_space, py_strip};
use nx_types::{MAX_PATCH_CHARS, ToolContext, ToolError, ToolOutput, arguments, resolve};
use serde_json::Value;

use crate::edit::{near_miss, read_text};
use crate::read::file_version;
use crate::{blocking, display, file_lock, io_error, py, suggest};

#[derive(Default)]
struct Hunk {
    anchor: Option<String>,
    old: Vec<String>,
    new: Vec<String>,
    end_of_file: bool,
}

#[derive(PartialEq)]
enum Kind {
    Add,
    Delete,
    Update,
}

struct Op {
    kind: Kind,
    path: String,
    move_to: Option<String>,
    lines: Vec<String>,
    hunks: Vec<Hunk>,
}

impl Op {
    fn new(kind: Kind, path: &str) -> Self {
        Self { kind, path: py_strip(path).to_owned(), move_to: None, lines: Vec::new(), hunks: Vec::new() }
    }
}

/// The `(path, move_to)` of every operation, for callers that track which files a patch touches.
pub fn parse_patch(text: &str) -> Result<Vec<(String, Option<String>)>, ToolError> {
    Ok(parse(text)?.into_iter().map(|op| (op.path, op.move_to)).collect())
}

fn parse(text: &str) -> Result<Vec<Op>, ToolError> {
    if py::len(text) > MAX_PATCH_CHARS {
        return Err(ToolError::new("patch is too large"));
    }
    let normal = text.trim_matches('\n').replace("\r\n", "\n");
    let lines: Vec<&str> = normal.split('\n').collect();
    let framed = lines.len() >= 2
        && py_strip(lines[0]) == "*** Begin Patch"
        && lines.last().is_some_and(|l| py_strip(l) == "*** End Patch");
    if !framed {
        return Err(ToolError::new("patch must start with '*** Begin Patch' and end with '*** End Patch'"));
    }
    let quoted = |line: &str| py::repr_str(py::head(line, 80));
    let mut ops = Vec::new();
    let (mut i, end) = (1, lines.len() - 1);
    while i < end {
        let line = lines[i];
        let op = if let Some(path) = line.strip_prefix("*** Add File: ") {
            let mut op = Op::new(Kind::Add, path);
            i += 1;
            while i < end && !lines[i].starts_with("*** ") {
                let Some(body) = lines[i].strip_prefix('+') else {
                    return Err(ToolError(format!("Add File lines must start with '+': {}", quoted(lines[i]))));
                };
                op.lines.push(body.to_owned());
                i += 1;
            }
            op
        } else if let Some(path) = line.strip_prefix("*** Delete File: ") {
            i += 1;
            Op::new(Kind::Delete, path)
        } else if let Some(path) = line.strip_prefix("*** Update File: ") {
            let mut op = Op::new(Kind::Update, path);
            i += 1;
            if i < end
                && let Some(to) = lines[i].strip_prefix("*** Move to: ")
            {
                op.move_to = Some(py_strip(to).to_owned());
                i += 1;
            }
            while i < end && (!lines[i].starts_with("*** ") || lines[i] == "*** End of File") {
                let current = lines[i];
                if let Some(anchor) = current.strip_prefix("@@") {
                    let anchor = py_strip(anchor);
                    let anchor = (!anchor.is_empty()).then(|| anchor.to_owned());
                    op.hunks.push(Hunk { anchor, ..Hunk::default() });
                } else if current == "*** End of File" {
                    let hunk =
                        op.hunks.last_mut().ok_or_else(|| ToolError::new("'*** End of File' before any hunk"))?;
                    hunk.end_of_file = true;
                } else {
                    if op.hunks.is_empty() {
                        op.hunks.push(Hunk::default()); // the first hunk may omit its @@ header
                    }
                    if let Some(hunk) = op.hunks.last_mut() {
                        let mut chars = current.chars();
                        let prefix = chars.next().unwrap_or(' ');
                        let body = chars.as_str().to_owned();
                        match prefix {
                            ' ' => {
                                hunk.old.push(body.clone());
                                hunk.new.push(body);
                            }
                            '-' => hunk.old.push(body),
                            '+' => hunk.new.push(body),
                            _ => {
                                return Err(ToolError(format!(
                                    "hunk lines must start with ' ', '-' or '+': {}",
                                    quoted(current)
                                )));
                            }
                        }
                    }
                }
                i += 1;
            }
            if op.hunks.is_empty() && op.move_to.as_deref().is_none_or(str::is_empty) {
                return Err(ToolError(format!("Update File {} has no hunks", op.path)));
            }
            op
        } else if py_strip(line).is_empty() {
            i += 1;
            continue;
        } else {
            return Err(ToolError(format!("unexpected patch line: {}", quoted(line))));
        };
        ops.push(op);
    }
    if ops.is_empty() {
        return Err(ToolError::new("patch contains no operations"));
    }
    Ok(ops)
}

/// First index >= start where `block` matches, preferring exact over looser whitespace, with the later
/// matches of the chosen tier (up to 50) and whether more exist.
fn find<S: AsRef<str>>(lines: &[&str], block: &[S], start: usize) -> Option<(usize, Vec<usize>, bool)> {
    let tiers: [fn(&str) -> &str; 3] = [|s| s, |s| s.trim_end_matches(is_py_space), py_strip];
    for normalize in tiers {
        let wanted: Vec<&str> = block.iter().map(|b| normalize(b.as_ref())).collect();
        let mut found = Vec::new();
        if lines.len() >= block.len() {
            for index in start..=lines.len() - block.len() {
                if wanted.iter().enumerate().all(|(i, value)| normalize(lines[index + i]) == *value) {
                    found.push(index);
                    if found.len() > 51 {
                        break;
                    }
                }
            }
        }
        if let Some(&first) = found.first() {
            let more = found.len() > 51;
            return Some((first, found.into_iter().skip(1).take(50).collect(), more));
        }
    }
    None
}

fn apply_hunks(path: &str, text: &str, hunks: &[Hunk]) -> Result<(String, Vec<String>), ToolError> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let trailing_newline = text.ends_with('\n');
    if trailing_newline {
        lines.pop();
    }
    let mut cursor = 0;
    let mut notes = Vec::new();
    for (number, hunk) in hunks.iter().enumerate().map(|(i, h)| (i + 1, h)) {
        if let Some(anchor) = &hunk.anchor {
            let Some((at, ..)) = find(&lines, &[anchor], cursor) else {
                return Err(ToolError(format!(
                    "{path}: hunk {number}: anchor {} not found{}",
                    py::repr_str(anchor),
                    near_miss(text, anchor)
                )));
            };
            cursor = at + 1;
        }
        let at = if hunk.old.is_empty() {
            if hunk.end_of_file || hunk.anchor.is_none() { lines.len() } else { cursor }
        } else if hunk.end_of_file {
            let at = lines.len().checked_sub(hunk.old.len());
            match at {
                Some(at) if find(&lines, &hunk.old, at).is_some_and(|f| f.0 == at) => at,
                _ => {
                    return Err(ToolError(format!(
                        "{path}: hunk {number}: context does not match the end of the file{}",
                        near_miss(text, &hunk.old.join("\n"))
                    )));
                }
            }
        } else {
            let Some((at, extra, more)) = find(&lines, &hunk.old, cursor) else {
                return Err(ToolError(format!(
                    "{path}: hunk {number}: context not found:{}",
                    near_miss(text, &hunk.old.join("\n"))
                )));
            };
            if !extra.is_empty() {
                let mut rows = extra.iter().map(|i| (i + 1).to_string()).collect::<Vec<_>>().join(", ");
                if more {
                    rows.push_str(", …");
                }
                notes.push(format!(
                    "{path}: hunk {number} context also matches lines {rows}; applied at line {}",
                    at + 1
                ));
            }
            at
        };
        let at = at.min(lines.len());
        let to = (at + hunk.old.len()).min(lines.len());
        lines.splice(at..to, hunk.new.iter().map(String::as_str));
        cursor = at + hunk.new.len();
    }
    let end = if trailing_newline || lines.is_empty() { "\n" } else { "" };
    Ok((lines.join("\n") + end, notes))
}

/// One file's unified diff, headed for clients to split a multi-file patch: `diff --git`, then `---`/`+++`
/// (`/dev/null` for an added or deleted file).
fn file_diff(old: Option<&str>, new: Option<&str>, old_name: &str, new_name: &str) -> String {
    let mut body = py::unified_diff(
        &old.map(py::splitlines).unwrap_or_default(),
        &new.map(py::splitlines).unwrap_or_default(),
        &old.map_or("/dev/null".into(), |_| format!("a/{old_name}")),
        &new.map_or("/dev/null".into(), |_| format!("b/{new_name}")),
    );
    if body.is_empty() {
        // A pure move keeps no hunks.
        body = vec![format!("--- a/{old_name}"), format!("+++ b/{new_name}")];
    }
    body.insert(0, format!("diff --git a/{old_name} b/{new_name}"));
    body.join("\n")
}

fn apply(ops: &[Op], ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
    let mut writes: Vec<(PathBuf, Option<String>)> = Vec::new(); // None deletes
    let mut created: Vec<(PathBuf, String)> = Vec::new();
    let mut summary = Vec::new();
    let mut diffs = Vec::new(); // per file, for clients and the inspector only; never sent to the model
    let put = |writes: &mut Vec<(PathBuf, Option<String>)>, path: PathBuf, content: Option<String>| match writes
        .iter_mut()
        .find(|w| w.0 == path)
    {
        Some(entry) => entry.1 = content,
        None => writes.push((path, content)),
    };
    for op in ops {
        let path = resolve(ctx, &op.path, false)?;
        let shown = display(ctx, &path, &op.path);
        match op.kind {
            Kind::Add => {
                if path.exists() {
                    return Err(ToolError(format!("Add File {shown}: already exists")));
                }
                let content = op.lines.join("\n") + "\n";
                summary.push(format!("added {shown} ({} lines)", op.lines.len()));
                diffs.push(file_diff(None, Some(&content), &shown, &shown));
                created.push((path.clone(), shown));
                put(&mut writes, path, Some(content));
            }
            Kind::Delete => {
                if !path.is_file() {
                    return Err(ToolError(format!("Delete File {shown}: does not exist")));
                }
                summary.push(format!("deleted {shown}"));
                diffs.push(file_diff(Some(&read_text(&path)?), None, &shown, &shown));
                put(&mut writes, path, None);
            }
            Kind::Update => {
                if !path.is_file() {
                    return Err(ToolError(format!("Update File {shown}: does not exist")));
                }
                let original = read_text(&path)?;
                let (updated, notes) = apply_hunks(&shown, &original, &op.hunks)?;
                if let Some(to) = op.move_to.as_deref().filter(|t| !t.is_empty()) {
                    let destination = resolve(ctx, to, false)?;
                    let target = display(ctx, &destination, to);
                    if destination.exists() {
                        return Err(ToolError(format!("Move to {target}: already exists")));
                    }
                    summary.push(format!("updated {shown} → {target} ({} hunks)", op.hunks.len()));
                    summary.extend(notes);
                    diffs.push(file_diff(Some(&original), Some(&updated), &shown, &target));
                    created.push((destination.clone(), target));
                    put(&mut writes, path, None);
                    put(&mut writes, destination, Some(updated));
                } else {
                    summary.push(format!("updated {shown} ({} hunks)", op.hunks.len()));
                    summary.extend(notes);
                    diffs.push(file_diff(Some(&original), Some(&updated), &shown, &shown));
                    put(&mut writes, path, Some(updated));
                }
            }
        }
    }
    for (path, shown) in &created {
        if path.exists() {
            // Appeared while the rest of the patch was validated.
            return Err(ToolError(format!(
                "Add File {shown}: destination appeared while the patch was being validated"
            )));
        }
    }
    for (path, content) in &writes {
        let Some(content) = content else {
            std::fs::remove_file(path).map_err(io_error(path))?;
            continue;
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io_error(parent))?;
        }
        if created.iter().any(|c| c.0 == *path) {
            let mut file =
                std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(io_error(path))?;
            file.write_all(content.as_bytes()).map_err(io_error(path))?;
        } else {
            std::fs::write(path, content).map_err(io_error(path))?;
        }
    }
    for (path, content) in &writes {
        if let Some(content) = content {
            summary.push(format!("{}: version now {}", path.display(), file_version(content.as_bytes())));
        }
    }
    Ok(ToolOutput { text: summary.join("\n"), diff: Some(diffs.join("\n")), ..ToolOutput::default() })
}

pub async fn run(args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
    let args = arguments(&args, "patch", &[("input", "patch")])?;
    let Some(text) = args.get("patch").and_then(Value::as_str) else {
        return Err(ToolError::new("patch must be a string"));
    };
    let ops = parse(text)?;
    // Checked again under the lock; this check can name likely paths.
    for op in ops.iter().filter(|op| op.kind != Kind::Add) {
        let path = resolve(&ctx, &op.path, false)?;
        if !path.is_file() {
            let shown = display(&ctx, &path, &op.path);
            let verb = if op.kind == Kind::Delete { "Delete" } else { "Update" };
            let hint = suggest::did_you_mean(&ctx, &path, Some(false)).await;
            return Err(ToolError(format!("{verb} File {shown}: does not exist{hint}")));
        }
    }
    let guard = file_lock(&ctx).await;
    blocking(move || {
        let _guard = guard;
        apply(&ops, &ctx)
    })
    .await
}
