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
    for (path, branch, base) in [("../tree", Some("other"), None), ("a", None, None), ("../x/y", None, None),
                                 ("../n", None, Some("main")), ("../n", Some("-b"), None),
                                 ("../n", Some("topic2"), Some("nope"))] {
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

#[tokio::test]
async fn a_cached_status_is_served_until_invalidated() {
    let (_t, root) = repo(ONE);
    let notified = Arc::new(AtomicUsize::new(0));
    let count = notified.clone();
    let notify: worktrees::Notify = ("s".into(), Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    let dirty = async || worktrees::listing(&root, Some(&notify), false).await.unwrap()["worktrees"][0]["dirty"].clone();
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
    let merge = async |head: &str, mode: &str| {
        worktree_merge::integrate(&root, &tree, head, mode, None, None).await
    };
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
