//! The visible file list of a workspace and its globs (`tools/walk.py`), shared with content search.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{files, sys};

pub const MAX_ENTRIES: usize = 50_000;

/// Shell-glob match of a `/` path; `**` spans directories. Cost is O(pattern × depth).
pub fn glob_match(rel: &str, pattern: &str) -> bool {
    let parts: Vec<&str> = if rel.is_empty() { Vec::new() } else { rel.split('/').collect() };
    let depth = parts.len();
    let mut following = vec![false; depth + 1];
    following[depth] = true;
    for head in pattern.rsplit('/') {
        let mut current = vec![false; depth + 1];
        if head == "**" {
            let mut matched = false;
            for j in (0..=depth).rev() {
                matched = following[j] || matched;
                current[j] = matched;
            }
        } else {
            for j in (0..depth).rev() {
                current[j] = following[j + 1] && nx_base::compat::fnmatchcase(parts[j], head);
            }
        }
        following = current;
    }
    following[0]
}

/// Every visible `(path relative to workspace, is_dir)` under `root`, sorted, and whether the cap cut it.
pub async fn walk(workspace: &Path, root: &Path, include_hidden: bool) -> (Vec<(String, bool)>, bool) {
    let listed =
        match files::git(root, &["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "."]).await {
            Ok((true, output)) => {
                Some(output.split('\0').filter(|n| !n.is_empty()).map(str::to_string).collect::<Vec<_>>())
            }
            _ => None,
        };
    let (workspace, root) = (workspace.to_path_buf(), root.to_path_buf());
    tokio::task::spawn_blocking(move || collect(listed, &sys::realpath(workspace), &root, include_hidden))
        .await
        .unwrap_or_default()
}

fn collect(
    listed: Option<Vec<String>>,
    workspace: &Path,
    root: &Path,
    include_hidden: bool,
) -> (Vec<(String, bool)>, bool) {
    let prefix = match root.strip_prefix(workspace) {
        Ok(rel) if !rel.as_os_str().is_empty() => format!("{}/", rel.to_string_lossy()),
        _ => String::new(),
    };
    let mut found = BTreeMap::new();
    let mut truncated = false;
    let add = |found: &mut BTreeMap<String, bool>, rel: &str, is_dir: bool, truncated: &mut bool| {
        if found.len() >= MAX_ENTRIES {
            *truncated = true;
            return false;
        }
        found.insert(format!("{prefix}{rel}"), is_dir);
        true
    };
    if let Some(listed) = listed {
        for name in listed {
            if !include_hidden && name.split('/').any(|part| part.starts_with('.')) {
                continue;
            }
            // Tracked but deleted files are skipped.
            if !root.join(&name).symlink_metadata().is_ok_and(|m| m.is_file()) {
                continue;
            }
            for (at, _) in name.match_indices('/') {
                let directory = &name[..at];
                if !found.contains_key(&format!("{prefix}{directory}"))
                    && !add(&mut found, directory, true, &mut truncated)
                {
                    break;
                }
            }
            if !add(&mut found, &name, false, &mut truncated) {
                break;
            }
        }
    } else {
        let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
        while !truncated {
            let Some(current) = stack.pop() else { break };
            let Ok(entries) = std::fs::read_dir(&current) else { continue };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(std::fs::DirEntry::file_name);
            for entry in entries {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(kind) = entry.file_type() else { continue };
                if name == ".git" || kind.is_symlink() || (!include_hidden && name.starts_with('.')) {
                    continue;
                }
                let path = entry.path();
                let Ok(rel) = path.strip_prefix(root) else { continue };
                if !add(&mut found, &rel.to_string_lossy(), kind.is_dir(), &mut truncated) {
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
