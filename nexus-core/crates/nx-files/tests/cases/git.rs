//! Worktree lifecycle, merge integration, remotes and refusals (`test_git_ops`, `test_git_contract`,
//! `test_worktree_merge`, the worktree tests of `test_workspace` and `test_worktree_cache`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nx_files::{git_ops, workspace, worktree_merge, worktrees};
use serde_json::json;

use crate::{repo, sh};

const ONE: &str = "echo a > a; git add a; git commit -qm one";

#[tokio::test]
async fn worktrees_are_created_listed_and_removed_only_when_clean() {
    let (_t, root) = repo(ONE);
    let made = worktrees::create(&root, "../tree", Some("topic"), None).await.unwrap();
    assert_eq!((&made["created"], &made["branch"]), (&json!(true), &json!("topic")));
    let again = worktrees::create(&root, "../tree", None, None).await.unwrap();
    assert_eq!(again["reused"], true);
    let tree = root.parent().unwrap().join("tree");
    for (path, branch, base) in [
        ("../tree", Some("other"), None),
        ("a", None, None),
        ("../x/y", None, None),
        ("../n", None, Some("main")),
        ("../n", Some("-b"), None),
        ("../n", Some("topic2"), Some("nope")),
    ] {
        assert!(worktrees::create(&root, path, branch, base).await.is_err(), "{path}");
    }
    let listed = worktrees::listing(&root, None, false).await.unwrap();
    assert_eq!(listed["worktrees"].as_array().unwrap().len(), 2);
    assert!(workspace::worktree_text("list", &listed).contains("branch topic · clean"));
    assert_eq!(git_ops::default_worktree(&tree).await.unwrap(), tree);

    std::fs::write(tree.join("dirty"), "d").unwrap();
    let error = worktrees::remove(&root, "../tree").await.unwrap_err();
    assert!(error.message.contains("dirty worktree"), "{error}");
    assert!(worktrees::remove(&root, ".").await.unwrap_err().message.contains("main checkout"));
    assert!(worktrees::remove(&root, "../none").await.is_err());
    std::fs::remove_file(tree.join("dirty")).unwrap();
    sh(&root, "git worktree lock ../tree");
    assert!(worktrees::remove(&root, "../tree").await.unwrap_err().message.contains("locked"));
    sh(&root, "git worktree unlock ../tree");
    worktrees::remove(&root, "../tree").await.unwrap();
    sh(&root, "git rev-parse --verify -q refs/heads/topic");
    assert_eq!(worktrees::start_offer(root.parent().unwrap()).await.unwrap(), json!({"available": false}));
    assert_eq!(worktrees::start_offer(&root).await.unwrap()["dirty"], false);
}

const COMMIT: &str = "git -c user.name=A -c user.email=a@b -c commit.gpgsign=false commit -q";

/// `repo` with submodule `sub` (pushed to `origin`) and a linked worktree `../tree` with it initialized.
fn with_submodule() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (temp, root) = repo(ONE);
    sh(
        &root,
        &format!(
            "git init -q -b main ../origin; cd ../origin; echo s > s; git add s; {COMMIT} -m s; cd ../repo; \
             git -c protocol.file.allow=always submodule --quiet add ../origin sub; {COMMIT} -m sub; \
             git worktree add -q -b topic ../tree; cd ../tree; \
             git -c protocol.file.allow=always submodule --quiet update --init"
        ),
    );
    let tree = root.parent().unwrap().join("tree");
    (temp, root, tree)
}

async fn refusal(root: &std::path::Path, tree: &std::path::Path) -> String {
    let error = worktrees::remove(root, "../tree").await.unwrap_err().message;
    assert!(tree.join("sub/s").is_file(), "{error}");
    error
}

#[tokio::test]
async fn a_clean_worktree_with_a_pushed_submodule_is_removed_and_its_branch_kept() {
    let (_t, root, tree) = with_submodule();
    worktrees::remove(&root, "../tree").await.unwrap();
    assert!(!tree.exists());
    sh(&root, "git rev-parse --verify -q refs/heads/topic");
}

