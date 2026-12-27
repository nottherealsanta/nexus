//! `test_file_mutations`, `test_files_mutations_ext`, `test_fs_api`, `test_file_raw`, the search index and
//! watcher tests: the parts the differential comparison cannot reach.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nx_files::files::{self, mutate_any, mutate_any_with, mutate_path_with};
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

#[test]
fn symlinks_and_parents_never_leave_the_workspace() {
    let (_t, root) = temp();
    let outside = root.join("outside");
    let ws = root.join("ws");
    sh(
        &root,
        "mkdir outside ws ws/d; echo secret > outside/s; ln -s ../outside ws/dirlink; ln -s ../outside/s ws/link",
    );
    for name in ["link", "dirlink/s", "../outside/s", "d/../../outside/s"] {
        assert!(files::read_file(&ws, name).is_err(), "{name}");
        assert!(files::write_file(&ws, name, "x", "new").is_err(), "{name}");
        assert_eq!(files::path_exists(&ws, name), "missing");
    }
    for action in ["delete", "rename", "duplicate", "trash"] {
        let error = mutate_path_with(&ws, action, "link", Some("z"), &|_| panic!("trashed a link")).unwrap_err();
        assert_eq!(error.message(), "symlinks cannot be mutated");
    }
    for name in ["dirlink/n", "../n", "/etc/n", ""] {
        assert!(mutate_path_with(&ws, "create_file", name, None, &|_| Ok(())).is_err(), "{name}");
    }
    assert!(mutate_path_with(&ws, "rename", "d", Some("dirlink/d"), &|_| Ok(())).is_err());
    assert!(files::count_entries(&ws, "dirlink").is_err());
    assert!(files::open_raw(&ws, "link").is_err());
    assert_eq!(std::fs::read_to_string(outside.join("s")).unwrap(), "secret\n");
    assert_eq!(std::fs::read_dir(outside).unwrap().count(), 1);
    assert_eq!(files::count_entries(&ws, "").unwrap(), 3);
}

#[test]
fn writes_keep_the_mode_and_refuse_stale_and_oversized() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, root) = temp();
    sh(&root, "printf old > f; chmod 700 f");
    let read = files::read_file(&root, "f").unwrap();
    let revision = read["revision"].as_str().unwrap();
    let done = files::write_file(&root, "f", "new", revision).unwrap();
    assert_eq!(done["bytes"], 3);
    assert_eq!(std::fs::metadata(root.join("f")).unwrap().permissions().mode() & 0o777, 0o700);
    let stale = files::write_file(&root, "f", "again", revision).unwrap_err();
    assert_eq!(
        stale,
        FileError::Stale {
            message: "the file changed since it was read".into(),
            revision: done["revision"].as_str().map(str::to_string),
        }
    );
    let big = "x".repeat(files::MAX_FILE_BYTES + 1);
    assert_eq!(files::write_file(&root, "f", &big, "new").unwrap_err().code(), Some("not_text"));
    std::fs::write(root.join("big"), &big).unwrap();
    let error = files::read_file(&root, "big").unwrap_err();
    assert_eq!(error.body()["reason"], "too_large");
    assert_eq!(error.body()["size"], big.len());
    assert!(std::fs::read_dir(&root).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
}

#[test]
fn duplicate_names_copies_and_limits() {
    let (_t, root) = temp();
    sh(&root, "mkdir -p d/in; echo a > d/in/a; ln -s ../../nowhere d/in/l; echo e > .env; echo t > a.tar.gz");
    let copy = |name: &str| files::mutate_path(&root, "duplicate", name, None).unwrap()["to"].clone();
    assert_eq!(copy("d"), "d copy");
    assert_eq!(copy("d"), "d copy 2");
    assert_eq!(copy(".env"), ".env copy");
    assert_eq!(copy("a.tar.gz"), "a.tar copy.gz");
    assert_eq!(std::fs::read_link(root.join("d copy/in/l")).unwrap(), Path::new("../../nowhere"));
    sh(&root, "mkdir many; cd many; i=0; while [ $i -le 2000 ]; do : > f$i; i=$((i+1)); done");
    let error = files::mutate_path(&root, "duplicate", "many", None).unwrap_err();
    assert_eq!(error.code(), Some("too_large"));
    assert!(!root.join("many copy").exists());
}

