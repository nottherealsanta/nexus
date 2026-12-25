//! Read-only Git history, commit detail, blame and stash listing (`git_history.py`).

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::error::GitError;
use crate::proc::{self, Limits, ProcError};
use crate::worktrees::{git, git_ok};
use crate::{files, git_ops, sys};

pub const BLAME_LIMIT: usize = 2 * 1024 * 1024;
pub const FILES_LIMIT: usize = 5000;
const LOG_FIELDS: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D";
const COMMIT_FIELDS: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1f%b";
const NO_LOCKS: &str = "--no-optional-locks";
const LITERAL: &str = "--literal-pathspecs";

type Result<T> = std::result::Result<T, GitError>;

/// Python's `int(value)` with bounds.
fn param(value: Option<&Value>, default: i64, name: &str, minimum: i64, maximum: i64) -> Result<i64> {
    let integer = || GitError::new(format!("{name} must be an integer"));
    let parsed = match value {
        None | Some(Value::Null) => return Ok(default),
        Some(Value::String(s)) if s.is_empty() => return Ok(default),
        Some(Value::String(s)) => {
            nx_base::compat::py_strip(s).replace('_', "").parse::<i64>().map_err(|_| integer())?
        }
        Some(Value::Number(n)) => {
            n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)).ok_or_else(integer)?
        }
        _ => return Err(integer()),
    };
    if parsed < minimum || parsed > maximum {
        return Err(GitError::new(format!("{name} must be between {minimum} and {maximum}")));
    }
    Ok(parsed)
}

fn log_record(fields: &[&str]) -> Option<Value> {
    let [sha, parents, author, email, timestamp, subject, decoration] = fields else { return None };
    let refs: Vec<&str> = decoration.split(',').map(nx_base::compat::py_strip).filter(|r| !r.is_empty()).collect();
    Some(json!({
        "sha": sha,
        "parents": parents.split_whitespace().collect::<Vec<_>>(),
        "author": author,
        "email": email,
        "time": timestamp.parse::<i64>().ok()?,
        "subject": subject,
        "refs": refs,
    }))
}

/// A page of commits, optionally following renames below one literal path.
pub async fn log(
    project: &Path,
    target: &Path,
    path: Option<&str>,
    reference: &str,
    skip: Option<&Value>,
    limit: Option<&Value>,
) -> Result<Value> {
    let root = git_ops::registered(project, target).await?;
    let name = match path.filter(|p| !p.is_empty()) {
        Some(p) => {
            git_ops::repo_path(&Value::from(p))?;
            Some(p)
        }
        None => None,
    };
    let skip = param(skip, 0, "skip", 0, 1_000_000)?;
    let limit = param(limit, 100, "limit", 1, 500)? as usize;
    let reference = if reference.is_empty() { "HEAD" } else { reference };
    let sha = match git_ops::resolve_ref(&root, &Value::from(reference)).await {
        Ok(sha) => sha,
        Err(_) if reference == "HEAD" => return Ok(json!({"commits": [], "more": false})),
        Err(error) => return Err(error),
    };
    let (skip, count) = (format!("--skip={skip}"), format!("--max-count={}", limit + 1));
    let mut args = vec![NO_LOCKS, LITERAL, "log", "-z", LOG_FIELDS, &skip, &count];
    if name.is_some() {
        args.push("--follow");
    }
    args.push(&sha);
    if let Some(name) = name {
        args.extend(["--", name]);
    }
    let raw = git(&args, &root).await?;
    let mut commits: Vec<Value> = raw
        .split('\0')
        .filter(|r| !r.is_empty())
        .filter_map(|r| log_record(&r.split('\x1f').collect::<Vec<_>>()))
        .collect();
    let more = commits.len() > limit;
    commits.truncate(limit);
    Ok(json!({"commits": commits, "more": more}))
}

async fn commit_sha(root: &Path, value: &Value) -> Result<String> {
    let spec = format!("{}^{{commit}}", git_ops::hex_sha(value)?);
    let (ok, resolved) = git_ok(&[NO_LOCKS, "rev-parse", "--verify", "--end-of-options", &spec], root).await?;
    match resolved.lines().next().filter(|_| ok) {
        Some(sha) => Ok(sha.to_string()),
        None => Err(GitError::new(format!("unknown commit: {}", value.as_str().unwrap_or("")))),
    }
}

