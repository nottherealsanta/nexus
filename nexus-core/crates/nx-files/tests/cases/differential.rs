//! The same calls on two copies of one repository, answered by Python and by Rust, must match byte for byte.
//! Needs `nexus-core/.venv` (or `NX_PYTHON`) and fails without it; `NX_SKIP_DIFFERENTIAL=1` skips.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use nx_files::{content_search, files, git_history, git_ops, git_patch, worktree_merge, worktrees};
use serde_json::{Value, json};

use crate::{repo, sh};

const SETUP: &str = r#"
printf 'one\ntwo\nthree\nfour\n' > a.txt
printf 'x\r\ny\r\n' > crlf.txt
printf 'caf\351\n' > latin1.txt
printf 'no newline' > tail.txt
printf 'move me\nplease\nnow\n' > old.txt
printf 'gone\n' > gone.txt
mkdir -p src/deep docs 'sp ace'
echo 'fn main() { needle(); Needle(); }' > src/main.rs
echo 'needle_suffix needle' > src/deep/nestedness.rs
echo 'ünï needle ÄNEEDLE' > docs/Straße.md
echo s > 'sp ace/f ü.txt'
printf 'ignored/\n*.log\n' > .gitignore
mkdir ignored; echo i > ignored/x; echo l > a.log
git add -A; GIT_COMMITTER_DATE='2026-01-01T00:00:00Z' git commit -qm first --date='2026-01-01T00:00:00Z'
git branch side
printf 'one\nTWO\nthree\nfour\nfive\n' > a.txt
git mv old.txt new.txt
GIT_COMMITTER_DATE='2026-01-02T00:00:00Z' git commit -qam 'second: rename' --date='2026-01-02T00:00:00Z'
git worktree add -q ../linked side
(cd ../linked; echo side > side.txt; printf 'uno\ntwo\nthree\nfour\n' > a.txt; git add -A;
 GIT_COMMITTER_DATE='2026-01-03T00:00:00Z' git commit -qm side --date='2026-01-03T00:00:00Z')
printf 'zero\none\nTWO\nfour\nfive\nsix\n' > a.txt
printf 'x\r\nY\r\n' > crlf.txt
printf 'caf\351\nmore \351\n' > latin1.txt
printf 'no newline at all' > tail.txt
echo added > added.txt; git add added.txt
git mv src/main.rs src/app.rs
rm gone.txt
printf 'new\nfile\n' > untracked.txt
ln -s a.txt link
printf '\000\001' > bin.dat
"#;

