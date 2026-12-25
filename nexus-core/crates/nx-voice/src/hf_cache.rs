//! Read-only lookup in the standard Hugging Face hub cache.
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cached {
    pub repo: String,
    pub size: u64,
    pub incomplete: bool,
}

pub fn cache_dir() -> PathBuf {
    for (key, suffix) in [("HF_HUB_CACHE", ""), ("HF_HOME", "hub"), ("XDG_CACHE_HOME", "huggingface/hub")] {
        if let Some(value) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut path = expand(PathBuf::from(value));
            if !suffix.is_empty() {
                path.push(suffix);
            }
            return path;
        }
    }
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join(".cache/huggingface/hub")
}
fn expand(path: PathBuf) -> PathBuf {
    if path == Path::new("~") {
        return std::env::var_os("HOME").map(PathBuf::from).unwrap_or(path);
    }
    if let Some(rest) = path.to_str().and_then(|s| s.strip_prefix("~/")) {
        return std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest);
    }
    path
}
pub fn repo_dir(repo: &str) -> PathBuf {
    cache_dir().join(format!("models--{}", repo.replace('/', "--")))
}
pub fn incomplete(repo: &str) -> bool {
    let blobs = repo_dir(repo).join("blobs");
    std::fs::read_dir(blobs)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".incomplete"))
}
pub fn snapshot(repo: &str, revision: &str) -> Option<PathBuf> {
    let root = repo_dir(repo);
    let commit = if is_hash(revision) {
        revision.to_owned()
    } else {
        std::fs::read_to_string(root.join("refs").join(revision)).ok()?.trim().to_owned()
    };
    let path = root.join("snapshots").join(commit);
    path.is_dir().then_some(path)
}
pub fn find(repo: &str, revision: &str, files: &[String]) -> Option<PathBuf> {
    if incomplete(repo) {
        return None;
    }
    let path = snapshot(repo, revision)?;
    files.iter().all(|f| path.join(f).exists()).then_some(path)
}
pub fn size(repo: &str) -> u64 {
    std::fs::read_dir(repo_dir(repo).join("blobs"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}
pub fn scan() -> Vec<Cached> {
    let Ok(entries) = std::fs::read_dir(cache_dir()) else { return Vec::new() };
    let mut repos: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_prefix("models--").map(|r| r.replacen("--", "/", 1))
        })
        .collect();
    repos.sort();
    repos.into_iter().map(|repo| Cached { size: size(&repo), incomplete: incomplete(&repo), repo }).collect()
}
fn is_hash(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_path_and_hash_rules() {
        assert!(is_hash(&"a".repeat(40)));
        assert!(!is_hash("main"));
    }
}