#[test]
fn trash_is_checked_and_never_falls_back_to_deleting() {
    let (_t, root) = temp();
    sh(&root, "echo a > f; mkdir bin");
    let fails = |_: &Path| Err("no trash here".to_string());
    let error = mutate_path_with(&root, "trash", "f", None, &fails).unwrap_err();
    assert_eq!((error.code(), error.status()), (Some("trash_unavailable"), 503));
    assert_eq!(error.message(), "trash is unavailable: no trash here");
    let silent = mutate_path_with(&root, "trash", "f", None, &|_| Ok(())).unwrap_err();
    assert_eq!(silent.message(), "trash is unavailable");
    assert!(root.join("f").exists());
    let seen = RefCell::new(PathBuf::new());
    let moves = |path: &Path| {
        *seen.borrow_mut() = path.to_path_buf();
        std::fs::rename(path, root.join("bin/f")).map_err(|e| e.to_string())
    };
    mutate_path_with(&root, "trash", "f", None, &moves).unwrap();
    assert_eq!(*seen.borrow(), root.join("f"));
}

#[test]
fn host_mutations_protect_roots_and_never_replace() {
    let (_t, root) = temp();
    sh(&root, "mkdir -p proj/sub other; echo a > other/a; echo b > other/b; ln -s ../proj other/plink");
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    let protected = vec![root.join("proj")];
    let never = |_: &Path| -> Result<(), String> { panic!("trashed a protected path") };
    for path in [at("proj"), at(""), "/".into(), "~".into(), at("proj/sub/..")] {
        for action in ["trash", "rename"] {
            let result = mutate_any_with(action, &path, Some(&at("z")), &protected, &never);
            assert_eq!(code(result), "protected_path", "{action} {path}");
        }
    }
    let rename = |from: &str, to: &str| mutate_any("rename", from, Some(to), &protected);
    assert_eq!(code(rename(&at("other/a"), &at("other/b"))), "already_exists");
    assert_eq!(code(rename(&at("other/a"), &at("proj"))), "protected_path");
    assert_eq!(code(rename(&at("other/none"), &at("other/c"))), "not_found");
    assert_eq!(code(rename("rel", &at("other/c"))), "path_not_absolute");
    assert_eq!(code(mutate_any("delete", &at("other/a"), None, &[])), "unknown_action");
    assert_eq!(code(mutate_any("create_dir", &at("none/x"), None, &[])), "not_found");
    // A final symlink is renamed itself, even when it points at a protected folder.
    assert_eq!(rename(&at("other/plink"), &at("other/moved")).unwrap()["to"], at("other/moved"));
    assert!(root.join("other/moved").is_symlink() && root.join("proj").is_dir());
    assert_eq!(mutate_any("duplicate", &at("other/a"), None, &[]).unwrap()["to"], at("other/a copy"));
}

#[test]
fn host_reads_writes_and_refusals() {
    let (_t, root) = temp();
    sh(&root, "echo hi > f; ln -s f l; mkfifo p; mkdir d");
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    let read = files::read_any(&at("l")).unwrap();
    assert_eq!(read["path"], at("f"));
    files::write_any(&at("l"), "new", read["revision"].as_str().unwrap()).unwrap();
    assert!(root.join("l").is_symlink());
    assert_eq!(std::fs::read_to_string(root.join("f")).unwrap(), "new");
    assert_eq!(files::stat_any(&at("p")).unwrap()["kind"], "fifo");
    for name in ["p", "d"] {
        assert_eq!(code(files::read_any(&at(name))), "not_regular_file");
        assert_eq!(code(files::write_any(&at(name), "x", "new")), "not_regular_file");
    }
    assert_eq!(code(files::read_any("a\0b")), "invalid_path");
    assert_eq!(code(files::read_any("")), "invalid_path");
    assert_eq!(code(files::write_any(&at("f"), "a\0", "new")), "invalid_content");
}

