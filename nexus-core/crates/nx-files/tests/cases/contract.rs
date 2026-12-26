//! The Git, patch and worktree refusals of `test_git_ops`, `test_git_contract`, `test_git_patch`,
//! `test_worktree_merge` and `test_workspace`, and the process handling behind them.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nx_files::{GitError, git_history, git_ops, git_patch, proc, worktree_merge, worktrees};
use serde_json::{Value, json};

use crate::{repo, sh};

const BASE: &str = "printf 'base\\n' > base.txt; git add base.txt; git commit -qm initial";

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// The `git show` bytes of one index entry.
fn indexed(root: &Path, path: &str) -> Vec<u8> {
    let out = std::process::Command::new("git").args(["show", &format!(":{path}")]).current_dir(root).output().unwrap();
    out.stdout
}

async fn act(root: &Path, name: &str, value: &str, fields: Value) -> Result<Value, GitError> {
    git_ops::action(root, root, name, value, &fields).await
}

async fn status(root: &Path) -> Value {
    git_ops::status(root, root).await.unwrap()
}

/// Line numbers of the `+` and `-` lines of the hunks whose text satisfies `keep`.
fn changed(diff: &str, keep: impl Fn(&str) -> bool) -> Vec<usize> {
    diff.split('\n')
        .enumerate()
        .skip_while(|(_, l)| !l.starts_with("@@"))
        .filter(|(_, l)| l.starts_with(['+', '-']) && keep(l))
        .map(|(i, _)| i)
        .collect()
}

async fn patch(root: &Path, path: &str, op: &str, keep: impl Fn(&str) -> bool) -> Result<Value, GitError> {
    let area = if op == "unstage" { "staged" } else { "unstaged" };
    let diff = git_ops::diff(root, root, &json!(path)).await.unwrap();
    let lines = changed(diff[area].as_str().unwrap(), keep);
    let body = json!({"path": path, "area": area, "op": op, "diff_id": diff[format!("{area}_id")], "lines": lines});
    git_patch::patch(root, root, &body).await
}

#[tokio::test]
async fn replaced_names_never_reach_the_literal_file() {
    let (_t, root) = repo(BASE);
    let literal = "bad\u{FFFD}";
    fs::write(root.join(literal), "literal\n").unwrap();
    // An index entry whose name is not UTF-8 is shown with the same replacement character, on any filesystem.
    sh(
        &root,
        "git add -A; git commit -qm l; blob=$(git rev-parse HEAD:base.txt); \
               printf '100644 %s\\tbad\\377\\n' $blob | git update-index --index-info",
    );
    fs::write(root.join(literal), "literal changed\n").unwrap();
    let shown = status(&root).await;
    let same = shown["changes"].as_array().unwrap().iter().filter(|c| c["path"] == literal).count();
    assert_eq!(same, 2, "{shown}");
    let paths = json!([literal]);
    let refused = |error: GitError| assert!(error.message.contains("U+FFFD"), "{error}");
    for action in ["stage", "unstage"] {
        refused(git_ops::index(&root, &root, action, &paths).await.unwrap_err());
    }
    refused(git_ops::discard(&root, &root, &paths).await.unwrap_err());
    refused(patch(&root, literal, "stage", |_| true).await.unwrap_err());
    refused(act(&root, "resolve", "", json!({"path": literal, "keep": "delete"})).await.unwrap_err());
    refused(act(&root, "branch_delete_force", literal, json!({})).await.unwrap_err());
    refused(worktrees::create(&root, "../tree\u{FFFD}", Some("t"), None).await.unwrap_err());
    sh(&root, "git worktree add -q '../kept\u{FFFD}' -b kept");
    refused(worktrees::remove(&root, "../kept\u{FFFD}").await.unwrap_err());
    let kept = root.parent().unwrap().join("kept\u{FFFD}");
    refused(git_ops::index(&root, &kept, "stage", &json!(["base.txt"])).await.unwrap_err());
    assert_eq!(read(&root.join(literal)), "literal changed\n");
    assert_eq!(indexed(&root, literal), b"literal\n");
    assert!(kept.is_dir());
}

