//! Shared Rust build folder for every worktree of a repository (`cargo_env.py`). Blocking.
//!
//! Processes Core starts in a workspace get `CARGO_BUILD_BUILD_DIR=<cargo home>/build/nexus-<hash>`, where the
//! hash is of the repository's Git common dir, so the main checkout and its linked worktrees share compiled
//! dependencies. Nothing is added when the user already chose a build or target dir, turned
//! `tools.shared_rust_builds` off, or outside Git.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use sha2::{Digest, Sha256};

use crate::sys;

pub const VAR: &str = "CARGO_BUILD_BUILD_DIR";
pub const PREFIX: &str = "nexus-";

pub fn cargo_home() -> PathBuf {
    match std::env::var_os("CARGO_HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => nx_base::paths::user_home().join(".cargo"),
    }
}

fn lossy(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn find_common_dir(workspace: &Path) -> Option<PathBuf> {
    for folder in sys::realpath(workspace).ancestors() {
        let dot = folder.join(".git");
        if dot.is_dir() {
            return Some(sys::realpath(dot));
        }
        if dot.is_file() {
            let text = lossy(&dot)?;
            let gitdir = nx_base::compat::py_strip(&text).strip_prefix("gitdir:")?;
            let gitdir = sys::realpath(folder.join(nx_base::compat::py_strip(gitdir)));
            let common = gitdir.join("commondir");
            if common.is_file() {
                return Some(sys::realpath(gitdir.join(nx_base::compat::py_strip(&lossy(&common)?))));
            }
            return Some(gitdir);
        }
    }
    None
}

/// The repository's common dir, found from files alone (no subprocess).
pub fn git_common_dir(workspace: &Path) -> Option<PathBuf> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Option<PathBuf>>>> = LazyLock::new(Mutex::default);
    if let Some(found) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(workspace) {
        return found.clone();
    }
    let found = find_common_dir(workspace);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(workspace.to_path_buf(), found.clone());
    found
}

fn config_sets_build_dir(workspace: &Path, cargo_home: &Path) -> bool {
    static BUILD_DIR: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?m)^\s*build-dir\s*=").ok());
    let Some(pattern) = BUILD_DIR.as_ref() else { return false };
    let local = workspace
        .ancestors()
        .flat_map(|folder| ["config.toml", "config"].map(|name| folder.join(".cargo").join(name)));
    local
        .chain(["config.toml", "config"].map(|name| cargo_home.join(name)))
        .any(|path| lossy(&path).is_some_and(|text| pattern.is_match(&text)))
}

pub fn build_dir(workspace: &Path) -> Option<PathBuf> {
    build_dir_in(workspace, &cargo_home())
}

fn build_dir_in(workspace: &Path, cargo_home: &Path) -> Option<PathBuf> {
    let common = git_common_dir(workspace)?;
    let digest = sys::hex(&Sha256::digest(common.as_os_str().as_encoded_bytes()));
    Some(cargo_home.join("build").join(format!("{PREFIX}{}", &digest[..12])))
}

/// Environment to add for a process started in `workspace`; empty when nothing applies.
///
/// `enabled` reads `tools.shared_rust_builds` (true when the config cannot be read).
pub fn extra_env(workspace: &Path, enabled: impl FnOnce() -> bool) -> Vec<(String, String)> {
    let chosen = std::env::var_os(VAR).is_some() || std::env::var_os("CARGO_TARGET_DIR").is_some();
    if chosen || !enabled() {
        return Vec::new();
    }
    extra_env_in(workspace, &cargo_home())
}

fn extra_env_in(workspace: &Path, cargo_home: &Path) -> Vec<(String, String)> {
    match build_dir_in(workspace, cargo_home) {
        Some(path) if !config_sets_build_dir(&sys::realpath(workspace), cargo_home) => {
            vec![(VAR.into(), path.to_string_lossy().into_owned())]
        }
        _ => Vec::new(),
    }
}

/// A full environment for a child process, or `None` to inherit unchanged.
pub fn process_env(
    workspace: &Path,
    enabled: impl FnOnce() -> bool,
) -> Option<HashMap<std::ffi::OsString, std::ffi::OsString>> {
    let extra = extra_env(workspace, enabled);
    if extra.is_empty() {
        return None;
    }
    let mut env: HashMap<_, _> = std::env::vars_os().collect();
    env.extend(extra.into_iter().map(|(k, v)| (k.into(), v.into())));
    Some(env)
}

/// Every shared build folder Nexus has pointed Cargo at (for `nexus doctor`).
pub fn folders() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(cargo_home().join("build")) else { return Vec::new() };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(PREFIX))
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_share_one_folder_and_user_choice_wins() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let home = root.join("cargo");
        let repo = root.join("repo");
        let linked = root.join("linked");
        std::fs::create_dir_all(repo.join(".git/worktrees/linked")).unwrap();
        std::fs::write(repo.join(".git/worktrees/linked/commondir"), "../..\n").unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        let gitdir = repo.join(".git/worktrees/linked");
        std::fs::write(linked.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        let dir = build_dir_in(&repo, &home).unwrap();
        assert_eq!(build_dir_in(&linked, &home), Some(dir.clone()));
        assert!(dir.file_name().unwrap().to_string_lossy().starts_with(PREFIX));
        assert_eq!(build_dir_in(root, &home), None);
        assert_eq!(extra_env_in(&repo, &home)[0].0, VAR);
        std::fs::create_dir_all(repo.join(".cargo")).unwrap();
        std::fs::write(repo.join(".cargo/config.toml"), "[build]\n  build-dir = \"x\"\n").unwrap();
        assert!(extra_env_in(&repo, &home).is_empty());
        assert!(extra_env(&repo, || false).is_empty());
    }
}
