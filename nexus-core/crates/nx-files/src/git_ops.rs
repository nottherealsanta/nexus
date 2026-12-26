//! Git worktree reads and index mutations for the desktop control plane (`git_ops.py`).
//!
//! Callers serialize mutations with the daemon's worktree lock. Every operation revalidates the target against
//! Git's registered worktrees while holding it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::error::GitError;
use crate::proc::{self, Limits};
use crate::worktrees::{self, GIT_TIMEOUT, git, git_ok};
use crate::{files, sys};

pub const FILE_LIMIT: u64 = 1024 * 1024;
pub const DIFF_LIMIT: usize = 1024 * 1024;
const OUTPUT_LIMIT: usize = 64 * 1024;
const GIT_LOG_LIMIT: usize = 100;
const UNMERGED: [&str; 7] = ["DD", "AU", "UD", "UA", "DU", "AA", "UU"];
const NO_LOCKS: &str = "--no-optional-locks";
const LITERAL: &str = "--literal-pathspecs";

type Result<T> = std::result::Result<T, GitError>;

fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(GitError::new(message))
}

static GIT_LOG: LazyLock<Mutex<HashMap<PathBuf, VecDeque<Value>>>> = LazyLock::new(Mutex::default);

fn redact(text: &str) -> String {
    static CREDENTIALS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"([A-Za-z][A-Za-z0-9+.-]*://)[^/\s@]+@").ok());
    match CREDENTIALS.as_ref() {
        Some(pattern) => pattern.replace_all(text, "$1").into_owned(),
        None => text.to_string(),
    }
}

/// `shlex.join`.
fn shell_join(args: &[&str]) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c);
    let quote = |arg: &&str| {
        if arg.is_empty() {
            "''".to_string()
        } else if arg.chars().all(safe) {
            arg.to_string()
        } else {
            format!("'{}'", arg.replace('\'', "'\"'\"'"))
        }
    };
    args.iter().map(quote).collect::<Vec<_>>().join(" ")
}

#[allow(clippy::too_many_arguments)]
fn record(
    root: &Path,
    action: &str,
    args: &[&str],
    exit: i32,
    stdout: &str,
    stderr: &str,
    mut clipped: bool,
    started: Instant,
) {
    let mut output = stdout.to_string();
    if !stderr.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(stderr);
    }
    let mut output = redact(&output);
    if output.len() > OUTPUT_LIMIT {
        output = String::from_utf8_lossy(&output.as_bytes()[..OUTPUT_LIMIT]).into_owned();
        clipped = true;
    }
    let duration = started.elapsed().as_secs_f64() * 1000.0;
    let entry = json!({
        "time": nx_base::time::now(),
        "action": action,
        "command": redact(&format!("git {}", shell_join(args))),
        "exit": exit,
        "duration_ms": (duration * 1000.0).round() / 1000.0,
        "output": output,
        "clipped": clipped,
    });
    let mut log = GIT_LOG.lock().unwrap_or_else(|e| e.into_inner());
    let entries = log.entry(sys::realpath(root)).or_default();
    entries.push_back(entry);
    while entries.len() > GIT_LOG_LIMIT {
        entries.pop_front();
    }
}

pub(crate) async fn run_action(
    root: &Path,
    action: &str,
    args: &[&str],
    timeout: Duration,
    input: Option<&[u8]>,
) -> Result<String> {
    let started = Instant::now();
    let out = match worktrees::run_git(&proc::os_args(args), root, timeout, input).await {
        Ok(out) => out,
        Err(error) => {
            record(root, action, args, -1, "", &error.message, false, started);
            return Err(error);
        }
    };
    let clipped = out.clipped_out || out.clipped_err;
    record(root, action, args, out.code, &out.stdout, &out.stderr, clipped, started);
    if out.code != 0 {
        let name = args.iter().find(|a| !a.starts_with('-')).or(args.first()).copied().unwrap_or("git");
        let mut message = nx_base::compat::py_strip(&out.stderr);
        if message.is_empty() {
            message = nx_base::compat::py_strip(&out.stdout);
        }
        if message.is_empty() {
            message = "no output";
        }
        if clipped {
            message = "output exceeded the capture limit";
        }
        return fail(format!("git {name} failed: {message}"));
    }
    Ok(out.stdout)
}

fn expanded(path: &Path) -> PathBuf {
    sys::realpath(path.to_str().map_or_else(|| path.to_path_buf(), nx_base::paths::expand_user))
}