#[tokio::test]
async fn paths_stay_literal_and_inside_registered_checkouts() {
    let (_t, root) = repo(BASE);
    let other = root.parent().unwrap().join("other");
    sh(
        &root,
        "mkdir ../other && git init -q ../other; git worktree add -q ../linked -b branch; mkdir sub ../linked/sub",
    );
    fs::write(root.join("[literal]"), "new\n").unwrap();
    fs::write(root.join("l"), "other\n").unwrap();
    let staged = git_ops::index(&root, &root, "stage", &json!(["[literal]"])).await.unwrap();
    let of = |name: &str| staged["changes"].as_array().unwrap().iter().find(|c| c["path"] == name).unwrap().clone();
    assert_eq!((&of("[literal]")["staged"], &of("l")["staged"]), (&json!(true), &json!(false)));
    let registered = |e: GitError| assert!(e.message.contains("registered"), "{e}");
    registered(git_ops::index(&root, &other, "stage", &json!(["x"])).await.unwrap_err());
    registered(git_ops::status(&root, &root.parent().unwrap().join("linked/sub")).await.unwrap_err());
    for path in ["../other", "/tmp/file", ".git/config", "a/.git/x", "", ".", "a\\b"] {
        for result in [
            git_ops::index(&root, &root, "stage", &json!([path])).await,
            git_ops::discard(&root, &root, &json!([path])).await,
            git_ops::diff(&root, &root, &json!(path)).await,
            git_ops::file(&root, &root, &json!(path), &json!("HEAD")).await,
        ] {
            assert!(result.is_err(), "{path}");
        }
    }
    assert_eq!(git_ops::default_worktree(&root.join("sub")).await.unwrap(), root);
}

#[tokio::test]
async fn discard_deletes_only_regular_untracked_files() {
    let (_t, root) = repo(BASE);
    let outside = root.parent().unwrap().join("outside");
    fs::write(&outside, "safe\n").unwrap();
    symlink(&outside, root.join("link")).unwrap();
    fs::write(root.join("new"), "untracked\n").unwrap();
    fs::write(root.join("base.txt"), "changed\n").unwrap();
    // A refused path leaves the others as they were.
    let error = git_ops::discard(&root, &root, &json!(["base.txt", "new", "link"])).await.unwrap_err();
    assert!(error.message.contains("regular"), "{error}");
    assert_eq!((read(&root.join("base.txt")).as_str(), root.join("new").exists()), ("changed\n", true));
    git_ops::discard(&root, &root, &json!(["base.txt", "new"])).await.unwrap();
    assert_eq!((read(&root.join("base.txt")).as_str(), root.join("new").exists()), ("base\n", false));
    assert!(root.join("link").is_symlink() && read(&outside) == "safe\n");
}

#[tokio::test]
async fn in_progress_operations_are_named_and_refuse_changes() {
    let (_t, root) = repo(
        "echo base > f; git add f; git commit -qm base; git checkout -qb side; echo side > f; git commit -qam side; \
         git checkout -q main; echo main > f; git commit -qam main",
    );
    let terminal = "finish or abort it in a terminal before";
    for (start, stop, name) in [
        ("git rebase side", "git rebase --abort", "rebase"),
        ("git cherry-pick side", "git cherry-pick --abort", "cherry-pick"),
        ("git revert --no-edit side", "git revert --abort", "revert"),
        ("git bisect start", "git bisect reset", "bisect"),
    ] {
        sh(&root, &format!("{start} >/dev/null 2>&1 || true"));
        assert_eq!(status(&root).await["operation"], name);
        let index = git_ops::index(&root, &root, "stage", &json!(["f"])).await.unwrap_err();
        let expected = if name == "rebase" { "rebase in progress" } else { "Git operation in progress" };
        assert!(index.message.starts_with(expected), "{name}: {index}");
        let commit = act(&root, "commit", "m", json!({})).await.unwrap_err();
        assert!(commit.message.starts_with(&format!("{name} in progress; {terminal} committing")), "{commit}");
        for action in ["pull", "switch", "stash_push", "stage_all"] {
            assert!(act(&root, action, "side", json!({})).await.is_err(), "{name} {action}");
        }
        assert!(git_ops::discard(&root, &root, &json!(["f"])).await.is_err());
        sh(&root, stop);
        assert_eq!(status(&root).await["operation"], Value::Null);
    }
    // A merge may be committed once resolved, with both parents.
    sh(&root, "git merge side >/dev/null 2>&1 || true");
    assert_eq!(status(&root).await["conflicts"], json!([{"path": "f", "code": "UU"}]));
    assert!(act(&root, "commit", "m", json!({})).await.unwrap_err().message.contains("unmerged"));
    let markers = act(&root, "resolve", "", json!({"path": "f", "keep": "working"})).await.unwrap_err();
    assert_eq!((markers.code, markers.status), (Some("markers_left"), 409));
    for (keep, content) in [("ours", "main\n"), ("theirs", "side\n"), ("working", "resolved\n")] {
        sh(&root, "git merge --abort; git merge side >/dev/null 2>&1 || true");
        if keep == "working" {
            fs::write(root.join("f"), content).unwrap();
        }
        let done = act(&root, "resolve", "", json!({"path": "f", "keep": keep})).await.unwrap();
        assert_eq!(done["status"]["conflicts"], json!([]));
        assert_eq!(indexed(&root, "f"), content.as_bytes());
    }
    act(&root, "commit", "merged", json!({})).await.unwrap();
    sh(&root, "test $(git rev-list --parents -n1 HEAD | wc -w) = 3");
    for (path, keep, message) in [("f", "ours", "not conflicted"), ("f", "bad", "keep must be")] {
        let error = act(&root, "resolve", "", json!({"path": path, "keep": keep})).await.unwrap_err();
        assert!(error.message.contains(message), "{error}");
    }
}

