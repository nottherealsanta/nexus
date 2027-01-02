//! Runs this test binary again as a child, to see what is left after it exits or is killed.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const MODE: &str = "NX_TESTDIR_CHILD";

#[test]
fn child() {
    let Ok(mode) = std::env::var(MODE) else { return };
    let (first, second) = (nx_testdir::dir(), nx_testdir::dir());
    assert_ne!(first, second);
    std::fs::create_dir(first.join("sub")).unwrap();
    std::fs::write(first.join("sub/nexus.db"), "x").unwrap();
    println!("\nDIR {}", first.display());
    match mode.as_str() {
        "wait" => std::thread::sleep(std::time::Duration::from_secs(60)),
        "fail" => panic!("a failing test"),
        _ => {}
    }
}

fn start(mode: &str, temp: &Path) -> (Child, PathBuf) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture"])
        .env(MODE, mode)
        .env("TMPDIR", temp)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let dir = lines.find_map(|line| line.unwrap().strip_prefix("DIR ").map(PathBuf::from)).unwrap();
    std::thread::spawn(move || lines.for_each(drop));
    (child, dir)
}

fn left(temp: &Path) -> usize {
    std::fs::read_dir(temp).unwrap().count()
}

#[test]
fn folders_go_when_the_process_ends_and_after_one_that_was_killed() {
    let temp = nx_testdir::dir();

    let (mut passing, _) = start("pass", &temp);
    assert!(passing.wait().unwrap().success());
    assert_eq!(left(&temp), 0);

    let (mut failing, _) = start("fail", &temp);
    assert!(!failing.wait().unwrap().success());
    assert_eq!(left(&temp), 0);

    let (mut killed, abandoned) = start("wait", &temp);
    killed.kill().unwrap();
    killed.wait().unwrap();
    assert!(abandoned.join("sub/nexus.db").exists());

    // The next process removes what the killed one left, and leaves a running one's folder alone.
    let (mut running, in_use) = start("wait", &temp);
    assert!(!abandoned.exists());
    let (mut next, _) = start("pass", &temp);
    assert!(next.wait().unwrap().success());
    assert!(in_use.join("sub/nexus.db").exists());
    running.kill().unwrap();
    running.wait().unwrap();
}
