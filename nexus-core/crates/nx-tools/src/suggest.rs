//! Close matches for a path that does not exist.
//!
//! Guessed paths were the most common tool error: naming the likely file turns a search-and-retry into one retry.
//! Suggestions only read the same Git-aware walk `glob` uses (ignored files are not offered), and a failure here
//! never hides the original error.

use std::collections::HashSet;
use std::path::Path;

use nx_types::{ToolContext, resolve_path};

use crate::{py, walk::walk};

const MAX_SUGGESTIONS: usize = 3;

/// `"; did you mean a, b?"` for a missing `target`, or `""`. `want_dir` limits matches to directories or files.
pub async fn did_you_mean(ctx: &ToolContext, target: &Path, want_dir: Option<bool>) -> String {
    let root = resolve_path(&ctx.workspace);
    let paths = match target.strip_prefix(&root) {
        Ok(wanted) if !wanted.as_os_str().is_empty() => {
            in_workspace(&root, target, &wanted.to_string_lossy(), want_dir).await
        }
        _ => siblings(target, want_dir),
    };
    if paths.is_empty() { String::new() } else { format!("; did you mean {}?", paths.join(", ")) }
}

fn base(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).to_lowercase()
}

async fn in_workspace(root: &Path, target: &Path, wanted: &str, want_dir: Option<bool>) -> Vec<String> {
    let hidden = wanted.split('/').any(|p| p.starts_with('.'));
    let Ok((entries, _)) = walk(root, root, hidden).await else { return Vec::new() };
    let candidates: Vec<String> =
        entries.into_iter().filter(|e| want_dir.is_none_or(|d| e.1 == d)).map(|e| e.0).collect();
    let name = target.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem = name.split('.').next().unwrap_or(""); // `nexus/loop` is often `nexus/loop.py`
    let mut same: Vec<&String> = candidates
        .iter()
        .filter(|rel| {
            let base = base(rel);
            base == name || base.split('.').next() == Some(stem)
        })
        .collect();
    if same.is_empty() {
        let names: HashSet<String> = candidates.iter().map(|rel| base(rel)).collect();
        let close: HashSet<&str> =
            py::close_matches(&name, names.iter().map(String::as_str), 8, 0.75).into_iter().collect();
        same = candidates.iter().filter(|rel| close.contains(base(rel).as_str())).collect();
    }
    let a: Vec<char> = wanted.chars().collect();
    let mut scored: Vec<(f64, &String)> = same
        .into_iter()
        .map(|rel| {
            let b: Vec<char> = rel.chars().collect();
            (py::Matcher::new(&a, &b).ratio(), rel)
        })
        .collect();
    scored.sort_by(|x, y| y.0.total_cmp(&x.0));
    scored.into_iter().take(MAX_SUGGESTIONS).map(|s| s.1.clone()).collect()
}

/// Outside the workspace only the nearest existing parent is listed: no tree walk.
fn siblings(target: &Path, want_dir: Option<bool>) -> Vec<String> {
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else { return Vec::new() };
    let Ok(read) = std::fs::read_dir(parent) else { return Vec::new() };
    let entries: Vec<String> = read
        .filter_map(Result::ok)
        .filter(|e| want_dir.is_none_or(|d| e.file_type().is_ok_and(|t| t.is_dir()) == d))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    py::close_matches(&name.to_string_lossy(), entries.iter().map(String::as_str), MAX_SUGGESTIONS, 0.6)
        .into_iter()
        .map(|n| parent.join(n).display().to_string())
        .collect()
}