#[tokio::test]
async fn patches_of_added_deleted_renamed_and_unterminated_files() {
    let (_t, root) = repo(
        "printf 'a\\nb' > eof; printf 'one\\ntwo\\nthree\\n' > gone; cp gone 'old name'; \
         printf 'x\\r\\ny\\r\\n' > crlf; git add -A; git commit -qm one",
    );
    fs::write(root.join("eof"), "a\nb\nc\n").unwrap();
    patch(&root, "eof", "stage", |l| l == "+c").await.unwrap();
    assert_eq!(indexed(&root, "eof"), b"a\nb\nc\n");
    sh(&root, "git reset -q");
    fs::write(root.join("eof"), "a\n").unwrap();
    patch(&root, "eof", "stage", |l| l == "-b").await.unwrap();
    assert_eq!(indexed(&root, "eof"), b"a\n");

    fs::write(root.join("crlf"), "x\r\nY\r\n").unwrap();
    patch(&root, "crlf", "stage", |_| true).await.unwrap();
    assert_eq!(indexed(&root, "crlf"), b"x\r\nY\r\n");

    fs::write(root.join("added"), "1\n2\n").unwrap();
    patch(&root, "added", "stage", |l| l == "+2").await.unwrap();
    assert_eq!(indexed(&root, "added"), b"2\n");
    patch(&root, "added", "unstage", |_| true).await.unwrap();
    assert_eq!(status(&root).await["changes"].as_array().unwrap().iter().filter(|c| c["staged"] == true).count(), 2);

    fs::remove_file(root.join("gone")).unwrap();
    patch(&root, "gone", "stage", |l| l == "-two").await.unwrap();
    assert_eq!(indexed(&root, "gone"), b"one\nthree\n");

    sh(&root, "git mv 'old name' 'new name'");
    fs::write(root.join("new name"), "one\nTWO\nthree\n").unwrap();
    patch(&root, "new name", "stage", |_| true).await.unwrap();
    assert_eq!(indexed(&root, "new name"), b"one\nTWO\nthree\n");
    patch(&root, "new name", "unstage", |_| true).await.unwrap();
    // By its new name alone the staged side of a rename is the whole new file.
    assert!(indexed(&root, "new name").is_empty());
}

