//! Confinement, symlinks, protected roots, special files, size caps and names that are not UTF-8, for files.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nx_files::content_search::{MAX_LINE_TEXT, MAX_MATCHES, Options, search_with};
use nx_files::files::{self, mutate_any_with, mutate_path, mutate_path_with};
use nx_files::{FileError, file_watch::FileWatches, fs_api, recent_files};
use serde_json::{Value, json};

use crate::{repo, sh};

fn temp() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = nx_files::realpath(temp.path());
    (temp, root)
}

fn code(result: Result<Value, FileError>) -> &'static str {
    result.unwrap_err().code().unwrap_or("value")
}

/// A file literally named with U+FFFD must never be reached through a name that may only be how another is shown.
#[test]
fn replaced_names_are_refused_by_every_change() {
    use std::os::unix::ffi::OsStrExt;
    let (_t, root) = temp();
    let literal = "bad\u{FFFD}";
    fs::write(root.join(literal), "literal").unwrap();
    fs::create_dir(root.join("dir\u{FFFD}")).unwrap();
    fs::write(root.join("plain"), "plain").unwrap();
    // Linux can hold the other file; macOS refuses to create it.
    let _ = fs::write(root.join(std::ffi::OsStr::from_bytes(b"bad\xff")), "other");
    let never = |_: &Path| -> Result<(), String> { panic!("trashed a replaced name") };
    let revision = files::read_file(&root, literal).unwrap()["revision"].as_str().unwrap().to_string();
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    let refused = |error: FileError| assert!(error.message().contains("U+FFFD"), "{}", error.message());

    refused(files::write_file(&root, literal, "x", &revision).unwrap_err());
    refused(files::write_file(&root, "dir\u{FFFD}/new", "x", "new").unwrap_err());
    refused(files::write_any(&at(literal), "x", &revision).unwrap_err());
    for action in ["delete", "rename", "duplicate", "trash"] {
        refused(mutate_path_with(&root, action, literal, Some("moved"), &never).unwrap_err());
    }
    for action in ["create_file", "create_dir"] {
        refused(mutate_path_with(&root, action, "dir\u{FFFD}/n", None, &never).unwrap_err());
    }
    refused(mutate_path_with(&root, "rename", "plain", Some(literal), &never).unwrap_err());
    for action in ["rename", "duplicate", "trash"] {
        refused(mutate_any_with(action, &at(literal), Some(&at("moved")), &[], &never).unwrap_err());
    }
    refused(mutate_any_with("rename", &at("plain"), Some(&at("dir\u{FFFD}/p")), &[], &never).unwrap_err());
    assert_eq!(fs::read_to_string(root.join(literal)).unwrap(), "literal");
    assert_eq!(fs::read_dir(root.join("dir\u{FFFD}")).unwrap().count(), 0);
    assert!(root.join("plain").exists() && !root.join("moved").exists());
}

#[test]
fn a_duplicate_that_fails_leaves_nothing_and_respects_the_byte_limit() {
    let (_t, root) = temp();
    sh(&root, "mkdir broken big; echo a > broken/a; echo b > broken/locked; chmod 000 broken/locked");
    assert!(mutate_path(&root, "duplicate", "broken", None).is_err());
    assert!(!root.join("broken copy").exists());
    // A sparse file: the limit is on sizes, so nothing is read.
    fs::File::create(root.join("big/data")).unwrap().set_len(files::MAX_DUPLICATE_BYTES + 1).unwrap();
    assert_eq!(mutate_path(&root, "duplicate", "big", None).unwrap_err().code(), Some("too_large"));
    assert!(!root.join("big copy").exists());
    sh(&root, "mkfifo p; mkdir piped; mkfifo piped/p; chmod 600 broken/locked");
    assert!(mutate_path(&root, "duplicate", "p", None).is_err());
    assert!(mutate_path(&root, "duplicate", "piped", None).is_err());
    assert!(!root.join("piped copy").exists());
}

