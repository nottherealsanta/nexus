//! Review a worktree's branch against its base, and integrate it with Git itself (`worktree_merge.py`).
//!
//! Control-plane only (never a task tool). The caller holds the daemon's worktree lock. The user's review is
//! pinned by `expected_head`, the branch tip they saw, so a branch that moved after the review is refused.
//! Nothing is forced, and a failed merge is aborted so the base checkout is left as it was.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::error::GitError;
use crate::worktrees::{self, branch_of, entry_path, git, git_ok};
use crate::{git_ops, sys};

pub const MAX_COMMITS: usize = 50;
pub const MAX_FILES: usize = 500;
pub const MODES: [&str; 2] = ["ff", "merge"];

type Result<T> = std::result::Result<T, GitError>;

fn is_full_sha(text: &str) -> bool {
    (40..=64).contains(&text.len()) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

async fn head(root: &Path, reference: &str) -> Result<String> {
    let spec = format!("refs/heads/{reference}^{{commit}}");
    Ok(nx_base::compat::py_strip(&git(&["rev-parse", "--verify", &spec], root).await?).to_string())
}

/// What integrating the branch checked out in `target` into `base` would do. Reads only.
pub async fn review(project: &Path, target: &Path, base: Option<&str>) -> Result<Value> {
    let root = git_ops::registered(project, target).await?;
    let entries = worktrees::raw_entries(project).await?;
    let main = &entries[0];
    let Some(entry) = entries.iter().find(|e| sys::realpath(entry_path(e)) == root) else {
        return Err(GitError::new("worktree is not a registered checkout of this project"));
    };
    let main_root = sys::realpath(entry_path(main));
    if root == main_root {
        return Err(GitError::new("the main checkout has nothing to integrate into itself"));
    }
    let Some(branch) = branch_of(entry) else {
        return Err(GitError::new("the worktree is on a detached HEAD; check out a branch first"));
    };
    let base = match base {
        None => branch_of(main)
            .ok_or_else(|| GitError::new("the main checkout is not on a branch; name a base branch"))?,
        Some(base) => {
            worktrees::check_branch(&main_root, base).await?;
            base.to_string()
        }
    };
    if base == branch {
        return Err(GitError::new("the worktree is already on the base branch"));
    }
    let repr = nx_base::compat::py_repr;
    let Some(base_entry) = entries.iter().find(|e| branch_of(e).as_deref() == Some(base.as_str())) else {
        return Err(GitError::new(format!(
            "base branch {} is not checked out in any worktree; a merge needs its checkout",
            repr(&base)
        )));
    };
    let base_root = sys::realpath(entry_path(base_entry));
    let (branch_head, base_head) = (head(&root, &branch).await?, head(&root, &base).await?);
    let (ok, merge_base) = git_ok(&["merge-base", &base_head, &branch_head], &root).await?;
    if !ok || merge_base.is_empty() {
        return Err(GitError::new(format!("{} and {} share no history", repr(&branch), repr(&base))));
    }
    let range = format!("{base_head}...{branch_head}");
    let counts = git(&["rev-list", "--left-right", "--count", &range], &root).await?;
    let mut counts = counts.split_whitespace().map(|n| n.parse::<u64>().unwrap_or(0));
    let (behind, ahead) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));

    let count = format!("-n{MAX_COMMITS}");
    let range = format!("{base_head}..{branch_head}");
    let log = git(&["log", "-z", &count, "--format=%H%x1f%an%x1f%at%x1f%s", &range], &root).await?;
    let commits: Vec<Value> = log
        .split('\0')
        .filter(|r| !r.is_empty())
        .map(|record| {
            let mut fields = record.split('\x1f').chain(std::iter::repeat(""));
            let mut next = || fields.next().unwrap_or("");
            let (sha, author, when, subject) = (next(), next(), next(), next());
            json!({"sha": sha, "author": author, "time": when.parse::<i64>().unwrap_or(0), "subject": subject})
        })
        .collect();

    let range = format!("{merge_base}..{branch_head}");
    let status = git(&["diff", "--name-status", "-z", "--no-renames", &range], &root).await?;
    let numstat = git(&["diff", "--numstat", "-z", "--no-renames", &range], &root).await?;
    let fields: Vec<&str> = status.split('\0').collect();
    let kinds: HashMap<&str, String> = fields
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[code, path]| (*path, code.chars().take(1).collect()))
        .collect();
    let mut files: Vec<Value> = numstat
        .split('\0')
        .filter_map(|record| {
            let mut parts = record.splitn(3, '\t');
            let (added, deleted, path) = (parts.next()?, parts.next()?, parts.next()?);
            let count = |n: &str| (n != "-").then(|| n.parse::<u64>().unwrap_or(0));
            Some(json!({"path": path, "status": kinds.get(path).map_or("M", String::as_str),
                        "added": count(added), "deleted": count(deleted)}))
        })
        .collect();
    let omitted = files.len().saturating_sub(MAX_FILES);
    files.truncate(MAX_FILES);

    let args = ["merge-tree", "--write-tree", "--name-only", "--no-messages", &base_head, &branch_head];
    let (ok, output) = git_ok(&args, &root).await?;
    let lines: Vec<&str> = output.lines().collect();
    // Otherwise this Git cannot predict a merge (before 2.38): unknown, the merge itself still refuses.
    let conflicts: Option<Vec<&str>> = if ok {
        Some(Vec::new())
    } else if lines.first().is_some_and(|l| is_full_sha(l)) {
        Some(lines[1..].iter().copied().filter(|l| !l.is_empty()).collect())
    } else {
        None
    };

    let mut blockers: Vec<String> = Vec::new();
    if ahead == 0 {
        blockers.push("the branch has no commits the base lacks".into());
    }
    for (label, place) in [("worktree", &root), ("base checkout", &base_root)] {
        match worktrees::status(place).await {
            (None, _) => blockers.push(format!("the {label} status is unavailable")),
            (Some(true), changes) => blockers.push(format!("the {label} has {changes} uncommitted change(s)")),
            _ => {}
        }
    }
    if let Err(error) = git_ops::ensure_normal(&base_root).await {
        blockers.push(format!("base checkout: {error}"));
    }
    if let Some(found) = conflicts.as_ref().filter(|c| !c.is_empty()) {
        blockers.push(format!("merging would conflict in {} file(s)", found.len()));
    }
    let commits_omitted = ahead.saturating_sub(commits.len() as u64);
    Ok(json!({
        "worktree": root.to_string_lossy(), "branch": branch, "head": branch_head,
        "base": base, "base_head": base_head, "base_worktree": base_root.to_string_lossy(),
        "merge_base": merge_base,
        "ahead": ahead, "behind": behind, "fast_forward": behind == 0,
        "commits": commits, "commits_omitted": commits_omitted,
        "files": files, "files_omitted": omitted,
        "conflicts": conflicts, "blockers": blockers,
    }))
}