#[tokio::test]
async fn partial_patches_keep_bytes_that_are_not_utf8_and_refuse_stale_diffs() {
    let (before, after): (&[u8], &[u8]) = (b"caf\xe9\none\ntwo\nna\xefve\n", b"caf\xe9\nONE\ntwo\nna\xefve \xe0\n");
    for op in ["stage", "unstage", "discard"] {
        let (_t, root) = repo("printf 'caf\\351\\none\\ntwo\\nna\\357ve\\n' > latin1; git add -A; git commit -qm one");
        fs::write(root.join("latin1"), after).unwrap();
        if op == "unstage" {
            sh(&root, "git add latin1");
        }
        patch(&root, "latin1", op, |l| l[1..].starts_with("na")).await.unwrap();
        let (index, tree) = (indexed(&root, "latin1"), fs::read(root.join("latin1")).unwrap());
        let expected: (&[u8], &[u8]) = match op {
            "stage" => (b"caf\xe9\none\ntwo\nna\xefve \xe0\n", after),
            "unstage" => (b"caf\xe9\nONE\ntwo\nna\xefve\n", after),
            _ => (before, b"caf\xe9\nONE\ntwo\nna\xefve\n"),
        };
        assert_eq!((index.as_slice(), tree.as_slice()), expected, "{op}");
    }
    let (_t, root) = repo("echo one > f; git add f; git commit -qm one; echo two > f");
    let diff = git_ops::diff(&root, &root, &json!("f")).await.unwrap();
    let body = |lines: &[usize], id: &Value| {
        json!({"path": "f", "area": "unstaged", "op": "discard",
                                                    "diff_id": id, "lines": lines})
    };
    let lines = changed(diff["unstaged"].as_str().unwrap(), |_| true);
    fs::write(root.join("f"), "three\n").unwrap();
    let stale = git_patch::patch(&root, &root, &body(&lines, &diff["unstaged_id"])).await.unwrap_err();
    assert_eq!((stale.code, stale.status), (Some("stale_diff"), 409));
    let diff = git_ops::diff(&root, &root, &json!("f")).await.unwrap();
    for bad in [vec![0], [lines.clone(), vec![2]].concat()] {
        let error = git_patch::patch(&root, &root, &body(&bad, &diff["unstaged_id"])).await.unwrap_err();
        assert_eq!(error.code, Some("invalid_lines"), "{bad:?}");
    }
    assert_eq!(read(&root.join("f")), "three\n");
}

#[tokio::test]
async fn status_counts_upstream_stash_detached_and_omitted_rows() {
    let (_t, root) = repo(BASE);
    sh(
        &root,
        "git init -q --bare -b main ../remote.git; git remote add origin ../remote.git; git push -qu origin main; \
               git clone -q ../remote.git ../peer; cd ../peer; echo r > r; git add r; git commit -qm r; git push -q",
    );
    sh(
        &root,
        "echo l > l; git add l; git commit -qm l; git fetch -q; printf 'base\\ns\\n' > base.txt; git add base.txt; \
               printf 'base\\ns\\nu\\n' > base.txt",
    );
    let found = status(&root).await;
    assert_eq!((&found["ahead"], &found["behind"], &found["upstream"]), (&json!(1), &json!(1), &json!("origin/main")));
    let change = &found["changes"][0];
    assert_eq!(
        (&change["status"], &change["staged_added"], &change["unstaged_added"], &change["added"]),
        (&json!("MM"), &json!(1), &json!(1), &json!(2))
    );
    sh(&root, "git stash push -qm one; git checkout -q --detach");
    let found = status(&root).await;
    assert_eq!(
        (&found["stash_count"], &found["head"]["detached"], &found["upstream"], &found["ahead"]),
        (&json!(1), &json!(true), &Value::Null, &Value::Null)
    );
    sh(&root, "git mv base.txt \"$(printf 'new\\nname')\"");
    let change = status(&root).await["changes"][0].clone();
    assert_eq!(
        (&change["path"], &change["old_path"], &change["status"]),
        (&json!("new\nname"), &json!("base.txt"), &json!("R "))
    );
    for i in 0..10_001 {
        fs::write(root.join(format!("f{i}")), "").unwrap();
    }
    let found = status(&root).await;
    assert_eq!((found["changes"].as_array().unwrap().len(), &found["changes_omitted"]), (10_000, &json!(2)));
}