#[test]
fn protected_folders_hold_under_other_spellings_and_trashed_links_keep_their_target() {
    let (_t, root) = temp();
    sh(&root, "mkdir -p Proj bin; echo k > Proj/keep; ln -s Proj link");
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    let protected = vec![root.join("Proj")];
    let never = |_: &Path| -> Result<(), String> { panic!("trashed a protected path") };
    let home = nx_base::paths::user_home();
    let mut spellings = vec![home.to_string_lossy().into_owned()];
    if cfg!(target_os = "macos") {
        spellings.extend([at("PROJ"), home.to_string_lossy().to_uppercase()]);
    }
    for path in spellings {
        assert_eq!(code(mutate_any_with("trash", &path, None, &protected, &never)), "protected_path", "{path}");
    }
    for root in fs_api::protected_roots(&[("p".into(), root.join("Proj"))]) {
        if root.exists() {
            let path = root.to_string_lossy();
            assert_eq!(
                code(mutate_any_with("trash", &path, None, std::slice::from_ref(&root), &never)),
                "protected_path"
            );
        }
    }
    let to_bin = |path: &Path| fs::rename(path, root.join("bin/x")).map_err(|e| e.to_string());
    mutate_any_with("trash", &at("link"), None, &protected, &to_bin).unwrap();
    assert!(root.join("bin/x").is_symlink() && root.join("Proj/keep").exists() && !root.join("link").exists());
}

#[test]
fn raw_reads_stay_inside_and_rejections_say_why() {
    let (_t, root) = temp();
    sh(
        &root,
        "mkdir ws ws/dir; echo s > secret; ln -s .. ws/escape; ln -s \"$PWD/secret\" ws/absolute; \
               printf 'a\\000b' > ws/binary.bin; printf 'PNG' > ws/pic.png",
    );
    let ws = root.join("ws");
    for path in ["../secret", "escape/secret", "/etc/passwd", "absolute", "dir", "missing.png"] {
        assert!(files::open_raw(&ws, path).is_err(), "{path}");
    }
    let names = ["pic.png", "dir", "gone", "escape", "escape/secret", "absolute", "../secret"].map(String::from);
    assert_eq!(
        files::paths_exist(&ws, &names),
        json!({"pic.png": "file", "dir": "dir", "gone": "missing", "escape": "missing",
               "escape/secret": "missing", "absolute": "missing", "../secret": "missing"})
    );
    assert_eq!(files::path_exists(&ws, "~/x"), "missing");
    let (_, size, mtime) = files::open_raw(&ws, "pic.png").unwrap();
    let plan = fs_api::raw_plan("pic.png", size, mtime, "");
    assert_eq!((plan.status, plan.content_type.as_str(), plan.length), (200, "image/png", 3));
    for header in [
        ("content-disposition", "inline; filename=\"pic.png\""),
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", "sandbox"),
        ("cache-control", "no-cache"),
        ("accept-ranges", "bytes"),
        ("content-length", "3"),
    ] {
        assert!(plan.headers.contains(&(header.0, header.1.into())), "{header:?}");
    }
    assert_eq!(
        files::read_file(&ws, "binary.bin").unwrap_err().body(),
        json!({"error": "file is binary", "code": "not_text", "mime": "application/octet-stream", "size": 3,
               "reason": "binary"})
    );
}

#[test]
fn host_paths_expand_home_and_refuse_special_files_without_hanging() {
    let (_t, root) = temp();
    sh(&root, "mkfifo p; mkdir d; echo x > d/inside");
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    let home = nx_files::realpath(nx_base::paths::user_home());
    let stat = files::stat_any("~").unwrap();
    assert_eq!((stat["requested"].as_str(), stat["path"].as_str()), (Some("~"), home.to_str()));
    let error = files::stat_any(&at("missing")).unwrap_err();
    assert_eq!((error.code(), error.status()), (Some("not_found"), 404));
    assert_eq!(files::open_any_raw(&at("p")).unwrap_err().code(), Some("not_regular_file"));
    assert_eq!(files::open_any_raw(&at("d")).unwrap_err().code(), Some("not_regular_file"));
    assert_eq!(code(files::list_any(&at("d/inside"))), "not_directory");
    assert_eq!(files::stat_any(&at("d")).unwrap()["editable"], false);
    // Refused before anything is launched.
    for (path, action) in [("d", "open"), ("p", "open"), ("p", "reveal")] {
        let error = files::system_open_any(&at(path), action).unwrap_err();
        assert_eq!(error.code(), Some("not_regular_file"), "{action} {path}");
    }
    assert!(files::open_with_system(&root, "d").is_err() && files::open_with_system(&root, "p").is_err());
    assert!(files::reveal_in_file_manager(&root, "p").is_err());
    assert!(files::reveal_in_file_manager(&root, "../x").is_err());
}