/// Resolve a registered non-bare checkout belonging to the project's repository.
pub async fn registered(project: &Path, target: &Path) -> Result<PathBuf> {
    let entries = worktrees::raw_entries(project).await?;
    let candidate = expanded(target);
    // Git's list is read lossily, so a replaced name could match a literal sibling of the registered checkout.
    if sys::replaced(target) || sys::replaced(&candidate) {
        return fail(sys::REPLACED);
    }
    let found = entries.iter().any(|e| sys::realpath(worktrees::entry_path(e)) == candidate && !e.contains_key("bare"));
    if found && candidate.is_dir() {
        return Ok(candidate);
    }
    fail("worktree is not a registered checkout of this project")
}

/// Resolve a project subdirectory to its registered enclosing checkout.
pub async fn default_worktree(project: &Path) -> Result<PathBuf> {
    let directory = sys::realpath(project);
    let entries = worktrees::raw_entries(&directory).await?;
    let mut best: Option<PathBuf> = None;
    for item in entries.iter().filter(|e| !e.contains_key("bare")) {
        let path = sys::realpath(worktrees::entry_path(item));
        if directory.starts_with(&path)
            && best.as_ref().is_none_or(|b| path.components().count() > b.components().count())
        {
            best = Some(path);
        }
    }
    best.ok_or_else(|| GitError::new("project is not inside a registered checkout"))
}

/// A literal path inside the worktree and outside `.git`.
pub(crate) fn repo_path(value: &Value) -> Result<&str> {
    let value = value.as_str().filter(|v| !v.is_empty() && !v.contains('\0') && !v.contains('\\'));
    let Some(value) = value else { return fail("path must be a non-empty relative Git path") };
    if value.starts_with('/') || value.split('/').any(|p| p == ".." || p == ".git") || value == "." {
        return fail("path must be inside the worktree and outside .git");
    }
    Ok(value)
}

/// `repo_path` for a change: a name the client may have seen replaced is refused.
pub(crate) fn changed_path(value: &Value) -> Result<&str> {
    let name = repo_path(value)?;
    if sys::replaced(name) {
        return fail(sys::REPLACED);
    }
    Ok(name)
}

pub(crate) async fn operation(root: &Path) -> Result<Option<&'static str>> {
    let dir = git(&[NO_LOCKS, "rev-parse", "--absolute-git-dir"], root).await?;
    let dir = PathBuf::from(nx_base::compat::py_strip(&dir));
    let has = |name: &str| dir.join(name).exists();
    Ok(if has("rebase-merge") || has("rebase-apply") {
        Some("rebase")
    } else if has("MERGE_HEAD") {
        Some("merge")
    } else if has("CHERRY_PICK_HEAD") {
        Some("cherry-pick")
    } else if has("REVERT_HEAD") {
        Some("revert")
    } else if has("BISECT_LOG") {
        Some("bisect")
    } else {
        None
    })
}

async fn unmerged(root: &Path) -> Result<bool> {
    Ok(!git(&[NO_LOCKS, LITERAL, "diff", "--name-only", "--diff-filter=U", "-z"], root).await?.is_empty())
}

pub(crate) async fn ensure_normal(root: &Path) -> Result<()> {
    match operation(root).await? {
        Some("rebase") => {
            return fail("rebase in progress; finish or abort it in a terminal before changing the index");
        }
        Some(_) => return fail("Git operation in progress; finish or abort it before changing the index"),
        None => {}
    }
    if unmerged(root).await? {
        return fail("unmerged files must be resolved before changing the index");
    }
    Ok(())
}