#[tokio::test]
async fn an_unborn_checkout_stages_and_bad_refs_and_options_are_refused() {
    let (_t, root) = repo("echo first > new");
    git_ops::index(&root, &root, "stage", &json!(["new"])).await.unwrap();
    let done = git_ops::index(&root, &root, "unstage", &json!(["new"])).await.unwrap();
    assert_eq!(done["changes"][0]["status"], "??");
    sh(&root, "git add new; git commit -qm one; printf 'a\\000' > bin; git add bin; git commit -qm bin; git tag v1");
    fs::write(root.join("big"), "x".repeat(git_ops::FILE_LIMIT as usize + 1)).unwrap();
    let big = git_ops::diff(&root, &root, &json!("big")).await.unwrap();
    assert!(big["unstaged_clipped"] == true && big["unstaged"].as_str().unwrap().len() <= git_ops::DIFF_LIMIT);
    let binary = git_ops::diff(&root, &root, &json!("bin")).await.unwrap();
    assert_eq!(binary["unstaged"], "");
    sh(&root, "git add big; git commit -qm big");
    let file = async |path: &str, reference: &str| git_ops::file(&root, &root, &json!(path), &json!(reference)).await;
    for (path, reference, reason) in
        [("big", "HEAD", "too_large"), ("bin", "v1", "binary"), ("no", ":index", "not_found")]
    {
        assert_eq!(file(path, reference).await.unwrap()["reason"], reason, "{path}");
    }
    for bad in ["--output=/tmp/pwn", "-p", "bad ref", "refs/heads/../escape", "HEAD\n-x", ":", "", "HEAD:new"] {
        assert!(file("new", bad).await.is_err(), "{bad}");
        assert!(git_history::commit(&root, &root, &json!(bad)).await.is_err(), "{bad}");
        if !bad.is_empty() {
            assert!(git_history::log(&root, &root, None, bad, None, None).await.is_err(), "{bad}");
            assert!(act(&root, "create", "from-bad", json!({"from": bad})).await.is_err(), "{bad}");
        }
    }
    for bad in ["--detach", "@{-1}", "bad..branch", "refs/heads/../escape", "-x"] {
        assert!(act(&root, "switch", bad, json!({})).await.is_err(), "{bad}");
    }
    assert!(git_history::log(&root, &root, Some("../escape"), "HEAD", None, None).await.is_err());
    assert!(git_history::log(&root, &root, None, "HEAD", None, Some(&json!(501))).await.is_err());
    assert!(git_history::commit(&root, &root, &json!("deadbeef")).await.is_err());
    assert!(git_history::commit_diff(&root, &root, &json!("HEAD"), &json!("new")).await.is_err());
    sh(&root, "git checkout -qb unmerged; echo u > u; git add u; git commit -qm u; git checkout -q main");
    let error = act(&root, "branch_delete", "unmerged", json!({})).await.unwrap_err();
    assert!(error.message.contains("not fully merged"), "{error}");
}

#[tokio::test]
async fn history_follows_renames_clips_and_reads_without_touching_the_index() {
    let (_t, root) = repo(
        "printf 'one\\ntwo\\nthree\\nfour\\nfive\\n' > old; git add old; git commit -qm add; git mv old new; \
         printf 'one\\nTWO\\nthree\\nfour\\nfive\\n' > new; git commit -qam 'rename and edit' -m 'body 1'; \
         git checkout -qb side; echo s > side; git add side; git commit -qm side; git checkout -q main; \
         echo m > m; git add m; git commit -qm m; git merge -q --no-ff -m merge side; \
         i=0; while [ $i -lt 6000 ]; do printf '%0200d\\n' 0; i=$((i+1)); done > large; git add large; \
         git commit -qm large; git config diff.external false; echo changed >> new",
    );
    let index = || fs::metadata(root.join(".git/index")).unwrap().modified().unwrap();
    let before = index();
    let value = |v: Value| v;
    let sha = async |name: &str| {
        let log = git_history::log(&root, &root, None, name, None, Some(&value(json!(1)))).await.unwrap();
        log["commits"][0]["sha"].clone()
    };
    let (large, merge, renamed) = (sha("HEAD").await, sha("HEAD~1").await, sha("side~1").await);
    let page = git_history::log(&root, &root, None, "HEAD", None, Some(&json!(1))).await.unwrap();
    assert_eq!(page["more"], true);
    let followed = git_history::log(&root, &root, Some("new"), "HEAD", None, None).await.unwrap();
    let subjects: Vec<&Value> = followed["commits"].as_array().unwrap().iter().map(|c| &c["subject"]).collect();
    assert_eq!(subjects, ["rename and edit", "add"]);
    let detail = git_history::commit(&root, &root, &renamed).await.unwrap();
    assert_eq!(detail["commit"]["body"], "body 1");
    let file = &detail["files"][0];
    assert_eq!(
        (&file["path"], &file["old_path"], &file["added"], &file["removed"]),
        (&json!("new"), &json!("old"), &json!(1), &json!(1))
    );
    let merged = git_history::commit(&root, &root, &merge).await.unwrap();
    assert_eq!(merged["files"].as_array().unwrap().len(), 1);
    assert_eq!((&merged["files"][0]["path"], &merged["files"][0]["status"]), (&json!("side"), &json!("A")));
    let clipped = git_history::commit_diff(&root, &root, &large, &json!("large")).await.unwrap();
    assert!(clipped["clipped"] == true && clipped["diff"].as_str().unwrap().len() <= git_ops::DIFF_LIMIT);
    assert!(git_history::commit_diff(&root, &root, &large, &json!("../escape")).await.is_err());
    status(&root).await;
    git_ops::diff(&root, &root, &json!("new")).await.unwrap();
    git_history::blame(&root, &root, &json!("new")).await.unwrap();
    assert_eq!(index(), before);
    assert_eq!(git_ops::output(&root, &root).await.unwrap()["entries"], json!([]), "reads are not recorded");
}

