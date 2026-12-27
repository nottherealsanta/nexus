//! What removing a linked worktree with submodules would destroy.
//!
//! Its submodule repositories live in `<main git dir>/worktrees/<name>/modules/` and are deleted with it, so Git
//! refuses to remove such a worktree without `--force`. Forcing skips Git's own checks; these replace them: no
//! uncommitted files in any submodule, and no commit that exists only in one of those repositories. Only local data
//! is read, and anything that cannot be checked refuses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::GitError;
use crate::proc::{self, Limits};
use crate::sys;

type Result<T> = std::result::Result<T, GitError>;

const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

/// Git's exit code and stdout; partial clones never fetch. Warnings on stderr count as failure.
async fn run(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Result<(i32, String)> {
    let mut command = proc::git_command(&proc::os_args(args), cwd);
    command.env("GIT_NO_LAZY_FETCH", "1").env("GIT_NO_REPLACE_OBJECTS", "1");
    let mut out = Vec::new();
    let mut clipped = false;
    let done = proc::run(command, input, Limits::default(), |chunk| {
        clipped = out.len() + chunk.len() > OUTPUT_LIMIT;
        if !clipped {
            out.extend_from_slice(chunk);
        }
        !clipped
    })
    .await
    .map_err(|_| GitError::new("git could not be run or timed out"))?;
    if clipped {
        return Err(GitError::new("git output was too large"));
    }
    let stderr = String::from_utf8_lossy(&done.stderr);
    if done.code == 0 && !stderr.trim().is_empty() {
        return Err(GitError::new(format!("git reported: {}", stderr.trim())));
    }
    Ok((done.code, String::from_utf8_lossy(&out).into_owned()))
}

async fn read(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Result<String> {
    let (code, out) = run(cwd, args, input).await?;
    if code != 0 {
        return Err(GitError::new(format!("git {} exited with {code}", args.join(" "))));
    }
    Ok(out)
}

/// A command on a repository whose working tree may be gone.
async fn in_repo(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<String> {
    let dir = format!("--git-dir={}", repo.to_string_lossy());
    let tree = format!("--work-tree={}", repo.to_string_lossy());
    let mut all = vec![dir.as_str(), tree.as_str()];
    all.extend(args);
    read(repo, &all, input).await
}

async fn git_dir(of: &Path, flag: &str) -> Result<PathBuf> {
    let out = read(of, &["rev-parse", "--path-format=absolute", flag], None).await?;
    Ok(sys::realpath(out.strip_suffix('\n').unwrap_or(&out)))
}

/// Repository directories under a `modules` folder (names may contain slashes; repositories nest).
fn repositories(folder: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        if ["HEAD", "config", "packed-refs"].iter().any(|name| path.join(name).is_file()) {
            repositories(&path.join("modules"), found)?;
            found.push(path);
        } else {
            repositories(&path, found)?;
        }
    }
    Ok(())
}

/// Commits reachable from HEAD, a branch, a tag or a stash of `repo` that neither a remote-tracking ref of it nor
/// any ref of the `main` checkout's repository reaches.
async fn lost_commits(repo: &Path, main: Option<&Path>) -> Result<usize> {
    let refs = ["for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/tags", "refs/stash"];
    let refs = in_repo(repo, &refs, None).await?;
    let mut tips = String::new();
    for (id, name) in refs.lines().filter_map(|line| line.split_once(' ')) {
        tips.push_str(id);
        tips.push('\n');
        if name == "refs/stash" {
            // Older stashes are only in the reflog.
            tips.push_str(&in_repo(repo, &["log", "-g", "--format=%H", "refs/stash", "--"], None).await?);
        }
    }
    match in_repo(repo, &["rev-parse", "--verify", "HEAD"], None).await {
        Ok(head) => tips.push_str(&head),
        // An unborn branch has no commit to lose.
        Err(error) => {
            if in_repo(repo, &["symbolic-ref", "HEAD"], None).await.is_err() {
                return Err(error);
            }
        }
    }
    if tips.is_empty() {
        return Ok(0);
    }
    let unpushed = in_repo(repo, &["rev-list", "--stdin", "--not", "--remotes"], Some(tips.as_bytes())).await?;
    let mut lost: BTreeSet<&str> = unpushed.lines().collect();
    let Some(main) = main.filter(|_| !lost.is_empty()) else { return Ok(lost.len()) };
    let found = in_repo(main, &["cat-file", "--batch-check"], Some(unpushed.as_bytes())).await?;
    let present: Vec<&str> = found.lines().filter_map(|l| l.split_once(" commit ").map(|(id, _)| id)).collect();
    if !present.is_empty() {
        let input = present.join("\n") + "\n";
        let unreachable =
            in_repo(main, &["rev-list", "--stdin", "--not", "--glob=refs/*"], Some(input.as_bytes())).await?;
        let unreachable: BTreeSet<&str> = unreachable.lines().collect();
        for id in present {
            if !unreachable.contains(id) {
                lost.remove(id);
            }
        }
    }
    Ok(lost.len())
}

/// Whether `tree` has submodules, after checking that forcing its removal loses nothing.
pub(crate) async fn check(main: &Path, tree: &Path) -> Result<bool> {
    let shown = tree.display().to_string();
    let cannot = |what: &str, error: GitError| {
        GitError::new(format!("refusing to delete worktree {shown}: cannot check {what} ({error})"))
    };
    let io = |e: std::io::Error| GitError::new(e.to_string());
    let tree_git = git_dir(tree, "--git-dir").await.map_err(|e| cannot("its submodules", e))?;
    let modules = tree_git.join("modules");

    // Repository to submodule path, for those the removal would delete.
    let mut private = BTreeMap::new();
    let mut populated = false;
    let mut pending = vec![String::new()];
    while let Some(parent) = pending.pop() {
        let index = read(&tree.join(&parent), &["ls-files", "--stage", "-z"], None)
            .await
            .map_err(|e| cannot("its submodules", e))?;
        let links: BTreeSet<&str> = index
            .split('\0')
            .filter(|l| l.starts_with("160000 "))
            .filter_map(|l| Some(l.split_once('\t')?.1))
            .collect();
        for link in links {
            let path = if parent.is_empty() { link.to_string() } else { format!("{parent}/{link}") };
            let what = format!("submodule {path}");
            let work = tree.join(&path);
            if path.contains('\u{fffd}') {
                return Err(cannot(&what, GitError::new("its path is not UTF-8")));
            }
            if !work.join(".git").exists() {
                // Git reports nothing about files in a submodule that is not initialized.
                let empty = match std::fs::read_dir(&work) {
                    Ok(mut entries) => entries.next().is_none(),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                    Err(e) => return Err(cannot(&what, io(e))),
                };
                if !empty {
                    return Err(GitError::new(format!(
                        "refusing to delete dirty worktree {shown}: uninitialized submodule {path} contains files; \
                         remove them first"
                    )));
                }
                continue;
            }
            populated = true;
            let status = ["status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=none"];
            let changes = read(&work, &status, None).await.map_err(|e| cannot(&what, e))?.lines().count();
            if changes > 0 {
                return Err(GitError::new(format!(
                    "refusing to delete dirty worktree {shown} ({changes} uncommitted change(s) in submodule {path}); \
                     commit, stash or remove them first"
                )));
            }
            let repo = git_dir(&work, "--git-dir").await.map_err(|e| cannot(&what, e))?;
            if repo.starts_with(tree) || repo.starts_with(&tree_git) {
                private.insert(repo, path.clone());
            }
            pending.push(path);
        }
    }

    // Also the repositories of submodules that are no longer checked out.
    let mut found = Vec::new();
    repositories(&modules, &mut found).map_err(|e| cannot("its submodule repositories", io(e)))?;
    for repo in found {
        let name = repo.strip_prefix(&modules).unwrap_or(&repo).to_string_lossy().replace("/modules/", "/");
        private.entry(repo).or_insert(name);
    }
    if private.is_empty() {
        return Ok(populated);
    }

    let common = git_dir(main, "--git-common-dir").await.map_err(|e| cannot("the main checkout", e))?;
    let mut lost = Vec::new();
    for (repo, path) in &private {
        let absorbed = repo.strip_prefix(&modules).ok().map(|name| common.join("modules").join(name));
        let own = absorbed.filter(|p| p.is_dir()).or_else(|| Some(main.join(path).join(".git")));
        let count = lost_commits(repo, own.as_deref().filter(|p| p.is_dir()))
            .await
            .map_err(|e| cannot(&format!("submodule {path}"), e))?;
        if count > 0 {
            lost.push(format!("{path} ({count} commit(s))"));
        }
    }
    if !lost.is_empty() {
        lost.sort();
        return Err(GitError::new(format!(
            "refusing to delete worktree {shown}: commits that exist only in its submodules would be lost: {}; push \
             them to the submodule's remote first",
            lost.join(", ")
        )));
    }
    Ok(true)
}