/// NUL-safe Git status for a registered worktree.
pub async fn status(project: &Path, target: &Path) -> Result<Value> {
    let root = registered(project, target).await?;
    let raw = git(&[NO_LOCKS, "status", "--porcelain=v1", "-z", "--branch", "--untracked-files=all"], &root).await?;
    let mut records = raw.split('\0');
    let header = records.next().unwrap_or("");
    let mut changes = Vec::new();
    let mut conflicts = Vec::new();
    while let Some(entry) = records.next() {
        if entry.chars().count() < 4 {
            continue;
        }
        let code: String = entry.chars().take(2).collect();
        let path: String = entry.chars().skip(3).collect();
        let old = if code.contains('R') || code.contains('C') { records.next() } else { None };
        let mut chars = code.chars();
        let (index, worktree) = (chars.next(), chars.next());
        changes.push(json!({"path": path, "status": code, "old_path": old,
                            "staged": !matches!(index, Some(' ' | '?')), "unstaged": worktree != Some(' ')}));
        if UNMERGED.contains(&code.as_str()) {
            conflicts.push(json!({"path": path, "code": code}));
        }
    }
    let mut stats: [HashMap<String, [u64; 2]>; 2] = Default::default();
    let unstaged: &[&str] = &[NO_LOCKS, "diff", "--no-ext-diff", "--no-textconv", "--numstat", "-z"];
    let staged: &[&str] = &[NO_LOCKS, "diff", "--cached", "--no-ext-diff", "--no-textconv", "--numstat", "-z"];
    for (slot, args) in [unstaged, staged].into_iter().enumerate() {
        let output = git(args, &root).await?;
        for (added, removed, path) in files::numstat(&output) {
            let total = stats[slot].entry(path.to_string()).or_default();
            total[0] += added.parse::<u64>().unwrap_or(0);
            total[1] += removed.parse::<u64>().unwrap_or(0);
        }
    }
    for change in &mut changes {
        let path = change["path"].as_str().unwrap_or("").to_string();
        let unstaged = stats[0].get(&path).copied().unwrap_or_default();
        let staged = stats[1].get(&path).copied().unwrap_or_default();
        change["staged_added"] = staged[0].into();
        change["staged_removed"] = staged[1].into();
        change["unstaged_added"] = unstaged[0].into();
        change["unstaged_removed"] = unstaged[1].into();
        change["added"] = (staged[0] + unstaged[0]).into();
        change["removed"] = (staged[1] + unstaged[1]).into();
    }
    let refs = git(
        &[
            NO_LOCKS,
            "for-each-ref",
            "--format=%(refname)%00%(upstream:short)%00%(upstream)%00%(HEAD)",
            "refs/heads",
            "refs/remotes",
        ],
        &root,
    )
    .await?;
    let mut branches = Vec::new();
    let mut current_upstream = None;
    let mut current_branch: Option<(String, Option<String>)> = None;
    for line in refs.split('\n') {
        let parts: Vec<&str> = line.split('\0').collect();
        let [refname, upstream, upstream_full, current] = parts[..] else { continue };
        if refname.ends_with("/HEAD") {
            continue;
        }
        let local = refname.starts_with("refs/heads/");
        let prefix = if local { "refs/heads/" } else { "refs/remotes/" };
        let name = refname.strip_prefix(prefix).unwrap_or(refname);
        let upstream = (!upstream.is_empty()).then_some(upstream);
        let current = current == "*";
        branches.push(json!({"name": name, "local": local, "current": current, "upstream": upstream}));
        if current {
            if current_branch.is_none() {
                current_branch = Some((name.to_string(), upstream.map(str::to_string)));
            }
            if local {
                current_upstream = (!upstream_full.is_empty()).then(|| upstream_full.to_string());
            }
        }
    }
    let remotes = git(&[NO_LOCKS, "remote"], &root).await?;
    let remotes: Vec<&str> = remotes.lines().collect();
    let proposal = match (&current_branch, &remotes[..]) {
        (Some((name, None)), [remote]) => json!({"remote": remote, "branch": name}),
        _ => Value::Null,
    };
    let (ok, branch) = git_ok(&[NO_LOCKS, "symbolic-ref", "--quiet", "--short", "HEAD"], &root).await?;
    let branch = (ok && !branch.is_empty()).then_some(branch);
    let (ok, sha) =
        git_ok(&[NO_LOCKS, "rev-parse", "--verify", "--quiet", "--end-of-options", "HEAD^{commit}"], &root).await?;
    let sha = if ok { sha.lines().next().map(str::to_string) } else { None };
    let head = json!({"branch": branch, "sha": sha, "detached": branch.is_none()});
    let upstream = current_branch.and_then(|(_, upstream)| upstream);
    let (mut ahead, mut behind) = (None, None);
    if let Some(current) = current_upstream {
        let range = format!("HEAD...{current}");
        let (ok, counts) =
            git_ok(&[NO_LOCKS, "rev-list", "--left-right", "--count", "--end-of-options", &range], &root).await?;
        if ok {
            let fields: Vec<Option<u64>> = counts.split_whitespace().map(|f| f.parse().ok()).collect();
            if let [Some(a), Some(b)] = fields[..] {
                (ahead, behind) = (Some(a), Some(b));
            }
        }
    }
    let operation = operation(&root).await?;
    let stash = git(&[NO_LOCKS, "stash", "list", "--format=%H"], &root).await?;
    let omitted = |len: usize| len.saturating_sub(10000);
    let (changes_omitted, branches_omitted) = (omitted(changes.len()), omitted(branches.len()));
    changes.truncate(10000);
    branches.truncate(10000);
    Ok(json!({"worktree": root.to_string_lossy(), "branch": header.strip_prefix("## ").unwrap_or(header),
              "changes": changes, "changes_omitted": changes_omitted, "branches": branches,
              "branches_omitted": branches_omitted, "push_upstream": proposal,
              "head": head, "upstream": upstream, "ahead": ahead, "behind": behind,
              "operation": operation, "conflicts": conflicts, "stash_count": stash.lines().count()}))
}

