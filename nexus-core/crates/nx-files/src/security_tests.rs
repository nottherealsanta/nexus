//! An entry swapped for a symlink between its check and its use must never be followed.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::files::{self, count_within, mutate_path};
use crate::sys::{self, hook};

/// A workspace `ws` beside `outside`, which holds what must never be read, changed or copied.
fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let base = sys::realpath(temp.path());
    let (ws, outside) = (base.join("ws"), base.join("outside"));
    fs::create_dir_all(ws.join("d/sub")).unwrap();
    fs::create_dir_all(outside.join("sub")).unwrap();
    for file in [ws.join("d/f"), ws.join("d/sub/g")] {
        fs::write(file, "inside").unwrap();
    }
    for file in [outside.join("f"), outside.join("sub/g"), outside.join("secret")] {
        fs::write(file, "secret").unwrap();
    }
    (temp, ws, outside)
}

fn untouched(outside: &Path) {
    for file in ["f", "sub/g", "secret"] {
        assert_eq!(fs::read_to_string(outside.join(file)).unwrap(), "secret", "{file}");
    }
    assert_eq!(fs::read_dir(outside).unwrap().count(), 3);
}

/// Just before the `nth` open of `name`, move `path` aside and leave a symlink to `target` in its place.
fn swap_on(name: &'static str, nth: u32, path: PathBuf, target: PathBuf) {
    let mut seen = 0;
    hook::set(Some(Box::new(move |opened: &OsStr| {
        if opened.to_string_lossy().starts_with(name) {
            seen += 1;
            if seen == nth {
                fs::rename(&path, path.with_extension("moved")).unwrap();
                symlink(&target, &path).unwrap();
            }
        }
    })));
}

struct Unhook;

impl Drop for Unhook {
    fn drop(&mut self) {
        hook::set(None);
    }
}

#[test]
fn counting_and_reading_refuse_a_swapped_entry() {
    let _unhook = Unhook;
    let (_t, ws, outside) = setup();
    swap_on("sub", 1, ws.join("d/sub"), outside.clone());
    assert!(files::count_entries(&ws, "d").is_err());

    for (swapped, target) in [("d", outside.clone()), ("f", outside.join("f"))] {
        type Read = fn(&Path) -> bool;
        let reads: [Read; 2] = [
            |ws| files::read_file(ws, "d/f").is_err(),
            |ws| files::open_raw(ws, "d/f").is_err(),
        ];
        for refused in reads {
            let (_t, ws, outside_now) = setup();
            let path = if swapped == "d" { ws.join("d") } else { ws.join("d/f") };
            let target = outside_now.join(target.strip_prefix(&outside).unwrap());
            swap_on(swapped, 1, path, target);
            assert!(refused(&ws), "{swapped}");
        }
    }
}

#[test]
fn saving_refuses_a_swapped_entry_and_keeps_its_folder() {
    let _unhook = Unhook;
    for (swapped, leaf) in [("d", false), ("f", true)] {
        let (_t, ws, outside) = setup();
        let (path, target) = if leaf { (ws.join("d/f"), outside.join("f")) } else { (ws.join("d"), outside.clone()) };
        swap_on(swapped, 1, path, target);
        assert!(files::write_file(&ws, "d/f", "new", "new").is_err(), "{swapped}");
        untouched(&outside);
    }
    // Swapped after the folder was opened: the write stays in that folder.
    let (_t, ws, outside) = setup();
    let revision = files::read_file(&ws, "d/f").unwrap()["revision"].as_str().unwrap().to_string();
    swap_on(".f.nexus-", 1, ws.join("d"), outside.clone());
    files::write_file(&ws, "d/f", "new", &revision).unwrap();
    assert_eq!(fs::read_to_string(ws.join("d.moved/f")).unwrap(), "new");
    untouched(&outside);
}

#[test]
fn duplicating_and_deleting_never_follow_a_swapped_entry() {
    let _unhook = Unhook;
    // The folder is opened once to measure it and once to copy it.
    let (_t, ws, outside) = setup();
    swap_on("sub", 2, ws.join("d/sub"), outside.clone());
    assert!(mutate_path(&ws, "duplicate", "d", None).is_err());
    assert!(!ws.join("d copy").exists());
    untouched(&outside);

    let (_t, ws, outside) = setup();
    swap_on("f", 1, ws.join("d/f"), outside.join("f"));
    assert!(mutate_path(&ws, "duplicate", "d/f", None).is_err());
    assert!(!ws.join("d/f copy").exists());
    untouched(&outside);

    let (_t, ws, outside) = setup();
    swap_on("sub", 1, ws.join("d/sub"), outside.clone());
    assert!(mutate_path(&ws, "delete", "d", None).is_err());
    untouched(&outside);
}

#[test]
fn counting_past_its_budget_reports_no_partial_count() {
    let (_t, ws, _) = setup();
    let error = count_within(&ws, "", Duration::ZERO).unwrap_err();
    assert_eq!(error.message(), "folder is too large to count safely");
}