/// The first parent, or the empty tree for a root commit.
async fn base(root: &Path, full: &str) -> Result<String> {
    let raw = git(&[NO_LOCKS, "rev-list", "--parents", "-n", "1", full], root).await?;
    if let Some(parent) = raw.split_whitespace().nth(1) {
        return Ok(parent.to_string());
    }
    let tree = git(&[NO_LOCKS, "hash-object", "-t", "tree", "/dev/null"], root).await?;
    Ok(nx_base::compat::py_strip(&tree).to_string())
}

/// Commit metadata and changed files, merges against their first parent.
pub async fn commit(project: &Path, target: &Path, sha: &Value) -> Result<Value> {
    let root = git_ops::registered(project, target).await?;
    let full = commit_sha(&root, sha).await?;
    let raw = git(&[NO_LOCKS, "show", "-s", "-z", COMMIT_FIELDS, &full], &root).await?;
    let fields: Vec<&str> = raw.trim_end_matches('\0').splitn(8, '\x1f').collect();
    let unknown = || GitError::new(format!("unknown commit: {}", sha.as_str().unwrap_or("")));
    let mut info = fields.get(..7).and_then(log_record).ok_or_else(unknown)?;
    info["body"] = fields.get(7).map_or("", |b| b.trim_matches('\n')).into();
    let base = base(&root, &full).await?;
    let raw = git(
        &[NO_LOCKS, "diff", "--name-status", "-z", "-M", "--no-ext-diff", "--no-textconv", &base, &full],
        &root,
    )
    .await?;
    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut statuses: Vec<(&str, Option<&str>, &str)> = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let status = tokens[at];
        at += 1;
        if status.is_empty() {
            continue;
        }
        if status.starts_with(['R', 'C']) {
            let (Some(old), Some(path)) = (tokens.get(at), tokens.get(at + 1)) else { break };
            at += 2;
            statuses.push((path, Some(old), status));
        } else {
            let Some(path) = tokens.get(at) else { break };
            at += 1;
            statuses.push((path, None, status));
        }
    }
    let raw = git(
        &[NO_LOCKS, "diff", "--numstat", "-z", "-M", "--no-ext-diff", "--no-textconv", &base, &full],
        &root,
    )
    .await?;
    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut stats: HashMap<(Option<&str>, &str), (u64, u64)> = HashMap::new();
    let mut at = 0;
    while at < tokens.len() {
        let entry = tokens[at];
        at += 1;
        let parts: Vec<&str> = entry.splitn(3, '\t').collect();
        let [added, removed, mut path] = parts[..] else { continue };
        let mut old = None;
        if path.is_empty() {
            let (Some(from), Some(to)) = (tokens.get(at), tokens.get(at + 1)) else { break };
            (old, path) = (Some(*from), *to);
            at += 2;
        }
        stats.insert((old, path), (added.parse().unwrap_or(0), removed.parse().unwrap_or(0)));
    }
    let clipped = statuses.len() > FILES_LIMIT;
    let files: Vec<Value> = statuses
        .into_iter()
        .take(FILES_LIMIT)
        .map(|(path, old, status)| {
            let (added, removed) = stats.get(&(old, path)).copied().unwrap_or_default();
            json!({"path": path, "old_path": old, "status": status, "added": added, "removed": removed})
        })
        .collect();
    Ok(json!({"commit": info, "files": files, "clipped": clipped}))
}

/// One file's patch in a commit (first parent for merges, empty tree for roots).
pub async fn commit_diff(project: &Path, target: &Path, sha: &Value, path: &Value) -> Result<Value> {
    let root = git_ops::registered(project, target).await?;
    let full = commit_sha(&root, sha).await?;
    let name = git_ops::repo_path(path)?;
    let base = base(&root, &full).await?;
    let args =
        [LITERAL, NO_LOCKS, "diff", "--no-ext-diff", "--no-textconv", "-p", "-M", &base, &full, "--", name];
    let (text, clipped, _) = git_ops::diff_command(&root, &args, Some(git_ops::DIFF_LIMIT)).await?;
    Ok(json!({"path": name, "diff": String::from_utf8_lossy(&text), "clipped": clipped}))
}

