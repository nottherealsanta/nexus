//! Scratch homes for tests: every environment change is serialised and restored.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::Mutex;

pub static ENV_LOCK: Mutex<()> = Mutex::new(());

pub struct Scratch {
    pub root: PathBuf,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl Scratch {
    /// A fresh temporary root with `HOME` and `NEXUS10_HOME` pointing inside it. `extra` names any other
    /// environment variables the test changes (restored on drop).
    pub fn new(extra: &[&'static str]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "nexus-test-{}-{}",
            std::process::id(),
            nx_base::ids::token_hex(6)
        ));
        std::fs::create_dir_all(root.join("user")).unwrap();
        let mut names: Vec<&'static str> = vec!["HOME", "NEXUS10_HOME", "NEXUS_PORT", "NEXUS_HOST"];
        for name in extra {
            if !names.contains(name) {
                names.push(name);
            }
        }
        let saved: Vec<(&'static str, Option<OsString>)> =
            names.iter().map(|name| (*name, std::env::var_os(name))).collect();
        let mut scratch = Scratch { root, saved };
        scratch.set("HOME", scratch.root.join("user").as_os_str());
        scratch.set("NEXUS10_HOME", scratch.root.join("home").as_os_str());
        scratch.unset("NEXUS_PORT");
        scratch.unset("NEXUS_HOST");
        scratch
    }

    pub fn set(&mut self, name: &str, value: &OsStr) {
        unsafe { std::env::set_var(name, value) };
    }

    pub fn set_str(&mut self, name: &str, value: &str) {
        self.set(name, OsStr::new(value));
    }

    pub fn unset(&mut self, name: &str) {
        unsafe { std::env::remove_var(name) };
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    pub fn user_home(&self) -> PathBuf {
        self.root.join("user")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for (name, value) in self.saved.drain(..) {
            match value {
                Some(v) => unsafe { std::env::set_var(name, v) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A mutable environment locked for the duration of a test.
pub fn lock<'a>() -> std::sync::MutexGuard<'a, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