#[tokio::test]
async fn submodule_commits_that_would_be_lost_refuse_the_removal() {
    let (_t, root, tree) = with_submodule();
    // Committed in the superproject too, so the worktree is clean.
    sh(&tree, &format!("cd sub; echo n > n; git add n; {COMMIT} -m n; cd ..; git add sub; {COMMIT} -m bump"));
    let error = refusal(&root, &tree).await;
    assert!(error.contains("would be lost: sub (1 commit(s)); push"), "{error}");

    // Held by a ref of the main checkout's submodule repository, it is not lost.
    sh(&root, "git -C sub fetch -q ../../tree/sub HEAD:refs/heads/kept");
    // A branch and a stash that are not checked out are.
    sh(
        &tree.join("sub"),
        &format!(
            "git checkout -q -b side; echo m > m; git add m; {COMMIT} -m m; git checkout -q --detach HEAD~1; \
             test -z \"$(git status --porcelain)\""
        ),
    );
    let error = refusal(&root, &tree).await;
    assert!(error.contains("sub (1 commit(s))"), "{error}");
    sh(&tree.join("sub"), "git branch -qD side; echo z >> s; git -c user.name=A -c user.email=a@b stash -q");
    assert!(refusal(&root, &tree).await.contains("would be lost: sub ("));
    sh(&tree.join("sub"), "git stash drop -q");
    worktrees::remove(&root, "../tree").await.unwrap();
}

#[tokio::test]
async fn changes_inside_a_submodule_are_dirty_whatever_the_config_says() {
    let (_t, root, tree) = with_submodule();
    sh(&root, "git config submodule.sub.ignore all; git config diff.ignoreSubmodules all");
    std::fs::write(tree.join("sub/s"), "changed").unwrap();
    assert!(refusal(&root, &tree).await.contains("dirty worktree"));
    sh(&tree.join("sub"), "git checkout -q -- s; git config status.showUntrackedFiles no; echo u > untracked");
    let error = refusal(&root, &tree).await;
    assert!(error.contains("dirty worktree"), "{error}");
}