#[test]
fn the_deepest_root_wins_saves_are_announced_and_recent_files_stay_private() {
    let (_t, root) = repo("echo a > a; git add a; git commit -qm a; git worktree add -q inner -b t");
    let projects = vec![("p".to_string(), root.clone())];
    let file = root.join("inner/a").to_string_lossy().into_owned();
    let found = fs_api::project_for(&projects, &file).unwrap();
    assert_eq!(found, json!({"project_id": "p", "directory": root.join("inner"), "path": "a"}));
    let event = fs_api::saved_event(&projects, &json!({"path": file, "revision": "r"})).unwrap();
    assert_eq!((&event["workspace"], &event["source"]), (&json!(root.join("inner")), &json!("editor")));
    assert!(fs_api::saved_event(&projects, &json!({"path": "/nowhere/a", "revision": "r"})).is_none());
    let second = root.parent().unwrap().join("second");
    fs::create_dir(&second).unwrap();
    let two = [projects[0].clone(), ("q".to_string(), second.clone())];
    let count = |action: &str, path: &Path, to: Option<&Path>| {
        fs_api::mutation_events(&two, action, &json!({"path": path, "to": to})).len()
    };
    assert_eq!(count("rename", &root.join("a"), Some(&second.join("a"))), 2);
    assert_eq!(count("rename", Path::new("/nowhere/a"), Some(&second.join("a"))), 1);
    assert_eq!(count("trash", Path::new("/nowhere/a"), None), 0);

    let store = root.parent().unwrap().join("state/recent-files.json");
    std::thread::scope(|scope| {
        for i in 0..20 {
            let store = &store;
            scope.spawn(move || recent_files::add_in(store, json!({"path": format!("/c{i}")})).unwrap());
        }
    });
    assert_eq!(recent_files::list_in(&store, true).unwrap().len(), 20);
    assert_eq!(fs::metadata(&store).unwrap().permissions().mode() & 0o777, 0o600);
}