/// Merge the reviewed branch into its base checkout. The branch and worktree stay; removal is the caller's.
///
/// `ff` needs a base that has not moved on; `merge` makes a `--no-ff` merge commit (`message` or a default).
pub async fn integrate(
    project: &Path,
    target: &Path,
    expected_head: &str,
    mode: &str,
    base: Option<&str>,
    message: Option<&str>,
) -> Result<Value> {
    if !MODES.contains(&mode) {
        return Err(GitError::new(format!("mode must be one of: {}", MODES.join(", "))));
    }
    if !is_full_sha(expected_head) {
        return Err(GitError::new("expected_head must be the full commit id of the reviewed branch"));
    }
    if message.is_some_and(|m| m.contains('\0') || m.len() > 65536) {
        return Err(GitError::new("message must be text of at most 65536 bytes"));
    }
    let current = review(project, target, base).await?;
    let text = |key: &str| current[key].as_str().unwrap_or("").to_string();
    if text("head") != expected_head {
        return Err(GitError::new("the branch changed after the review; review it again"));
    }
    let blockers: Vec<&str> = current["blockers"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if !blockers.is_empty() {
        return Err(GitError::new(format!("cannot integrate: {}", blockers.join("; "))));
    }
    if mode == "ff" && current["fast_forward"] != true {
        return Err(GitError::new(format!(
            "cannot fast-forward: {} has {} commit(s) the branch lacks; merge it with a merge commit, or update \
             the branch first",
            nx_base::compat::py_repr(&text("base")),
            current["behind"]
        )));
    }
    let base_root = PathBuf::from(text("base_worktree"));
    let branch = text("branch");
    if sys::replaced(&base_root) || sys::replaced(&branch) {
        return Err(GitError::new(sys::REPLACED));
    }
    let default = format!("Merge branch '{branch}' into {}", text("base"));
    let message = message.filter(|m| !m.is_empty()).unwrap_or(&default);
    let args: Vec<&str> = if mode == "ff" {
        vec!["merge", "--ff-only", expected_head]
    } else {
        vec!["merge", "--no-ff", "-m", message, expected_head]
    };
    if let Err(error) = worktrees::git_timeout(&args, &base_root, Duration::from_secs(300)).await {
        git_ok(&["merge", "--abort"], &base_root).await?; // a no-op when no merge started
        return Err(error);
    }
    let head = git(&["rev-parse", "HEAD"], &base_root).await?;
    Ok(json!({"merged": true, "mode": mode, "branch": branch, "base": current["base"],
              "worktree": current["worktree"], "base_worktree": base_root.to_string_lossy(),
              "previous_base_head": current["base_head"], "head": nx_base::compat::py_strip(&head),
              "branch_head": expected_head}))
}

/// `git branch -d` run in the base checkout, so Git checks the branch is merged into the base. Never forces.
pub async fn delete_merged_branch(base_root: &Path, branch: &str) -> Result<()> {
    worktrees::check_branch(base_root, branch).await?;
    git(&["branch", "-d", branch], base_root).await.map(drop)
}