async fn rust(root: &Path, op: &str, a: &[Value]) -> Result<Value, (String, Option<String>)> {
    let text = |i: usize| a[i].as_str().unwrap_or("");
    let file = |e: nx_files::FileError| {
        let code = (e.code().is_some() && !matches!(e.code(), Some("not_text" | "stale_file")))
            .then(|| e.code().unwrap_or("").to_string());
        (e.message().to_string(), code)
    };
    let gitx = |e: nx_files::GitError| (e.message, e.code.map(str::to_string));
    let at = || root.join(text(0)).to_string_lossy().into_owned();
    match op {
        "list_directory" => files::list_directory(root, text(0)).await.map_err(file),
        "git_status" => files::git_status(root).await.map_err(file),
        "git_diff" => files::git_diff(root, text(0)).await.map_err(file),
        "read_file" => files::read_file(root, text(0)).map_err(file),
        "write_file" => files::write_file(root, text(0), text(1), text(2)).map_err(file),
        "mutate_path" => files::mutate_path(root, text(0), text(1), a.get(2).and_then(Value::as_str)).map_err(file),
        "paths_exist" => {
            let names: Vec<String> = serde_json::from_value(a[0].clone()).unwrap();
            Ok(files::paths_exist(root, &names))
        }
        "search" => files::search_files(root, text(0), a[1].as_i64().unwrap(), a[2] == true)
            .await
            .map(|v| v.into())
            .map_err(file),
        "grep" => {
            let flag = |k: &str| a[1][k] == true;
            let word = |k: &str| a[1][k].as_str().map(str::to_string);
            let options = content_search::Options {
                regex: flag("regex"),
                case: flag("case"),
                word: flag("word"),
                include: word("include"),
                exclude: word("exclude"),
                limit: a[1]["limit"].as_i64(),
            };
            content_search::search(root, text(0), &options).await.map_err(file)
        }
        "stat_any" => files::stat_any(&at()).map_err(file),
        "list_any" => files::list_any(&at()).map_err(file),
        "read_any" => files::read_any(&at()).map_err(file),
        "status" => git_ops::status(root, root).await.map_err(gitx),
        "diff" => git_ops::diff(root, root, &a[0]).await.map_err(gitx),
        "index" => git_ops::index(root, root, text(0), &a[1]).await.map_err(gitx),
        "action" => git_ops::action(root, root, text(0), text(1), &a[2]).await.map_err(gitx),
        "discard" => git_ops::discard(root, root, &a[0]).await.map_err(gitx),
        "file" => git_ops::file(root, root, &a[0], &a[1]).await.map_err(gitx),
        "patch" => git_patch::patch(root, root, &a[0]).await.map_err(gitx),
        "log" => git_history::log(root, root, a[0].as_str(), "HEAD", None, Some(&a[1])).await.map_err(gitx),
        "commit" => git_history::commit(root, root, &a[0]).await.map_err(gitx),
        "commit_diff" => git_history::commit_diff(root, root, &a[0], &a[1]).await.map_err(gitx),
        "blame" => git_history::blame(root, root, &a[0]).await.map_err(gitx),
        "stash" => git_history::stash(root, root).await.map_err(gitx),
        "listing" => worktrees::listing(root, None, true).await.map_err(gitx),
        "review" => worktree_merge::review(root, &root.parent().unwrap().join("linked"), None).await.map_err(gitx),
        other => panic!("unknown op {other}"),
    }
}

/// The interpreter to compare with; `None` only when skipping was asked for.
fn python() -> Option<PathBuf> {
    if std::env::var_os("NX_SKIP_DIFFERENTIAL").is_some_and(|v| v == "1") {
        // Written past the test harness's capture, so the skip is always visible.
        let _ = writeln!(std::io::stderr(), "SKIPPED differential comparison: NX_SKIP_DIFFERENTIAL=1");
        return None;
    }
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = std::env::var_os("NX_PYTHON").map_or_else(|| core.join(".venv/bin/python"), PathBuf::from);
    assert!(
        path.exists(),
        "no Python Core to compare with at {}: run `uv sync` in nexus-core, or set NX_PYTHON to an interpreter \
         with its dependencies, or set NX_SKIP_DIFFERENTIAL=1 to skip",
        path.display()
    );
    Some(path)
}