fn repo_paths<'a>(paths: &'a Value, usage: &str) -> Result<Vec<&'a str>> {
    match paths.as_array() {
        Some(list) if !list.is_empty() && list.len() <= 1000 => list.iter().map(changed_path).collect(),
        _ => fail(usage),
    }
}

/// Stage or unstage explicit literal paths. The caller holds the worktree lock.
pub async fn index(project: &Path, target: &Path, action: &str, paths: &Value) -> Result<Value> {
    let root = registered(project, target).await?;
    let usage = "stage or unstage requires 1 to 1000 paths";
    if action != "stage" && action != "unstage" {
        return fail(usage);
    }
    let names = repo_paths(paths, usage)?;
    ensure_normal(&root).await?;
    // Literal pathspecs prevent names containing wildcard or magic syntax expanding.
    let head: &[&str] = if action == "stage" { &[LITERAL, "add", "--"] } else { &[LITERAL, "reset", "-q", "--"] };
    run_action(&root, action, &[head, &names].concat(), GIT_TIMEOUT, None).await?;
    status(project, &root).await
}

async fn push_args(project: &Path, root: &Path, value: &str) -> Result<Vec<String>> {
    let current = status(project, root).await?;
    if let Some(remote) = current["push_upstream"]["remote"].as_str() {
        if value != remote {
            return fail("push requires explicit confirmation of the proposed upstream remote");
        }
        return Ok(["push", "--set-upstream", remote, "HEAD"].map(String::from).to_vec());
    }
    if !value.is_empty() {
        return fail("upstream proposal is no longer available");
    }
    let configured = current["branches"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|r| r["current"] == true && r["upstream"].is_string()));
    if !configured {
        return fail("no unambiguous upstream is configured or can be proposed");
    }
    Ok(vec!["push".into()])
}

fn branch_name(value: &str) -> Result<&str> {
    if value.is_empty() || value.starts_with('-') || value.contains('\n') || value.contains("@{") {
        return fail("a branch name is required");
    }
    if sys::replaced(value) {
        return fail(sys::REPLACED);
    }
    Ok(value)
}

/// A ref that is HEAD, :index, a branch, tag or commit: never an option or rev-path magic.
fn checked_ref(value: &Value) -> Result<&str> {
    let message = "ref must be HEAD, :index, a branch, tag or commit";
    let Some(value) = value.as_str().filter(|v| !v.is_empty() && v.chars().count() <= 256) else {
        return fail(message);
    };
    let odd = |c: char| nx_base::compat::is_py_space(c) || (c as u32) < 32;
    if value != ":index" && (value.starts_with(['-', ':']) || value.chars().any(odd)) {
        return fail(message);
    }
    Ok(value)
}

async fn verify_commit(root: &Path, reference: &str) -> Result<Option<String>> {
    let spec = format!("{reference}^{{commit}}");
    let (ok, resolved) = git_ok(&[NO_LOCKS, "rev-parse", "--verify", "--end-of-options", &spec], root).await?;
    Ok(if ok { resolved.lines().next().map(str::to_string) } else { None })
}

pub(crate) async fn resolve_ref(root: &Path, value: &Value) -> Result<String> {
    let reference = checked_ref(value)?;
    if reference == ":index" {
        return fail("ref must be HEAD, a branch, tag or commit");
    }
    match verify_commit(root, reference).await? {
        Some(sha) => Ok(sha),
        None => fail(format!("unknown ref: {reference}")),
    }
}

pub(crate) fn hex_sha(value: &Value) -> Result<String> {
    match value.as_str() {
        Some(v) if (7..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Ok(v.to_ascii_lowercase())
        }
        _ => fail("sha must be a hexadecimal commit id"),
    }
}

pub(crate) async fn stash_entries(root: &Path) -> Result<Vec<Value>> {
    let raw = git(&[NO_LOCKS, "stash", "list", "--format=%H%x1f%ct%x1f%s%x1f%gd"], root).await?;
    let mut entries = Vec::new();
    for line in raw.split(['\n', '\r']) {
        let parts: Vec<&str> = line.split('\x1f').collect();
        let [sha, timestamp, subject, selector] = parts[..] else { continue };
        let Some(number) = selector.strip_prefix("stash@{").and_then(|s| s.strip_suffix('}')) else { continue };
        let (Ok(number), Ok(timestamp)) = (number.parse::<u64>(), timestamp.parse::<i64>()) else { continue };
        let mut branch = None;
        let mut message = subject;
        if let Some(rest) = subject.strip_prefix("WIP on ").or_else(|| subject.strip_prefix("On "))
            && let Some((name, tail)) = rest.split_once(": ")
        {
            (branch, message) = (Some(name), tail);
        }
        entries.push(json!({"index": number, "sha": sha, "message": message, "time": timestamp, "branch": branch}));
    }
    Ok(entries)
}

