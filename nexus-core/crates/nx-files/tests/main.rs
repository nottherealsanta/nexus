//! Behavior ported from the Python file and Git tests, and a comparison with the Python Core itself.

#[path = "cases/contract.rs"]
mod contract;
#[path = "cases/differential.rs"]
mod differential;
#[path = "cases/files.rs"]
mod files;
#[path = "cases/git.rs"]
mod git;
#[path = "cases/security.rs"]
mod security;

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn sh(dir: &Path, script: &str) {
    let out = Command::new("/bin/sh")
        .args(["-ec", script])
        .current_dir(dir)
        .envs([
            ("GIT_AUTHOR_NAME", "A"),
            ("GIT_AUTHOR_EMAIL", "a@b"),
            ("GIT_COMMITTER_NAME", "A"),
            ("GIT_COMMITTER_EMAIL", "a@b"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{script}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A temporary directory with its resolved path and a repository `repo` inside it.
pub fn repo(script: &str) -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let repo = nx_files::realpath(temp.path()).join("repo");
    std::fs::create_dir(&repo).unwrap();
    // The code under test reads the developer's Git config, so the repository sets what could change a result.
    sh(
        &repo,
        "git init -q -b main; git config user.name A; git config user.email a@b; git config commit.gpgsign false; \
               git config tag.gpgsign false; git config core.hooksPath /dev/null",
    );
    sh(&repo, script);
    (temp, repo)
}
