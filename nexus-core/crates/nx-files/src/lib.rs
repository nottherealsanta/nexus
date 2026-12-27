//! Workspace files, search, Git and worktrees.

pub mod cargo_env;
pub mod content_search;
pub mod diskspace;
mod error;
pub mod file_watch;
pub mod files;
pub mod folder_picker;
pub mod fs_api;
pub mod git_history;
pub mod git_ops;
pub mod git_patch;
pub mod mime;
pub mod proc;
pub mod recent_files;
pub mod search;
#[cfg(test)]
mod security_tests;
mod sys;
pub mod trash_bin;
pub mod walk;
pub mod workspace;
pub mod worktree_merge;
mod worktree_submodules;
pub mod worktrees;

pub use error::{FileError, GitError};
pub use sys::realpath;