fn has_markers(data: &[u8]) -> bool {
    static MARKERS: LazyLock<Option<regex::bytes::Regex>> =
        LazyLock::new(|| regex::bytes::Regex::new(r"(?m-u)^(?:<{7}|={7}|>{7})(?: |\r?$)").ok());
    MARKERS.as_ref().is_some_and(|m| m.is_match(data))
}

/// Stage the chosen resolution for one conflicted literal path.
pub async fn resolve(project: &Path, target: &Path, path: &Value, keep: &Value) -> Result<Value> {
    let root = registered(project, target).await?;
    let name = changed_path(path)?;
    let keep = match keep.as_str() {
        Some(keep @ ("working" | "ours" | "theirs" | "delete")) => keep,
        _ => return fail("keep must be working, ours, theirs or delete"),
    };
    let listed = git(&[NO_LOCKS, LITERAL, "ls-files", "-u", "-z", "--", name], &root).await?;
    let mut stages = HashSet::new();
    for entry in listed.split('\0') {
        let (meta, entry_path) = entry.split_once('\t').unwrap_or((entry, ""));
        let fields: Vec<&str> = meta.split_whitespace().collect();
        if entry_path == name
            && let [_, _, stage] = fields[..]
            && let Ok(stage) = stage.parse::<u32>()
        {
            stages.insert(stage);
        }
    }
    if stages.is_empty() {
        return fail("path is not conflicted");
    }
    let act = async |args: &[&str]| run_action(&root, "resolve", args, GIT_TIMEOUT, None).await;
    let output = match keep {
        "working" => {
            if let Ok(fd) = files::open_beneath(&root, name, false) {
                let data = tokio::task::spawn_blocking(move || sys::read_limited(fd, usize::MAX))
                    .await
                    .map_err(|e| GitError::new(e.to_string()))?
                    .map_err(|e| GitError::new(sys::os_message(&e, None)))?;
                if has_markers(&data) {
                    return Err(GitError::coded("conflict markers remain", "markers_left", 409));
                }
            }
            act(&[LITERAL, "add", "-A", "--", name]).await?
        }
        "delete" => act(&[LITERAL, "rm", "-f", "-q", "--", name]).await?,
        _ if stages.contains(&if keep == "ours" { 2 } else { 3 }) => {
            let flag = if keep == "ours" { "--ours" } else { "--theirs" };
            let checked_out = act(&[LITERAL, "checkout", flag, "--", name]).await?;
            checked_out + &act(&[LITERAL, "add", "--", name]).await?
        }
        _ => act(&[LITERAL, "rm", "-f", "-q", "--", name]).await?,
    };
    Ok(json!({"output": output, "status": status(project, &root).await?}))
}

async fn checkout_remote(root: &Path, branch: &Value) -> Result<Vec<String>> {
    let odd = |c: char| nx_base::compat::is_py_space(c) || (c as u32) < 32;
    let Some(branch) =
        branch.as_str().filter(|b| !b.is_empty() && !b.starts_with('-') && !b.chars().any(odd) && !b.contains("@{"))
    else {
        return fail("a remote branch name is required");
    };
    if sys::replaced(branch) {
        return fail(sys::REPLACED);
    }
    let full = format!("refs/remotes/{branch}");
    let (ok, _) = git_ok(&[NO_LOCKS, "show-ref", "--verify", "--quiet", &full], root).await?;
    let mut remote = ok.then(|| branch.to_string());
    if !ok && !branch.contains('/') {
        let listing = git(&[NO_LOCKS, "for-each-ref", "--format=%(refname:short)", "refs/remotes"], root).await?;
        let suffix = format!("/{branch}");
        let matches: Vec<&str> = listing.lines().filter(|n| n.ends_with(&suffix)).collect();
        match matches[..] {
            [only] => remote = Some(only.to_string()),
            [] => {}
            _ => return fail("remote branch name is ambiguous"),
        }
    }
    let Some(remote) = remote else { return fail(format!("unknown remote branch: {branch}")) };
    let local = remote.split_once('/').map_or(remote.as_str(), |(_, local)| local).to_string();
    if local.is_empty() {
        return fail("a remote branch name is required");
    }
    if !git_ok(&[NO_LOCKS, "check-ref-format", "--branch", &local], root).await?.0 {
        return fail("invalid local branch name");
    }
    let head = format!("refs/heads/{local}");
    if git_ok(&[NO_LOCKS, "show-ref", "--verify", "--quiet", &head], root).await?.0 {
        return fail(format!("local branch already exists: {local}"));
    }
    Ok(vec!["switch".into(), "--track".into(), "-c".into(), local, format!("refs/remotes/{remote}")])
}