#[tokio::test]
async fn search_ranks_like_the_route_and_a_broken_watch_polls() {
    let (_t, root) = temp();
    sh(
        &root,
        "mkdir -p readme config core/fetch out; echo > readme/other.txt; echo > read; echo > readme.md; \
               echo > thread.py; echo > config/a.txt; echo > core/fetch/guide.md; ln -s .. out/up",
    );
    let search = async |query: &str| files::search_files(&root, query, 30, false).await.unwrap();
    assert_eq!(search("read").await, ["read", "readme.md", "thread.py", "readme/other.txt"]);
    assert_eq!(search("cfg").await, ["core/fetch/guide.md", "config/a.txt"]);

    let gone = root.join("watched");
    fs::create_dir(&gone).unwrap();
    let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let seen = events.clone();
    let watches = FileWatches::new(Arc::new(move |kind: &str, data| seen.lock().unwrap().push((kind.into(), data))));
    watches.renew("p", &gone, "c", false).unwrap();
    // The task has not run yet, so the watcher finds no folder to watch.
    fs::remove_dir(&gone).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while events.lock().unwrap().len() < 3 {
        assert!(Instant::now() < deadline, "no polling fallback");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let kinds: Vec<String> = events.lock().unwrap().iter().map(|e| e.0.clone()).collect();
    assert_eq!(kinds, ["files.watch", "files.changed", "git.changed"]);
    assert_eq!(watches.renew("p", &root, "c", true).unwrap()["status"], "stopped");
    watches.close().await;
}

fn matches(result: &Value, file: usize) -> Vec<(u64, u64)> {
    result["files"][file]["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["line"].as_u64().unwrap(), m["column"].as_u64().unwrap()))
        .collect()
}

#[tokio::test]
async fn content_search_limits_columns_and_visibility_on_both_engines() {
    let (_t, root) = temp();
    sh(
        &root,
        "mkdir ws ws/src ws/.hidden ws/ignored outside; echo needle > outside/leak; ln -s ../outside ws/escape; \
               cd ws; git init -q; printf 'ignored/\\n' > .gitignore; echo needle > .hidden/h; echo needle > ignored/i; \
               printf 'needle\\000' > bin; printf 'é😀 target end\\n' > src/uni.txt; \
               printf -- '-e is a flag\\n--pre is a flag\\n' > notes.md",
    );
    let ws = root.join("ws");
    fs::write(ws.join("big.txt"), format!("needle\n{}", "x".repeat(1024 * 1024))).unwrap();
    let long = format!("{}needle{}", "pad ".repeat(120), " tail".repeat(120));
    fs::write(ws.join("src/long.txt"), format!("{long}\n")).unwrap();
    let huge = format!("{} needle {}", "a".repeat(250_000), "b".repeat(250_000));
    fs::write(ws.join("src/min.js"), huge).unwrap();
    let many = root.join("many");
    fs::create_dir(&many).unwrap();
    for (name, lines) in [("many.txt", 250), ("more.txt", 300)] {
        fs::write(many.join(name), (0..lines).map(|i| format!("hit {i}\n")).collect::<String>()).unwrap();
    }
    let exact = root.join("exact");
    fs::create_dir(&exact).unwrap();
    fs::write(exact.join("three"), "hit\nhit\nhit\n").unwrap();

    let rg = nx_base::executables::find("rg");
    for engine in [None, rg.clone()].into_iter().enumerate().filter_map(|(i, e)| (i == 0 || e.is_some()).then_some(e)) {
        let search = async |folder: &Path, query: &str, options: Options| {
            search_with(folder, query, &options, engine.clone()).await.unwrap()
        };
        let found = search(&ws, "needle", Options::default()).await;
        let paths: Vec<&str> = found["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["src/long.txt", "src/min.js"]);
        assert_eq!(matches(&found, 1), [(1, 250_002)]);
        let clipped = &found["files"][0]["matches"][0];
        let (text, offset) = (clipped["text"].as_str().unwrap(), clipped["text_offset"].as_u64().unwrap() as usize);
        assert_eq!(clipped["column"], 481);
        assert!(text.len() <= MAX_LINE_TEXT && text == &long[offset..offset + text.len()]);
        let only = Options { include: Some("*.txt".into()), exclude: Some("u*".into()), ..Options::default() };
        assert_eq!(search(&ws, "needle", only).await["file_count"], 1);
        let regex = search(&ws, "t.rget", Options { regex: true, ..Options::default() }).await;
        assert_eq!(matches(&regex, 0), [(1, 4)]);
        for (query, line) in [("-e", Some(1)), ("--pre", Some(2)), ("--glob=*", None), ("!negated", None)] {
            let found = search(&ws, query, Options::default()).await;
            match line {
                Some(line) => {
                    assert_eq!((found["files"][0]["path"].as_str(), matches(&found, 0)[0].0), (Some("notes.md"), line))
                }
                None => assert_eq!(found["match_count"], 0, "{query}"),
            }
        }
        let limit = |limit| Options { limit: Some(limit), ..Options::default() };
        let per_file = search(&many, "hit", limit(2000)).await;
        assert_eq!((per_file["match_count"].as_u64(), &per_file["truncated"]), (Some(400), &json!(true)));
        let few = search(&many, "hit", limit(5)).await;
        assert_eq!((few["match_count"].as_u64(), &few["truncated"]), (Some(5), &json!(true)));
        let all = search(&exact, "hit", limit(3)).await;
        assert_eq!((all["match_count"].as_u64(), &all["truncated"]), (Some(3), &json!(false)));
        let capped = search(&many, "hit", limit(999_999)).await;
        assert!(capped["match_count"].as_i64().unwrap() <= MAX_MATCHES && capped["truncated"] == true);
    }
}

#[test]
fn a_workspace_link_cannot_reach_a_sibling() {
    let (_t, root) = temp();
    sh(&root, "mkdir ws sibling; echo s > sibling/s; ln -s ../sibling ws/in");
    let ws = root.join("ws");
    for action in ["create_file", "create_dir", "delete", "duplicate"] {
        assert!(mutate_path(&ws, action, "in/s", None).is_err(), "{action}");
    }
    assert!(mutate_path(&ws, "rename", "in", Some("out")).is_err());
    symlink(root.join("sibling/s"), ws.join("leaf")).unwrap();
    assert!(mutate_path(&ws, "create_file", "leaf", None).is_err());
    assert_eq!(fs::read_to_string(root.join("sibling/s")).unwrap(), "s\n");
}