#[tokio::test]
async fn sync_reports_the_failed_part_and_each_worktree_keeps_100_commands() {
    let (_t, root) = repo(BASE);
    sh(
        &root,
        "git init -q --bare -b main ../remote.git; git remote add origin ../remote.git; git push -qu origin main; \
               git config remote.origin.pushurl http://user:secret@127.0.0.1:1/r.git; \
               git worktree add -q ../linked -b linked",
    );
    let error = act(&root, "sync", "", json!({})).await.unwrap_err();
    assert!(error.message.starts_with("sync push failed"), "{error}");
    let entries = git_ops::output(&root, &root).await.unwrap()["entries"].clone();
    assert!(!entries.to_string().contains("secret"));
    assert_eq!(entries.as_array().unwrap().len(), 2);
    sh(
        &root,
        "git config --unset remote.origin.pushurl; echo l > l; git add l; git commit -qm l; \
               git clone -q ../remote.git ../peer; cd ../peer; echo r > r; git add r; git commit -qm r; git push -q",
    );
    let error = act(&root, "sync", "", json!({})).await.unwrap_err();
    assert!(error.message.starts_with("sync pull failed"), "{error}");
    let error = act(&root, "pull", "", json!({})).await.unwrap_err();
    assert!(error.message.contains("fast-forward") && !root.join("r").exists(), "{error}");
    let linked = root.parent().unwrap().join("linked");
    assert_eq!(git_ops::output(&root, &linked).await.unwrap()["entries"], json!([]));
    for i in 0..101 {
        let action = if i % 2 == 0 { "stage" } else { "unstage" };
        git_ops::index(&root, &linked, action, &json!(["base.txt"])).await.unwrap();
    }
    assert_eq!(git_ops::output(&root, &linked).await.unwrap()["entries"].as_array().unwrap().len(), 100);
}

#[tokio::test]
async fn worktrees_refuse_bad_targets_and_reviews_report_blockers() {
    let (_t, root) = repo(BASE);
    let base = root.parent().unwrap().to_path_buf();
    fs::create_dir(base.join("occupied")).unwrap();
    fs::write(base.join("occupied/keep"), "keep").unwrap();
    for (path, branch, from, message) in [
        ("../occupied", None, None, "already exists"),
        ("../bad", Some("-bad"), None, "invalid branch"),
        ("../base", Some("new"), Some("no-such-ref"), "not a commit or branch"),
    ] {
        let error = worktrees::create(&root, path, branch, from).await.unwrap_err();
        assert!(error.message.contains(message), "{error}");
    }
    let error = worktrees::remove(&root, "../occupied").await.unwrap_err();
    assert!(error.message.contains("not a registered worktree"), "{error}");
    assert_eq!(read(&base.join("occupied/keep")), "keep");
    let error = worktrees::listing(&base, None, false).await.unwrap_err();
    assert!(error.message.contains("not inside a Git repository"), "{error}");

    let unusual = "quoted \"\u{20ac}\npath";
    worktrees::create(&root, &format!("../{unusual}"), Some("feature"), None).await.unwrap();
    let tree = base.join(unusual);
    let listed = worktrees::listing(&root, None, false).await.unwrap();
    assert_eq!(listed["worktrees"][1]["path"], json!(tree));
    // The cached listing still says clean; the model's listing and a removal read now.
    fs::write(tree.join("scratch"), "s").unwrap();
    assert_eq!(worktrees::listing(&root, None, false).await.unwrap()["worktrees"][1]["dirty"], false);
    assert_eq!(worktrees::listing(&root, None, true).await.unwrap()["worktrees"][1]["dirty"], true);
    assert!(worktrees::remove(&root, &format!("../{unusual}")).await.unwrap_err().message.contains("dirty"));

    fs::write(root.join("scratch"), "s").unwrap();
    sh(&root, "git rev-parse HEAD > .git/MERGE_HEAD");
    let review = worktree_merge::review(&root, &tree, None).await.unwrap();
    let blockers = review["blockers"].to_string();
    for expected in ["worktree has 1 uncommitted", "base checkout has 1 uncommitted", "Git operation in progress"] {
        assert!(blockers.contains(expected), "{blockers}");
    }
    assert!(worktree_merge::review(&root, &root, None).await.unwrap_err().message.contains("main checkout"));
    assert!(worktree_merge::review(&root, &base, None).await.unwrap_err().message.contains("not a registered"));
    fs::remove_file(tree.join("scratch")).unwrap();
    sh(&root, "rm .git/MERGE_HEAD scratch");
    sh(&tree, "echo one > new; git add new; git commit -qm 'add new'");
    let review = worktree_merge::review(&root, &tree, None).await.unwrap();
    assert_eq!(review["files"], json!([{"path": "new", "status": "A", "added": 1, "deleted": 0}]));
    assert_eq!(review["commits"][0]["subject"], "add new");
}

