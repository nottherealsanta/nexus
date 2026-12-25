//! The shared workspace walk for `grep` and `glob`.
//!
//! In a Git work tree the walk is what Git would show (tracked plus untracked, minus ignored, fresh on every call
//! so a file just written is found); elsewhere it is a plain walk. Symlinks are never followed or listed, and
//! `.git` is never entered.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nx_base::compat::fnmatchcase;
use nx_types::{ToolContext, ToolError, resolve, resolve_path};
use tokio::io::AsyncReadExt;

use crate::{blocking, py};

pub const MAX_ENTRIES: usize = 50_000;
pub const MAX_PATTERN_CHARS: usize = 1024;
pub const MAX_STAR_STAR: usize = 4;
const MAX_GIT_BYTES: usize = 32 * 1024 * 1024;

pub fn resolve_dir(ctx: &ToolContext, path: Option<&str>, outside: bool) -> Result<PathBuf, ToolError> {
    let path = path.filter(|p| !p.is_empty()).unwrap_or(".");
    let target = resolve(ctx, path, outside)?;
    if !target.is_dir() {
        return Err(ToolError(format!("{path} is not a directory")));
    }
    Ok(target)
}

/// `None` when `root` is in the workspace (results are workspace-relative). For a read-only search outside it,
/// the directory to walk from; results are then shown as absolute paths.
pub fn search_base(ctx: &ToolContext, root: &Path) -> Option<PathBuf> {
    if root.starts_with(resolve_path(&ctx.workspace)) {
        return None;
    }
    if root.is_dir() { Some(root.to_owned()) } else { root.parent().map(Path::to_owned) }
}

pub fn pattern_error(pattern: &str) -> Option<String> {
    if pattern.contains('\0') {
        return Some("must not contain a NUL byte".into());
    }
    let length = py::len(pattern);
    if length > MAX_PATTERN_CHARS {
        return Some(format!("is too long ({length} characters; limit {MAX_PATTERN_CHARS})"));
    }
    if pattern.split('/').filter(|p| *p == "**").count() > MAX_STAR_STAR {
        return Some(format!("has too many '**' segments (limit {MAX_STAR_STAR})"));
    }
    None
}

/// Shell-glob match of a `/` path; `**` spans directories. Cost is O(pattern × depth).
pub fn glob_match(rel: &str, pattern: &str) -> bool {
    let parts: Vec<&str> = if rel.is_empty() { Vec::new() } else { rel.split('/').collect() };
    let depth = parts.len();
    let mut following = vec![false; depth + 1];
    following[depth] = true;
    for head in pattern.split('/').collect::<Vec<_>>().into_iter().rev() {
        let mut current = vec![false; depth + 1];
        if head == "**" {
            let mut matched = false;
            for j in (0..=depth).rev() {
                matched = following[j] || matched;
                current[j] = matched;
            }
        } else {
            for j in (0..depth).rev() {
                current[j] = following[j + 1] && fnmatchcase(parts[j], head);
            }
        }
        following = current;
    }
    following[0]
}

/// The `/`-separated path of `root` below `base`, with a trailing slash; empty when they are the same.
pub(crate) fn prefix_of(base: &Path, root: &Path) -> String {
    let rel = root.strip_prefix(base).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    if rel.is_empty() { rel } else { rel + "/" }
}

/// Every visible `(path relative to workspace, is_dir)` under `root`, sorted, and whether the cap cut it.
pub async fn walk(
    workspace: &Path,
    root: &Path,
    include_hidden: bool,
) -> Result<(Vec<(String, bool)>, bool), ToolError> {
    let listed = git_files(root).await;
    let (workspace, root) = (resolve_path(workspace), root.to_owned());
    blocking(move || Ok(collect(listed, &workspace, &root, include_hidden))).await
}

async fn git_files(root: &Path) -> Option<Vec<String>> {
    let mut git = tokio::process::Command::new("git");
    git.args(["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "."])
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    // A daemon's environment must not redirect every command to another repository.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_NAMESPACE"] {
        git.env_remove(name);
    }
    let mut child = git.spawn().ok()?;
    let mut stdout = child.stdout.take()?.take(MAX_GIT_BYTES as u64 + 1);
    let collect = async {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).await.ok()?;
        if out.len() > MAX_GIT_BYTES {
            return None; // too large to trust: walk the files instead
        }
        child.wait().await.ok()?.success().then_some(out)
    };
    let out = tokio::time::timeout(Duration::from_secs(10), collect).await.ok()??;
    Some(out.split(|&b| b == 0).filter(|n| !n.is_empty()).map(|n| String::from_utf8_lossy(n).into_owned()).collect())
}

fn collect(
    listed: Option<Vec<String>>,
    workspace: &Path,
    root: &Path,
    include_hidden: bool,
) -> (Vec<(String, bool)>, bool) {
    let prefix = prefix_of(workspace, root);
    let mut found: BTreeMap<String, bool> = BTreeMap::new();
    let mut truncated = false;
    let keep = |rel: &str| include_hidden || !rel.split('/').any(|p| p.starts_with('.'));
    let mut add = |found: &mut BTreeMap<String, bool>, rel: &str, is_dir: bool| {
        if found.len() >= MAX_ENTRIES {
            truncated = true;
            return false;
        }
        found.insert(format!("{prefix}{rel}"), is_dir);
        true
    };
    if let Some(listed) = listed {
        for name in &listed {
            if !keep(name) {
                continue;
            }
            // A missing entry is tracked but deleted.
            if !std::fs::symlink_metadata(root.join(name)).is_ok_and(|m| m.is_file()) {
                continue;
            }
            for (index, _) in name.match_indices('/') {
                let directory = &name[..index];
                if !found.contains_key(&format!("{prefix}{directory}")) && !add(&mut found, directory, true) {
                    break;
                }
            }
            if !add(&mut found, name, false) {
                break;
            }
        }
    } else {
        let mut stack = vec![root.to_owned()];
        let mut full = false;
        while let Some(current) = stack.pop() {
            if full {
                break;
            }
            let Ok(read) = std::fs::read_dir(&current) else { continue };
            let mut entries: Vec<_> = read.filter_map(Result::ok).collect();
            entries.sort_by_key(std::fs::DirEntry::file_name);
            for entry in entries {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(kind) = entry.file_type() else { continue };
                if name == ".git" || kind.is_symlink() || (!include_hidden && name.starts_with('.')) {
                    continue;
                }
                let path = entry.path();
                let rel = path.strip_prefix(root).map(|p| p.to_string_lossy().into_owned()).unwrap_or(name);
                if !add(&mut found, &rel, kind.is_dir()) {
                    full = true;
                    break;
                }
                if kind.is_dir() {
                    stack.push(path);
                }
            }
        }
    }
    (found.into_iter().collect(), truncated)
}
