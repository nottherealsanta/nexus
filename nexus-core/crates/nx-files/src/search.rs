//! Fuzzy file-name search over a cached per-root index (the second half of `files.py`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::error::FileError;
use crate::{files, sys};

pub const MAX_FILE_SEARCH_QUERY: usize = 256;
pub const MAX_FILE_SEARCH_LIMIT: i64 = 100;
pub const MAX_FILE_SEARCH_ENTRIES: usize = 50_000;
const GIT_LIST_MAX_BYTES: usize = 16 * 1024 * 1024;
const GIT_LIST_TTL: Duration = Duration::from_secs(3);
const MAX_INDEXES: usize = 8;

/// `str.casefold`.
pub(crate) fn casefold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}

struct Row {
    path: String,
    full: String,
    name: String,
    depth: usize,
    is_dir: bool,
}

/// The visible entries under one root, pre-sorted by the rank's tie-break (depth, directories first, path).
struct Index {
    rows: Vec<Row>,
    built: Instant,
    dirty: AtomicBool,
}

impl Index {
    fn new(entries: Vec<(String, bool)>) -> Self {
        let mut sortable: Vec<(usize, u8, String, bool)> = entries
            .into_iter()
            .map(|(rel, is_dir)| {
                let depth = rel.matches('/').count();
                let path = if is_dir { format!("{rel}/") } else { rel };
                (depth, u8::from(!is_dir), path, is_dir)
            })
            .collect();
        sortable.sort();
        let rows = sortable
            .into_iter()
            .map(|(depth, _, path, is_dir)| {
                let full = casefold(&path);
                let base = casefold(path.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
                let name = if base.is_empty() { full.clone() } else { base };
                Row { path, full, name, depth, is_dir }
            })
            .collect();
        Self { rows, built: Instant::now(), dirty: AtomicBool::new(false) }
    }
}

#[derive(Default)]
struct State {
    indexes: HashMap<PathBuf, Arc<Index>>,
    building: HashMap<PathBuf, watch::Receiver<Option<Arc<Index>>>>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Mark the cached search index for `root` (or every root) stale; the next search rebuilds it first.
pub fn invalidate_index(root: Option<&Path>) {
    let key = root.map(sys::realpath);
    let state = state();
    for (path, index) in &state.indexes {
        if key.as_ref().is_none_or(|key| key == path) {
            index.dirty.store(true, Ordering::Relaxed);
        }
    }
}

/// The bounded walk behind the index: `(relative path, is_dir)` for every visible entry.
///
/// Symlinks are never listed or entered, so every entry reached from the resolved `workspace` stays inside it.
fn walk_visible(workspace: &Path, visible: Option<&(HashSet<String>, HashSet<String>)>) -> Vec<(String, bool)> {
    let mut found = Vec::new();
    let mut visited = 0;
    let mut stack = vec![(workspace.to_path_buf(), String::new())];
    while visited < MAX_FILE_SEARCH_ENTRIES {
        let Some((current, prefix)) = stack.pop() else { break };
        let Ok(entries) = std::fs::read_dir(&current) else { continue };
        let mut entries: Vec<_> = entries.flatten().take(MAX_FILE_SEARCH_ENTRIES - visited).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        let mut directories = Vec::new();
        for entry in entries {
            visited += 1;
            if visited > MAX_FILE_SEARCH_ENTRIES {
                break;
            }
            let Ok(name) = entry.file_name().into_string() else { continue };
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            let relative = format!("{prefix}{name}");
            if relative.chars().any(|c| (c as u32) < 32 || c as u32 == 127) {
                continue;
            }
            if let Some((files, folders)) = visible
                && !(if kind.is_dir() { folders } else { files }).contains(&relative)
            {
                continue;
            }
            if kind.is_dir() {
                directories.push((entry.path(), format!("{relative}/")));
                found.push((relative, true));
            } else if kind.is_file() {
                found.push((relative, false));
            }
        }
        stack.extend(directories.into_iter().rev());
    }
    found
}

/// Files Git would not ignore, plus their parent directories; `None` outside a work tree or when Git fails.
async fn git_visible(root: &Path) -> Option<(HashSet<String>, HashSet<String>)> {
    let args = ["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "."];
    let (ok, output) = files::git(root, &args).await.ok()?;
    if !ok || output.len() > GIT_LIST_MAX_BYTES {
        return None;
    }
    let names: HashSet<String> = output.split('\0').filter(|n| !n.is_empty()).map(str::to_string).collect();
    let mut directories = HashSet::new();
    for name in &names {
        let mut current = name.as_str();
        while let Some((parent, _)) = current.rsplit_once('/') {
            if !directories.insert(parent.to_string()) {
                break;
            }
            current = parent;
        }
    }
    Some((names, directories))
}

fn start_build(state: &mut State, root: PathBuf) -> watch::Receiver<Option<Arc<Index>>> {
    let (send, receive) = watch::channel(None);
    state.building.insert(root.clone(), receive.clone());
    tokio::spawn(async move {
        let visible = git_visible(&root).await;
        let walk_root = root.clone();
        let built =
            tokio::task::spawn_blocking(move || Index::new(walk_visible(&walk_root, visible.as_ref()))).await;
        let mut state = self::state();
        state.building.remove(&root);
        let Ok(index) = built else { return };
        let index = Arc::new(index);
        if state.indexes.len() >= MAX_INDEXES
            && !state.indexes.contains_key(&root)
            && let Some(oldest) = state.indexes.iter().min_by_key(|(_, i)| i.built).map(|(k, _)| k.clone())
        {
            state.indexes.remove(&oldest);
        }
        state.indexes.insert(root, index.clone());
        drop(state);
        let _ = send.send(Some(index));
    });
    receive
}

/// The root's index: awaited when missing or invalidated; past the TTL the old one is served while a refresh runs.
async fn index_for(root: PathBuf) -> Result<Arc<Index>, FileError> {
    let mut receive = {
        let mut state = state();
        // A build whose runtime stopped left a closed channel behind.
        if state.building.get(&root).is_some_and(|r| r.has_changed().is_err() && r.borrow().is_none()) {
            state.building.remove(&root);
        }
        let running = state.building.get(&root).cloned();
        if let Some(index) = state.indexes.get(&root).filter(|i| !i.dirty.load(Ordering::Relaxed)).cloned() {
            if index.built.elapsed() >= GIT_LIST_TTL && running.is_none() {
                start_build(&mut state, root);
            }
            return Ok(index);
        }
        running.unwrap_or_else(|| start_build(&mut state, root))
    };
    let index = receive.wait_for(Option::is_some).await.ok().and_then(|value| value.clone());
    index.ok_or_else(|| FileError::value("file search index could not be built"))
}

const WORD_SEPARATORS: [char; 5] = ['/', '.', '_', '-', ' '];

/// Score a subsequence match: word-boundary starts and contiguous runs earn bonuses; `None` if no match.
fn fuzzy_score(full: &str, needle: &str) -> Option<i64> {
    let mut chars = full.chars().enumerate();
    let (mut previous, mut score, mut before): (i64, i64, Option<char>) = (-2, 0, None);
    for wanted in needle.chars() {
        loop {
            let (index, found) = chars.next()?;
            let boundary = before.is_none_or(|c| WORD_SEPARATORS.contains(&c));
            before = Some(found);
            if found == wanted {
                if boundary {
                    score += 4;
                }
                if index as i64 == previous + 1 {
                    score += 3;
                }
                previous = index as i64;
                break;
            }
        }
    }
    Some(score)
}

fn query_index(index: &Index, query: &str, limit: usize, include_directories: bool) -> Vec<String> {
    let rows = || index.rows.iter().filter(move |row| include_directories || !row.is_dir);
    let needle = casefold(query);
    let needle = needle.as_str();
    if needle.is_empty() {
        return rows().take(limit).map(|row| row.path.clone()).collect();
    }
    let passes: [&dyn Fn(&Row) -> bool; 4] = [
        &|row| row.name == needle,
        &|row| row.name.starts_with(needle) && row.name != needle,
        &|row| row.name.contains(needle) && !row.name.starts_with(needle),
        &|row| row.full.contains(needle) && !row.name.contains(needle),
    ];
    let mut out: Vec<String> = Vec::new();
    for matches in passes {
        let remaining = limit.saturating_sub(out.len());
        if remaining == 0 {
            return out;
        }
        out.extend(rows().filter(|row| matches(row)).take(remaining).map(|row| row.path.clone()));
    }
    let remaining = limit.saturating_sub(out.len());
    if remaining > 0 {
        let mut found: Vec<(i64, usize, bool, &str)> = rows()
            .filter(|row| !row.full.contains(needle))
            .filter_map(|row| {
                fuzzy_score(&row.full, needle).map(|score| (-score, row.depth, !row.is_dir, row.path.as_str()))
            })
            .collect();
        found.sort_unstable();
        out.extend(found.into_iter().take(remaining).map(|item| item.3.to_string()));
    }
    out
}

/// Bounded, visible POSIX paths under `root` ranked against `query`: exact basename, basename prefix,
/// basename substring, path substring, then a fuzzy subsequence; ties order by depth, directories, path.
pub async fn search_files(
    root: &Path,
    query: &str,
    limit: i64,
    include_directories: bool,
) -> Result<Vec<String>, FileError> {
    if query.chars().count() > MAX_FILE_SEARCH_QUERY {
        return Err(FileError::value("file search query must be a string of at most 256 characters"));
    }
    if query.contains('\0') || query.starts_with('/') || query.contains('\\') || query.split('/').any(|p| p == "..") {
        return Err(FileError::value("file search query must be workspace-relative"));
    }
    if limit < 0 {
        return Err(FileError::value("file search limit must be a non-negative integer"));
    }
    let limit = limit.min(MAX_FILE_SEARCH_LIMIT) as usize;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let index = index_for(sys::realpath(root)).await?;
    let query = query.to_string();
    tokio::task::spawn_blocking(move || query_index(&index, &query, limit, include_directories))
        .await
        .map_err(|e| FileError::value(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = sys::realpath(temp.path());
        std::fs::write(root.join(name), "x").unwrap();
        (temp, root)
    }

    #[tokio::test]
    async fn builds_are_shared_bounded_and_refreshed_after_the_ttl() {
        let (_t, root) = folder("new.txt");
        let all = tokio::join!(index_for(root.clone()), index_for(root.clone()), index_for(root.clone()));
        let first = all.0.unwrap();
        assert!(Arc::ptr_eq(&first, &all.1.unwrap()) && Arc::ptr_eq(&first, &all.2.unwrap()));
        assert!(Arc::ptr_eq(&first, &index_for(root.clone()).await.unwrap()));

        // An index past the TTL is served as it is while one refresh runs.
        let mut old = Index::new(vec![("old.txt".into(), false)]);
        old.built = Instant::now().checked_sub(GIT_LIST_TTL).unwrap();
        state().indexes.insert(root.clone(), Arc::new(old));
        assert_eq!(search_files(&root, "txt", 5, false).await.unwrap(), ["old.txt"]);
        let running = state().building.get(&root).cloned();
        if let Some(mut running) = running {
            running.wait_for(Option::is_some).await.unwrap();
        }
        assert_eq!(search_files(&root, "txt", 5, false).await.unwrap(), ["new.txt"]);

        let others: Vec<_> = (0..MAX_INDEXES + 2).map(|_| folder("f")).collect();
        for (_, other) in &others {
            index_for(other.clone()).await.unwrap();
        }
        assert_eq!(state().indexes.len(), MAX_INDEXES);
    }
}