#[tokio::test]
async fn blame_ranges_and_clip_and_stashes_by_sha() {
    let (_t, root) = repo(
        "printf 'one\\ntwo\\n' > f; git add f; git commit -qm one; echo three >> f; \
                           yes '' | head -60000 > long; git add long; git commit -qm long f long",
    );
    fs::write(root.join("f"), "one\ntwo\nthree\nworking\n").unwrap();
    let blame = git_history::blame(&root, &root, &json!("f")).await.unwrap();
    let ranges = blame["ranges"].as_array().unwrap();
    assert_eq!(ranges.len(), 3, "{blame}");
    assert_eq!((&ranges[2]["start"], &ranges[2]["count"], &ranges[2]["sha"]), (&json!(4), &json!(1), &Value::Null));
    assert_eq!(blame["clipped"], false);
    assert_eq!(git_history::blame(&root, &root, &json!("long")).await.unwrap()["clipped"], true);
    assert!(git_history::blame(&root, &root, &json!("../escape")).await.is_err());

    act(&root, "stash_push", "", json!({"message": "work"})).await.unwrap();
    let entry = git_history::stash(&root, &root).await.unwrap()["entries"][0].clone();
    assert_eq!((&entry["message"], &entry["branch"], &entry["index"]), (&json!("work"), &json!("main"), &json!(0)));
    act(&root, "stash_apply", "", json!({"sha": entry["sha"]})).await.unwrap();
    assert!(read(&root.join("f")).ends_with("working\n"));
    act(&root, "stash_drop", "", json!({"sha": entry["sha"]})).await.unwrap();
    let stale = act(&root, "stash_pop", "", json!({"sha": entry["sha"]})).await.unwrap_err();
    assert_eq!((stale.code, stale.status), (Some("stale_stash"), 409));
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn pid_in(file: &Path) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(pid) = fs::read_to_string(file).ok().and_then(|t| t.strip_suffix('\n')?.parse().ok()) {
            return pid;
        }
        assert!(Instant::now() < deadline, "the child did not start");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} outlived its command");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn cancel_and_timeout_kill_the_whole_process_group() {
    let (_t, root) = repo("true");
    let file: PathBuf = root.join("pid");
    // Git runs the alias in a shell, which starts a grandchild of its own.
    let alias = "alias.hang=!sleep 30 & echo $! > pid; wait";
    let args = ["-c", alias, "hang"];
    for checked in [true, false] {
        let _ = fs::remove_file(&file);
        let pid = tokio::select! {
            _ = async {
                if checked { worktrees::git(&args, &root).await.map(drop) }
                else { worktrees::git_ok(&args, &root).await.map(drop) }
            } => panic!("the command ended"),
            pid = pid_in(&file) => pid,
        };
        gone(pid).await;
    }
    let _ = fs::remove_file(&file);
    let limits = proc::Limits { timeout: Duration::from_millis(500), ..proc::Limits::default() };
    let command = proc::git_command(&proc::os_args(&args), &root);
    assert!(matches!(proc::run(command, None, limits, |_| true).await, Err(proc::ProcError::Timeout)));
    gone(pid_in(&file).await).await;
}