/// Perform a fixed Git action after caller-held locking and live-session confirmation.
pub async fn action(project: &Path, target: &Path, name: &str, value: &str, fields: &Value) -> Result<Value> {
    const LONG: Duration = Duration::from_secs(300);
    let root = registered(project, target).await?;
    let empty = Map::new();
    let fields = fields.as_object().unwrap_or(&empty);
    let field = |key: &str| fields.get(key).unwrap_or(&Value::Null);
    if value.contains('\0') {
        return fail("invalid Git action value");
    }
    if name == "resolve" {
        return resolve(project, &root, field("path"), field("keep")).await;
    }
    let strings = |args: &[String]| args.iter().map(String::as_str).map(str::to_string).collect::<Vec<_>>();
    let act = async |args: &[&str], timeout: Duration| run_action(&root, name, args, timeout, None).await;
    let owned = async |args: Vec<String>, timeout: Duration| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_action(&root, name, &args, timeout, None).await
    };
    let done = |output: String, status: Value| json!({"output": output, "status": status});
    if name == "commit" {
        let flag = |key: &str| match fields.get(key) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => fail("amend and signoff must be booleans"),
        };
        let (amend, signoff) = (flag("amend")?, flag("signoff")?);
        if let Some(progress @ ("rebase" | "cherry-pick" | "revert" | "bisect")) = operation(&root).await? {
            return fail(format!("{progress} in progress; finish or abort it in a terminal before committing"));
        }
        if unmerged(&root).await? {
            return fail("unmerged files must be resolved before committing");
        }
        let blank = nx_base::compat::py_strip(value).is_empty();
        let mut args = if amend && blank {
            vec!["commit", "--amend", "--no-edit"]
        } else {
            if blank || value.len() > 65536 {
                return fail("commit message must contain 1 to 65536 bytes");
            }
            if amend { vec!["commit", "--amend", "-m", value] } else { vec!["commit", "-m", value] }
        };
        if signoff {
            args.push("--signoff");
        }
        let output = act(&args, GIT_TIMEOUT).await?;
        return Ok(done(output, status(project, &root).await?));
    }
    ensure_normal(&root).await?;
    let output = match name {
        "fetch" => act(&["fetch"], LONG).await?,
        "pull" => act(&["pull", "--ff-only"], LONG).await?,
        "push" => owned(push_args(project, &root, value).await?, LONG).await?,
        "sync" => {
            let wrap = |step: &str, e: GitError| GitError::new(format!("sync {step} failed: {e}"));
            let pulled = act(&["pull", "--ff-only"], LONG).await.map_err(|e| wrap("pull", e))?;
            let pushed = async { owned(push_args(project, &root, value).await?, LONG).await };
            pulled + &pushed.await.map_err(|e| wrap("push", e))?
        }
        "switch" | "branch_create" | "branch_delete" | "branch_delete_force" | "create" => {
            let branch = branch_name(value)?;
            if !git_ok(&[NO_LOCKS, "check-ref-format", "--branch", branch], &root).await?.0 {
                return fail("a branch name is required");
            }
            match name {
                "switch" => act(&["switch", branch], GIT_TIMEOUT).await?,
                "branch_create" | "create" => match field("from") {
                    Value::Null => act(&["branch", branch], GIT_TIMEOUT).await?,
                    Value::String(base) if base.is_empty() => act(&["branch", branch], GIT_TIMEOUT).await?,
                    base => {
                        let sha = resolve_ref(&root, base).await?;
                        act(&["branch", branch, &sha], GIT_TIMEOUT).await?
                    }
                },
                _ => {
                    let flag = if name == "branch_delete_force" { "-D" } else { "-d" };
                    act(&["branch", flag, branch], GIT_TIMEOUT).await?
                }
            }
        }
        "stage_all" => act(&["add", "-A"], GIT_TIMEOUT).await?,
        "unstage_all" => act(&["reset", "-q"], GIT_TIMEOUT).await?,
        "stash_push" => {
            let include = match fields.get("include_untracked") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return fail("include_untracked must be a boolean"),
            };
            let message = match field("message") {
                Value::Null => "",
                Value::String(m) if !m.contains('\0') && m.len() <= 65536 => m,
                _ => return fail("stash message must be at most 65536 bytes"),
            };
            let mut args = vec!["stash", "push"];
            if include {
                args.push("-u");
            }
            if !message.is_empty() {
                args.extend(["-m", message]);
            }
            act(&args, GIT_TIMEOUT).await?
        }
        "stash_apply" | "stash_pop" | "stash_drop" => {
            let sha = hex_sha(field("sha"))?;
            let entries = stash_entries(&root).await?;
            let Some(entry) = entries.iter().find(|e| e["sha"] == sha.as_str()) else {
                return Err(GitError::coded("stash entry is gone", "stale_stash", 409));
            };
            if name == "stash_apply" {
                act(&["stash", "apply", &sha], GIT_TIMEOUT).await?
            } else {
                let selector = format!("stash@{{{}}}", entry["index"]);
                let verb = if name == "stash_pop" { "pop" } else { "drop" };
                act(&["stash", verb, &selector], GIT_TIMEOUT).await?
            }
        }
        "checkout_remote" => {
            let value = Value::from(value);
            let args = checkout_remote(&root, fields.get("branch").unwrap_or(&value)).await?;
            owned(strings(&args), GIT_TIMEOUT).await?
        }
        _ => return fail("unknown Git action"),
    };
    Ok(done(output, status(project, &root).await?))
}