fn ask_python(python: &Path, root: &Path, calls: &Value) -> Vec<Value> {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut child = Command::new(python)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/differential.py"))
        .arg(root)
        .env("PYTHONPATH", core)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(calls.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "python failed");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Replace each copy's own root, and drop clocks and times set by the calls themselves.
fn normal(mut value: Value, root: &Path) -> String {
    fn scrub(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    if key == "mtime" {
                        *item = Value::Null;
                    } else {
                        scrub(item);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(scrub),
            _ => {}
        }
    }
    scrub(&mut value);
    value.to_string().replace(&*root.parent().unwrap().to_string_lossy(), "<R>")
}

async fn compare(python: &Path, setup: &str, calls: Value) {
    let (_a, first) = repo(setup);
    // The second copy is byte for byte the first, so commit ids and diff hashes agree.
    let other = tempfile::tempdir().unwrap();
    let base = nx_files::realpath(other.path());
    sh(first.parent().unwrap(), &format!("cp -Rp repo '{}/repo'", base.display()));
    if first.parent().unwrap().join("linked").exists() {
        sh(first.parent().unwrap(), &format!("cp -Rp linked '{}/linked'", base.display()));
        let linked = base.join("linked").display().to_string();
        // The copy still points at the first repository, and some Git versions then repair that one.
        std::fs::write(base.join("linked/.git"), format!("gitdir: {}/repo/.git/worktrees/linked\n", base.display()))
            .unwrap();
        sh(&base.join("repo"), &format!("git worktree repair '{linked}' >/dev/null 2>&1"));
    }
    let second = base.join("repo");
    let expected = ask_python(python, &first, &calls);
    for (number, call) in calls.as_array().unwrap().iter().enumerate() {
        let (op, args) = (call[0].as_str().unwrap(), call[1].as_array().unwrap());
        let actual = match rust(&second, op, args).await {
            Ok(value) => json!({"ok": value}),
            Err((error, code)) => json!({"error": error, "code": code}),
        };
        assert_eq!(normal(actual, &second), normal(expected[number].clone(), &first), "call {number}: {call}");
    }
}

fn rev(root: &Path, name: &str) -> String {
    let out = Command::new("git").args(["rev-parse", name]).current_dir(root).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn reads_searches_and_history_match_python() {
    let Some(python) = python() else { return };
    // Commit ids are fixed by the dates, names and contents above.
    let (_t, probe) = repo(SETUP);
    let (head, first) = (rev(&probe, "HEAD"), rev(&probe, "HEAD~1"));
    let mut calls = vec![
        json!(["list_directory", [""]]),
        json!(["list_directory", ["src"]]),
        json!(["list_directory", ["../x"]]),
        json!(["list_directory", ["nope"]]),
        json!(["git_status", []]),
        json!(["git_diff", ["a.txt"]]),
        json!(["git_diff", ["/etc"]]),
        json!(["status", []]),
        json!(["listing", []]),
        json!(["review", []]),
        json!(["stash", []]),
        json!(["read_file", ["a.txt"]]),
        json!(["read_file", ["bin.dat"]]),
        json!(["read_file", ["latin1.txt"]]),
        json!(["read_file", ["link"]]),
        json!(["read_file", ["../a.txt"]]),
        json!(["paths_exist", [["a.txt", "src", "link", "nope", "../x", "/etc"]]]),
        json!(["stat_any", ["link"]]),
        json!(["read_any", ["src/app.rs"]]),
        json!(["read_any", ["src"]]),
        json!(["list_any", ["docs"]]),
        json!(["list_any", ["a.txt"]]),
        json!(["log", [null, 10]]),
        json!(["log", ["new.txt", 10]]),
        json!(["log", [null, 0]]),
        json!(["commit", [head]]),
        json!(["commit", [first]]),
        json!(["commit", ["abcdef0"]]),
        json!(["commit_diff", [head, "a.txt"]]),
        json!(["blame", ["a.txt"]]),
        json!(["blame", ["untracked.txt"]]),
        json!(["file", ["a.txt", "HEAD"]]),
        json!(["file", ["a.txt", ":index"]]),
        json!(["file", ["nope", "HEAD"]]),
        json!(["file", ["a.txt", "--x"]]),
    ];
    for path in ["a.txt", "added.txt", "untracked.txt", "gone.txt", "src/app.rs", "latin1.txt", "bin.dat", "tail.txt"] {
        calls.push(json!(["diff", [path]]));
    }
    for query in ["", "a", "main", "nest", "ne", "rs", "sdn", "STRASSE", "spf", "docs/", "txt", "zzz", "snestedness"] {
        calls.push(json!(["search", [query, 30, true]]));
        calls.push(json!(["search", [query, 4, false]]));
    }
    for (query, options) in [
        ("needle", json!({})),
        ("needle", json!({"case": true, "word": true})),
        ("ne+dle\\(", json!({"regex": true})),
        ("needle", json!({"include": "src/**", "exclude": "*.md"})),
        ("needle", json!({"limit": 2})),
    ] {
        calls.push(json!(["grep", [query, options]]));
    }
    compare(&python, SETUP, calls.into()).await;
}

#[tokio::test]
async fn partial_staging_and_mutations_match_python() {
    let Some(python) = python() else { return };
    let (_t, probe) = repo(SETUP);
    let mut calls = Vec::new();
    // Every changed line of each diff on its own, staged and then taken back out.
    for path in ["a.txt", "crlf.txt", "latin1.txt", "tail.txt", "untracked.txt", "gone.txt"] {
        let diff = git_ops::diff(&probe, &probe, &path.into()).await.unwrap();
        let lines: Vec<usize> = diff["unstaged"]
            .as_str()
            .unwrap()
            .split('\n')
            .enumerate()
            .skip_while(|(_, l)| !l.starts_with("@@"))
            .filter(|(_, l)| l.starts_with(['+', '-']))
            .map(|(i, _)| i)
            .collect();
        let picked: Vec<usize> = lines.iter().copied().step_by(2).collect();
        calls.push(json!(["patch", [{"path": path, "area": "unstaged", "op": "stage",
                                     "diff_id": diff["unstaged_id"], "lines": picked}]]));
        calls.push(json!(["diff", [path]]));
    }
    let diff = git_ops::diff(&probe, &probe, &"a.txt".into()).await.unwrap();
    calls.extend([
        json!(["patch", [{"path": "a.txt", "area": "unstaged", "op": "stage", "diff_id": "x", "lines": [1]}]]),
        json!(["patch", [{"path": "a.txt", "area": "staged", "op": "stage", "diff_id": "x", "lines": [1]}]]),
        json!(["patch", [{"path": "a.txt", "area": "unstaged", "op": "discard", "diff_id": diff["unstaged_id"],
                          "lines": [0]}]]),
        json!(["index", ["stage", ["a.txt", "untracked.txt"]]]),
        json!(["index", ["unstage", ["a.txt"]]]),
        json!(["index", ["stage", [".git/config"]]]),
        json!(["index", ["stage", []]]),
        json!(["discard", [["bin.dat", "gone.txt"]]]),
        json!(["discard", [["link"]]]),
        json!(["discard", [["added.txt"]]]),
        json!(["action", ["commit", " ", {}]]),
        json!(["action", ["branch_delete", "nope/..", {}]]),
        json!(["action", ["bogus", "", {}]]),
        json!(["action", ["stash_push", "", {"message": "m", "include_untracked": true}]]),
        json!(["action", ["stash_drop", "", {"sha": "1234567"}]]),
        json!(["write_file", ["src/new.txt", "hi", "new"]]),
        json!(["write_file", ["src/new.txt", "hi", "new"]]),
        json!(["write_file", ["nope/x", "hi", "new"]]),
        json!(["write_file", ["link", "hi", "new"]]),
        json!(["mutate_path", ["duplicate", "src"]]),
        json!(["mutate_path", ["duplicate", "a.txt"]]),
        json!(["mutate_path", ["rename", "a.txt", "src"]]),
        json!(["mutate_path", ["rename", "src/new.txt", "moved.txt"]]),
        json!(["mutate_path", ["create_file", "moved.txt"]]),
        json!(["mutate_path", ["delete", "link"]]),
        json!(["mutate_path", ["delete", "src copy"]]),
        json!(["list_directory", [""]]),
    ]);
    compare(&python, SETUP, calls.into()).await;
}

#[tokio::test]
async fn in_progress_operations_match_python() {
    let Some(python) = python() else { return };
    let base = r#"
at() { export GIT_COMMITTER_DATE="2026-01-0${1}T00:00:00Z" GIT_AUTHOR_DATE="2026-01-0${1}T00:00:00Z"; }
at 1; echo base > f; git add f; git commit -qm base; git checkout -qb side
at 2; echo side > f; git commit -qam side; git checkout -q main
at 3; echo main > f; git commit -qam main
at 4
"#;
    for start in ["git rebase side", "git cherry-pick side", "git revert --no-edit HEAD~1", "git bisect start"] {
        let calls = json!([
            ["status", []],
            ["git_status", []],
            ["diff", ["f"]],
            ["index", ["stage", ["f"]]],
            ["discard", [["f"]]],
            ["action", ["commit", "m", {}]],
            ["action", ["stage_all", "", {}]],
            ["action", ["switch", "side", {}]],
            ["patch", [{"path": "f", "area": "unstaged", "op": "stage", "diff_id": "x", "lines": [1]}]],
        ]);
        compare(&python, &format!("{base}{start} >/dev/null 2>&1 || true"), calls).await;
    }
}

#[tokio::test]
async fn patches_of_whole_file_changes_match_python() {
    let Some(python) = python() else { return };
    let setup = r#"
printf 'one\ntwo\nthree\n' > 'old name'; cp 'old name' gone; printf 'a\nb' > eof; printf '\000a\n' > bin
git add -A; GIT_COMMITTER_DATE='2026-01-01T00:00:00Z' git commit -qm one --date='2026-01-01T00:00:00Z'
git mv 'old name' 'new name'; printf 'one\nTWO\nthree\n' > 'new name'
printf '1\n2\n3\n' > added; git add added; printf '1\nII\n3\n' > added
rm gone; printf 'a\nb\nc\n' > eof; printf '\000b\n' > bin
"#;
    let (_t, probe) = repo(setup);
    let mut calls = vec![json!(["status", []])];
    for (path, area, op) in [
        ("new name", "unstaged", "stage"),
        ("new name", "staged", "unstage"),
        ("added", "unstaged", "discard"),
        ("added", "staged", "unstage"),
        ("gone", "unstaged", "stage"),
        ("gone", "unstaged", "discard"),
        ("eof", "unstaged", "stage"),
        ("eof", "unstaged", "discard"),
        ("bin", "unstaged", "stage"),
    ] {
        // Each patch is made against the untouched copy, so later ones may be refused as stale by both.
        let diff = git_ops::diff(&probe, &probe, &path.into()).await.unwrap();
        let lines: Vec<usize> = diff[area]
            .as_str()
            .unwrap()
            .split('\n')
            .enumerate()
            .skip_while(|(_, l)| !l.starts_with("@@"))
            .filter(|(_, l)| l.starts_with(['+', '-']))
            .map(|(i, _)| i)
            .collect();
        let lines = if lines.is_empty() { vec![0] } else { lines };
        calls.push(json!(["diff", [path]]));
        calls.push(json!(["patch", [{"path": path, "area": area, "op": op,
                                     "diff_id": diff[format!("{area}_id")], "lines": lines}]]));
        calls.push(json!(["diff", [path]]));
    }
    compare(&python, setup, calls.into()).await;
}

#[tokio::test]
async fn conflicts_match_python() {
    let Some(python) = python() else { return };
    let setup = r#"
echo base > f; echo base > g; git add -A; GIT_COMMITTER_DATE='2026-01-01T00:00:00Z' git commit -qm b --date='2026-01-01T00:00:00Z'
git checkout -qb other; echo theirs > f; rm g; git add -A; GIT_COMMITTER_DATE='2026-01-02T00:00:00Z' git commit -qm t --date='2026-01-02T00:00:00Z'
git checkout -q main; echo ours > f; echo changed > g; git add -A; GIT_COMMITTER_DATE='2026-01-03T00:00:00Z' git commit -qm o --date='2026-01-03T00:00:00Z'
git merge other >/dev/null 2>&1 || true
"#;
    let calls = json!([
        ["status", []],
        ["diff", ["f"]],
        ["index", ["stage", ["f"]]],
        ["action", ["resolve", "", {"path": "f", "keep": "working"}]],
        ["action", ["resolve", "", {"path": "f", "keep": "theirs"}]],
        ["action", ["resolve", "", {"path": "g", "keep": "theirs"}]],
        ["action", ["resolve", "", {"path": "g", "keep": "ours"}]],
        ["action", ["commit", "merged", {}]],
    ]);
    // The merge commit's time differs between the two runs, so history is not compared after it.
    let mut calls = calls.as_array().unwrap().clone();
    calls.pop();
    compare(&python, setup, calls.into()).await;
}
