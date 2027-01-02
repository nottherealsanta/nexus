//! Temporary folders for tests that need them until the test process ends: a shared home, or a database a store keeps
//! open. Use `tempfile::tempdir()` when a guard can live in the test. A kept or forgotten `TempDir` is never removed.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const PREFIX: &str = "nxt-";

static ROOT: OnceLock<PathBuf> = OnceLock::new();

/// A new empty private folder, removed when this process exits. If the process is killed, the next one to call this
/// removes it.
pub fn dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = ROOT.get_or_init(|| {
        let temp = std::env::temp_dir();
        remove_abandoned(&temp);
        let root = temp.join(format!("{PREFIX}{}", std::process::id()));
        // Only an earlier process with the same id can have left it.
        let _ = std::fs::remove_dir_all(&root);
        create_private(&root);
        // SAFETY: the handler is a plain function and does not unwind.
        unsafe { libc::atexit(remove_root) };
        root
    });
    let dir = root.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    create_private(&dir);
    dir
}

fn create_private(path: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path).expect("create a test folder");
}

extern "C" fn remove_root() {
    let Some(root) = ROOT.get() else { return };
    // Threads still running can add a file while the folder is being removed.
    for _ in 0..5 {
        match std::fs::remove_dir_all(root) {
            Err(error) if error.kind() != ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(20)),
            _ => return,
        }
    }
}

fn remove_abandoned(temp: &Path) {
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let pid = entry.file_name().to_str().and_then(|name| name.strip_prefix(PREFIX)?.parse::<i32>().ok());
        if pid.is_some_and(|pid| pid > 0 && !running(pid)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn running(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}