/// Discard explicit working-tree changes; the caller holds the lock and confirms.
pub async fn discard(project: &Path, target: &Path, paths: &Value) -> Result<Value> {
    let root = registered(project, target).await?;
    let names = repo_paths(paths, "discard requires 1 to 1000 paths")?;
    ensure_normal(&root).await?;
    let current = status(project, &root).await?;
    let changed: HashMap<&str, &Value> = current["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item["path"].as_str()?, item)))
        .collect();
    let mut tracked = Vec::new();
    let mut untracked = Vec::new();
    for name in &names {
        match changed.get(name) {
            Some(item) if item["unstaged"] == true => {
                if item["status"] == "??" {
                    untracked.push(*name);
                } else {
                    tracked.push(*name);
                }
            }
            _ => return fail("discard requires current unstaged or untracked paths"),
        }
    }
    let os = |e: std::io::Error| GitError::new(sys::os_message(&e, None));
    let regular = |parent: &std::os::fd::OwnedFd, leaf: &str| -> Result<()> {
        if !sys::lstat_at(parent, leaf).map_err(os)?.is_file() {
            return fail("only regular untracked files can be discarded");
        }
        Ok(())
    };
    // Validate every untracked path before changing tracked files, and keep parent descriptors open so a
    // parent symlink cannot redirect deletion.
    let mut opened = Vec::new();
    for name in untracked {
        let (folder, leaf) = name.trim_end_matches('/').rsplit_once('/').unwrap_or(("", name));
        let parent = files::open_beneath(&root, folder, true).map_err(|e| GitError::new(e.message()))?;
        regular(&parent, leaf)?;
        opened.push((parent, leaf));
    }
    if !tracked.is_empty() {
        let args = [&[LITERAL, "restore", "--worktree", "--"][..], &tracked].concat();
        run_action(&root, "discard", &args, GIT_TIMEOUT, None).await?;
    }
    for (parent, leaf) in &opened {
        regular(parent, leaf)?;
        sys::unlink_at(parent, leaf, false).map_err(os)?;
    }
    status(project, &root).await
}

/// Stream one git diff: hash every byte, keep at most `limit` bytes.
pub(crate) async fn diff_command(root: &Path, args: &[&str], limit: Option<usize>) -> Result<(Vec<u8>, bool, String)> {
    let mut hasher = Sha256::new();
    let mut kept = Vec::new();
    let mut size = 0usize;
    let limits = Limits::default();
    let done = proc::run(proc::git_command(&proc::os_args(args), root), None, limits, |chunk| {
        hasher.update(chunk);
        let room = limit.map_or(chunk.len(), |l| l.saturating_sub(size).min(chunk.len()));
        kept.extend_from_slice(&chunk[..room]);
        size += chunk.len();
        true
    })
    .await
    .map_err(|e| match e {
        proc::ProcError::Spawn(e) => GitError::new(format!("git is not available: {e}")),
        proc::ProcError::Timeout => GitError::new("git diff timed out after 120 s"),
    })?;
    if done.code != 0 && !(done.code == 1 && args.contains(&"--no-index")) {
        let message = String::from_utf8_lossy(&done.stderr);
        let message = nx_base::compat::py_strip(&message);
        return fail(format!("git diff failed: {}", if message.is_empty() { "no output" } else { message }));
    }
    let clipped = limit.is_some_and(|l| size > l);
    Ok((kept, clipped, format!("sha256:{}", sys::hex(&hasher.finalize()))))
}

/// One diff section for a literal path, with its full-output hash. The bytes are exact, so that a diff turned
/// into a patch keeps a Latin-1 file's bytes.
pub(crate) async fn read_diff_section(
    root: &Path,
    name: &str,
    cached: bool,
    limit: Option<usize>,
) -> Result<(Vec<u8>, bool, String)> {
    let mut args = vec![LITERAL, NO_LOCKS, "diff", "--no-ext-diff", "--no-textconv"];
    if cached {
        args.push("--cached");
    }
    args.extend(["--", name]);
    let mut section = diff_command(root, &args, limit).await?;
    if !cached && section.0.is_empty() {
        let (ok, _) = git_ok(&[NO_LOCKS, LITERAL, "ls-files", "--error-unmatch", "--", name], root).await?;
        if !ok {
            let args =
                [LITERAL, NO_LOCKS, "diff", "--no-index", "--no-ext-diff", "--no-textconv", "--", "/dev/null", name];
            section = diff_command(root, &args, limit).await?;
        }
    }
    Ok(section)
}

/// Bounded staged and unstaged diffs for one literal worktree path.
pub async fn diff(project: &Path, target: &Path, path: &Value) -> Result<Value> {
    let root = registered(project, target).await?;
    let name = repo_path(path)?;
    let (unstaged, unstaged_clipped, unstaged_id) = read_diff_section(&root, name, false, Some(DIFF_LIMIT)).await?;
    let (staged, staged_clipped, staged_id) = read_diff_section(&root, name, true, Some(DIFF_LIMIT)).await?;
    Ok(json!({"path": name, "staged": String::from_utf8_lossy(&staged),
              "unstaged": String::from_utf8_lossy(&unstaged),
              "staged_clipped": staged_clipped, "unstaged_clipped": unstaged_clipped,
              "staged_id": staged_id, "unstaged_id": unstaged_id}))
}

async fn cat_blob(root: &Path, spec: &str) -> Result<Option<Vec<u8>>> {
    let args = proc::os_args(&["cat-file", "blob", spec]);
    let mut data = Vec::new();
    let mut over = false;
    let limits = Limits::default();
    let done = proc::run(proc::git_command(&args, root), None, limits, |chunk| {
        over = data.len() + chunk.len() > FILE_LIMIT as usize;
        if !over {
            data.extend_from_slice(chunk);
        }
        !over
    })
    .await;
    match done {
        Err(proc::ProcError::Spawn(e)) => fail(format!("git is not available: {e}")),
        Ok(done) if done.code == 0 && !over => Ok(Some(data)),
        _ => Ok(None),
    }
}

/// One file's text at HEAD, :index, or a branch, tag or commit: bounded and read-only.
pub async fn file(project: &Path, target: &Path, path: &Value, reference: &Value) -> Result<Value> {
    let root = registered(project, target).await?;
    let name = repo_path(path)?;
    let reference = checked_ref(reference)?;
    let (commit, spec) = if reference == ":index" {
        (verify_commit(&root, "HEAD").await?, format!(":0:{name}"))
    } else {
        let Some(commit) = verify_commit(&root, reference).await? else {
            return fail(format!("unknown ref: {reference}"));
        };
        let spec = format!("{commit}:{name}");
        (Some(commit), spec)
    };
    let (ok, size) = git_ok(&[NO_LOCKS, "cat-file", "-s", &spec], &root).await?;
    let size = size.parse::<u64>().ok().filter(|_| ok);
    let mut out = json!({"path": name, "ref": reference, "commit": commit, "exists": size.is_some()});
    let Some(size) = size else {
        out["text"] = Value::Null;
        out["size"] = Value::Null;
        out["reason"] = "not_found".into();
        return Ok(out);
    };
    out["size"] = size.into();
    let (text, reason) = if size > FILE_LIMIT {
        (None, Some("too_large"))
    } else {
        match cat_blob(&root, &spec).await? {
            None => (None, Some("unreadable")),
            Some(data) if data.contains(&0) => (None, Some("binary")),
            Some(data) => match String::from_utf8(data) {
                Ok(text) => (Some(text), None),
                Err(_) => (None, Some("binary")),
            },
        }
    };
    out["text"] = text.into();
    out["reason"] = reason.into();
    Ok(out)
}

/// The last 100 Git commands run by user action for this worktree.
pub async fn output(project: &Path, target: &Path) -> Result<Value> {
    let root = registered(project, target).await?;
    let log = GIT_LOG.lock().unwrap_or_else(|e| e.into_inner());
    let entries: Vec<&Value> = log.get(&root).into_iter().flatten().collect();
    Ok(json!({"entries": entries}))
}

/// Device and inode, for tests that check nothing was replaced.
pub fn identity(path: &Path) -> Option<(u64, u64)> {
    path.symlink_metadata().ok().map(|m| (m.dev(), m.ino()))
}