async fn blame_text(root: &Path, name: &str) -> Result<(String, bool)> {
    let args = proc::os_args(&[NO_LOCKS, LITERAL, "blame", "--line-porcelain", "--no-textconv", "--", name]);
    let mut out = Vec::new();
    let mut size = 0;
    let done = proc::run(proc::git_command(&args, root), None, Limits::default(), |chunk| {
        out.extend_from_slice(&chunk[..chunk.len().min(BLAME_LIMIT.saturating_sub(size))]);
        size += chunk.len();
        size <= BLAME_LIMIT
    })
    .await
    .map_err(|e| match e {
        ProcError::Spawn(e) => GitError::new(format!("git is not available: {e}")),
        ProcError::Timeout => GitError::new("git blame timed out after 120 s"),
    })?;
    if done.code != 0 && done.code != -libc::SIGKILL {
        let message = String::from_utf8_lossy(&done.stderr);
        let message = nx_base::compat::py_strip(&message);
        let message = if message.is_empty() { "no output" } else { message };
        return Err(GitError::new(format!("git blame failed: {message}")));
    }
    Ok((String::from_utf8_lossy(&out).into_owned(), size > BLAME_LIMIT))
}

fn revision(root: &Path, name: &str) -> Result<String> {
    let fd = files::open_beneath(root, name, false).map_err(|e| GitError::new(e.message()))?;
    let os = |e: std::io::Error| GitError::new(sys::os_message(&e, None));
    let mut file = std::fs::File::from(fd);
    let mut digest = Sha256::new();
    let mut chunk = vec![0; 1024 * 1024];
    loop {
        match file.read(&mut chunk).map_err(os)? {
            0 => break,
            n => digest.update(&chunk[..n]),
        }
    }
    Ok(format!("sha256:{}", sys::hex(&digest.finalize())))
}

fn parse_blame(text: &str) -> (Vec<Value>, Map<String, Value>) {
    static HEADER: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^\^?([0-9a-f]{40,64}) (\d+) (\d+)(?: \d+)?$").ok());
    let lines: Vec<&str> = text.split('\n').collect();
    let mut records: Vec<(u64, Option<&str>)> = Vec::new();
    let mut commits = Map::new();
    let mut at = 0;
    while at < lines.len() {
        let found = HEADER.as_ref().and_then(|h| h.captures(lines[at]));
        at += 1;
        let Some(found) = found else { continue };
        let (Some(sha), Some(line)) = (found.get(1), found.get(3)) else { continue };
        let (sha, line) = (sha.as_str(), line.as_str().parse().unwrap_or(0));
        let (mut author, mut time, mut subject) = ("", "", "");
        while at < lines.len() && !lines[at].starts_with('\t') {
            match lines[at].split_once(' ').unwrap_or((lines[at], "")) {
                ("author", value) => author = value,
                ("author-time", value) => time = value,
                ("summary", value) => subject = value,
                _ => {}
            }
            at += 1;
        }
        if at >= lines.len() {
            break;
        }
        at += 1;
        let key = (!sha.bytes().all(|b| b == b'0')).then_some(sha);
        records.push((line, key));
        if let Some(key) = key
            && !commits.contains_key(key)
        {
            let time = time.parse::<i64>().unwrap_or(0);
            commits.insert(key.to_string(), json!({"author": author, "time": time, "subject": subject}));
        }
    }
    let mut ranges: Vec<(u64, u64, Option<&str>)> = Vec::new();
    for (line, sha) in records {
        match ranges.last_mut() {
            Some((start, count, last)) if *last == sha && *start + *count == line => *count += 1,
            _ => ranges.push((line, 1, sha)),
        }
    }
    let ranges = ranges.into_iter().map(|(start, count, sha)| json!({"start": start, "count": count, "sha": sha}));
    (ranges.collect(), commits)
}

/// Working-tree blame ranges plus commit metadata, tied to the file digest.
pub async fn blame(project: &Path, target: &Path, path: &Value) -> Result<Value> {
    let root = git_ops::registered(project, target).await?;
    let name = git_ops::repo_path(path)?;
    let (owned_root, owned_name) = (root.clone(), name.to_string());
    let revision = tokio::task::spawn_blocking(move || revision(&owned_root, &owned_name))
        .await
        .map_err(|e| GitError::new(e.to_string()))??;
    let (text, clipped) = blame_text(&root, name).await?;
    let (ranges, commits) = parse_blame(&text);
    Ok(json!({"path": name, "revision": revision, "ranges": ranges, "commits": commits, "clipped": clipped}))
}

pub async fn stash(project: &Path, target: &Path) -> Result<Value> {
    let root = git_ops::registered(project, target).await?;
    Ok(json!({"entries": git_ops::stash_entries(&root).await?}))
}