#[tokio::test]
async fn a_cached_status_is_served_until_invalidated() {
    let (_t, root) = repo(ONE);
    let notified = Arc::new(AtomicUsize::new(0));
    let count = notified.clone();
    let notify: worktrees::Notify = (
        "s".into(),
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let dirty =
        async || worktrees::listing(&root, Some(&notify), false).await.unwrap()["worktrees"][0]["dirty"].clone();
    assert_eq!(dirty().await, false);
    std::fs::write(root.join("new"), "n").unwrap();
    assert_eq!(dirty().await, false);
    worktrees::invalidate_event("git.changed", &json!({"source": worktrees::STATUS_SOURCE}));
    worktrees::invalidate_event("files.changed", &json!({"workspace": root}));
    assert_eq!(dirty().await, true);
}

#[tokio::test]
async fn review_and_integrate_without_forcing() {
    let (_t, root) = repo(ONE);
    worktrees::create(&root, "../tree", Some("topic"), None).await.unwrap();
    let tree = root.parent().unwrap().join("tree");
    let empty = worktree_merge::review(&root, &tree, None).await.unwrap();
    assert_eq!(empty["blockers"][0], "the branch has no commits the base lacks");
    sh(&tree, "echo b > b; git add b; git commit -qm two");
    let review = worktree_merge::review(&root, &tree, Some("main")).await.unwrap();
    assert_eq!((&review["ahead"], &review["fast_forward"]), (&json!(1), &json!(true)));
    let head = review["head"].as_str().unwrap();
    let merge = async |head: &str, mode: &str| worktree_merge::integrate(&root, &tree, head, mode, None, None).await;
    assert!(merge(&"0".repeat(40), "ff").await.unwrap_err().message.contains("changed after the review"));
    assert!(merge("abc", "ff").await.is_err() && merge(head, "squash").await.is_err());
    sh(&root, "echo c > c; git add c; git commit -qm three");
    assert!(merge(head, "ff").await.unwrap_err().message.contains("cannot fast-forward"));
    assert_eq!(merge(head, "merge").await.unwrap()["merged"], true);
    worktree_merge::delete_merged_branch(&root, "-x").await.unwrap_err();
    sh(&tree, "echo tree > a; git commit -qam four");
    sh(&root, "echo main > a; git commit -qam five");
    let conflicted = worktree_merge::review(&root, &tree, None).await.unwrap();
    assert_eq!(conflicted["conflicts"], json!(["a"]));
    let head = conflicted["head"].as_str().unwrap();
    assert!(merge(head, "merge").await.unwrap_err().message.starts_with("cannot integrate"));
    sh(&root, "test -z \"$(git status --porcelain)\"");
}

#[tokio::test]
async fn every_subset_stages_and_unstages_back() {
    let (_t, root) = repo("printf '1\\n2\\n3\\n4\\n' > 'é f'; git add -A; git commit -qm one");
    std::fs::write(root.join("é f"), "1\nTWO\n3\n5\n").unwrap();
    let path = json!("é f");
    let diff = git_ops::diff(&root, &root, &path).await.unwrap();
    let changed: Vec<usize> = diff["unstaged"]
        .as_str()
        .unwrap()
        .split('\n')
        .enumerate()
        .skip_while(|(_, l)| !l.starts_with("@@"))
        .filter(|(_, l)| l.starts_with(['+', '-']))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(changed.len(), 4);
    let apply = async |area: &str, op: &str, id: &serde_json::Value, lines: &[usize]| {
        let body = json!({"path": "é f", "area": area, "op": op, "diff_id": id, "lines": lines});
        nx_files::git_patch::patch(&root, &root, &body).await
    };
    for mask in 1..16 {
        let lines: Vec<usize> = (0..4).filter(|i| mask & (1 << i) != 0).map(|i| changed[i]).collect();
        let before = git_ops::diff(&root, &root, &path).await.unwrap();
        apply("unstaged", "stage", &before["unstaged_id"], &lines).await.unwrap();
        let staged = git_ops::diff(&root, &root, &path).await.unwrap();
        let text = staged["staged"].as_str().unwrap();
        let all: Vec<usize> = text
            .split('\n')
            .enumerate()
            .skip_while(|(_, l)| !l.starts_with("@@"))
            .filter(|(_, l)| l.starts_with(['+', '-']))
            .map(|(i, _)| i)
            .collect();
        apply("staged", "unstage", &staged["staged_id"], &all).await.unwrap();
        sh(&root, "git diff --cached --quiet");
    }
    let fresh = git_ops::diff(&root, &root, &path).await.unwrap();
    for bad in [json!([true]), json!([1.0]), json!([0])] {
        let body = json!({"path": "é f", "area": "unstaged", "op": "stage", "diff_id": fresh["unstaged_id"],
                          "lines": bad});
        let error = nx_files::git_patch::patch(&root, &root, &body).await.unwrap_err();
        assert_eq!(error.code, Some("invalid_lines"));
    }
    sh(&root, "git checkout -q .; chmod +x 'é f'; printf 'x' >> 'é f'; printf '\\000' > bin; git add -N bin");
    for (name, code) in [("é f", "mode_change"), ("bin", "binary")] {
        let diff = git_ops::diff(&root, &root, &json!(name)).await.unwrap();
        let body = json!({"path": name, "area": "unstaged", "op": "stage", "diff_id": diff["unstaged_id"],
                          "lines": [6]});
        assert_eq!(nx_files::git_patch::patch(&root, &root, &body).await.unwrap_err().code, Some(code));
    }
}

#[tokio::test]
async fn the_built_in_scan_agrees_with_rg() {
    use nx_files::content_search::{Options, search_with};
    let (_t, root) = repo(
        "mkdir -p d .h; echo 'Ünï needle needles' > d/a.txt; echo needle > .h/x; \
                           echo needle > b.log; echo '*.log' > .gitignore; printf 'needle\\000' > bin; \
                           printf '%0400dneedle\\n' 0 > long; ln -s d/a.txt link",
    );
    let Some(rg) = nx_base::executables::find("rg") else { return };
    for options in [
        Options::default(),
        Options { word: true, case: true, ..Options::default() },
        Options { include: Some("d/**".into()), ..Options::default() },
        Options { exclude: Some("*.txt".into()), ..Options::default() },
        Options { limit: Some(1), ..Options::default() },
    ] {
        let mut a = search_with(&root, "needle", &options, Some(rg.clone())).await.unwrap();
        let b = search_with(&root, "needle", &options, None).await.unwrap();
        assert_eq!((b["engine"].as_str(), a["engine"].as_str()), (Some("python"), Some("rg")));
        a["engine"] = "python".into();
        assert_eq!(a, b, "{options:?}");
    }
    let bad = Options { regex: true, ..Options::default() };
    assert!(search_with(&root, "(", &bad, None).await.unwrap_err().message().starts_with("invalid regular"));
}

#[tokio::test]
async fn remotes_actions_and_the_output_log() {
    let (_t, root) = repo(ONE);
    let base = root.parent().unwrap().to_path_buf();
    sh(&base, "git clone -q --bare repo remote.git; cd repo; git remote add origin ../remote.git");
    let act = async |name: &str, value: &str, fields: serde_json::Value| {
        git_ops::action(&root, &root, name, value, &fields).await
    };
    let proposal = git_ops::status(&root, &root).await.unwrap();
    assert_eq!(proposal["push_upstream"], json!({"remote": "origin", "branch": "main"}));
    assert!(act("push", "", json!({})).await.unwrap_err().message.contains("explicit confirmation"));
    act("push", "origin", json!({})).await.unwrap();
    act("sync", "", json!({})).await.unwrap();
    act("fetch", "", json!({})).await.unwrap();
    act("branch_create", "feature", json!({"from": "HEAD"})).await.unwrap();
    act("switch", "feature", json!({})).await.unwrap();
    act("switch", "main", json!({})).await.unwrap();
    act("branch_delete", "feature", json!({})).await.unwrap();
    sh(&root, "git push -q origin main:remote-only; git fetch -q");
    act("checkout_remote", "remote-only", json!({})).await.unwrap();
    assert!(act("checkout_remote", "remote-only", json!({})).await.unwrap_err().message.contains("already exists"));
    std::fs::write(root.join("a"), "changed").unwrap();
    act("stage_all", "", json!({})).await.unwrap();
    act("commit", "msg", json!({"signoff": true})).await.unwrap();
    act("commit", "", json!({"amend": true})).await.unwrap();
    for message in ["one", "two"] {
        std::fs::write(root.join("a"), message).unwrap();
        act("stash_push", "", json!({"message": message})).await.unwrap();
    }
    let stash = nx_files::git_history::stash(&root, &root).await.unwrap();
    assert_eq!(stash["entries"][1]["message"], "one");
    act("stash_pop", "", json!({"sha": stash["entries"][1]["sha"]})).await.unwrap();
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "one");
    let gone = act("stash_drop", "", json!({"sha": stash["entries"][1]["sha"]})).await;
    assert!(gone.is_err());
    sh(&root, "git config remote.origin.url https://user:secret@invalid.invalid/x; git checkout -q a");
    assert!(act("fetch", "", json!({})).await.is_err());
    let log = git_ops::output(&root, &root).await.unwrap();
    let text = log.to_string();
    assert!(text.contains("git commit -m msg --signoff") && !text.contains("secret"));
    assert!(git_ops::registered(&root, &base).await.is_err());
}