#[test]
fn projects_events_ranges_and_recent_files() {
    let (_t, root) = repo("echo a > a; git add a; git commit -qm a; git worktree add -q ../tree -b t");
    let base = root.parent().unwrap().to_path_buf();
    let projects = vec![("p".to_string(), root.clone())];
    let tree = base.join("tree/a").to_string_lossy().into_owned();
    let found = fs_api::project_for(&projects, &tree).unwrap();
    assert_eq!(found, json!({"project_id": "p", "directory": base.join("tree"), "path": "a"}));
    let done = json!({"path": root.join("a"), "to": tree});
    assert_eq!(fs_api::mutation_events(&projects, "rename", &done).len(), 2);

    let plan = fs_api::raw_plan("/x/a b.txt", 10, 0.0, "bytes=2-4");
    assert_eq!((plan.status, plan.start, plan.length), (206, 2, 3));
    assert!(plan.headers.contains(&("content-range", "bytes 2-4/10".into())));
    assert!(plan.headers.contains(&("last-modified", "Thu, 01 Jan 1970 00:00:00 GMT".into())));
    assert_eq!(fs_api::raw_plan("a", 10, 0.0, "bytes=-3").start, 7);
    for bad in ["bytes=10-", "bytes=3-1", "bytes=0-1,3-4", "junk"] {
        assert_eq!(fs_api::raw_plan("a", 10, 0.0, bad).status, 416, "{bad}");
    }

    let project = |_: &str| Ok(("p".to_string(), root.clone()));
    let post = |data: Value, trusted| fs_api::recent_entry(&data, trusted, project);
    assert_eq!(post(json!({"project_id": "p", "path": "a"}), false).unwrap(), json!({"project_id": "p", "path": "a"}));
    assert_eq!(post(json!({"path": "/x"}), false), Err(fs_api::RecentError::Forbidden));
    assert!(post(json!({"project_id": "p", "path": "../x"}), true).is_err());
    assert!(post(json!({"project_id": "p", "path": "/etc/hosts"}), true).is_err());

    let store = base.join("state/recent-files.json");
    for i in 0..55 {
        recent_files::add_in(&store, json!({"path": format!("/f{}", i % 53)})).unwrap();
    }
    let listed = recent_files::list_in(&store, true).unwrap();
    assert_eq!((listed.len(), &listed[0]["path"]), (50, &json!("/f1")));
    assert!(recent_files::list_in(&store, false).unwrap().is_empty());
    assert!(recent_files::add_in(&store, json!({"path": "rel"})).is_err());
    std::fs::write(&store, "{").unwrap();
    assert!(recent_files::list_in(&store, true).unwrap().is_empty());
}

#[tokio::test]
async fn search_follows_invalidation() {
    let (_t, root) = temp();
    sh(&root, "echo a > one.txt");
    let search = async || files::search_files(&root, "txt", 30, false).await.unwrap();
    assert_eq!(search().await, ["one.txt"]);
    files::mutate_path(&root, "create_file", "two.txt", None).unwrap();
    assert_eq!(search().await, ["one.txt", "two.txt"]);
    for bad in ["/x", "a/../b", "a\\b"] {
        assert!(files::search_files(&root, bad, 1, false).await.is_err());
    }
}

#[tokio::test]
async fn watch_leases_events_and_limits() {
    let (_t, root) = repo("echo '*.log' > .gitignore");
    let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let (seen, skew) = (events.clone(), Arc::new(Mutex::new(Duration::ZERO)));
    let shift = skew.clone();
    let watches = FileWatches::with_clock(
        Arc::new(move |kind: &str, data| seen.lock().unwrap().push((kind.into(), data))),
        Arc::new(move || Instant::now() + *shift.lock().unwrap()),
    );
    let lease = watches.renew("p", &root, "c", false).unwrap();
    assert_eq!(lease, json!({"status": "watching", "lease_seconds": 60.0, "poll_seconds": 3.0}));
    assert!(watches.renew("p", &root, "", false).is_err());
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut n = 0;
    loop {
        n += 1;
        std::fs::write(root.join("x.log"), n.to_string()).unwrap();
        std::fs::write(root.join("seen.txt"), n.to_string()).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let found = events.lock().unwrap().iter().any(|(kind, data)| {
            kind == "files.changed" && data["paths"].as_array().is_some_and(|p| p.contains(&json!("seen.txt")))
        });
        if found {
            break;
        }
        assert!(Instant::now() < deadline, "no watch event");
    }
    for (kind, data) in events.lock().unwrap().iter() {
        assert!(kind != "files.changed" || !data["paths"].as_array().unwrap().contains(&json!("x.log")));
        assert_eq!(data["source"], "disk");
    }
    for i in 1..nx_files::file_watch::MAX_CLIENTS {
        watches.renew("p", &root, &i.to_string(), false).unwrap();
    }
    assert_eq!(watches.renew("p", &root, "more", false).unwrap_err().message(), "too many file watcher clients");
    *skew.lock().unwrap() = Duration::from_secs(61);
    watches.renew("p", &root, "more", false).unwrap();
    assert_eq!(watches.renew("p", &root, "more", true).unwrap()["status"], "stopped");
    watches.close().await;
}
