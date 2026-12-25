//! The `nexus` console entry (`entry.py`). Plain `nexus` (or `nexus tui [flags]`) execs the terminal client
//! before the Core CLI and its dependencies are touched, so the TUI launch pays only for process startup;
//! every other command goes to `cli`.

use std::ffi::CString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// `shutil.which(name)`: only `$PATH` entries (empty means the current directory), executable files.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = if dir.as_os_str().is_empty() {
            PathBuf::from(name)
        } else {
            dir.join(name)
        };
        let Ok(meta) = std::fs::metadata(&candidate) else { continue };
        if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
            return Some(candidate);
        }
    }
    None
}

/// The terminal client: `nexus-tui` on PATH, else where `install.sh` puts it (`$PREFIX/bin`, default
/// `~/.local/bin`).
pub fn tui_path() -> Option<PathBuf> {
    if let Some(found) = which("nexus-tui") {
        return Some(found);
    }
    let prefix = std::env::var("PREFIX")
        .ok()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| nx_base::paths::user_home().join(".local"));
    let candidate = prefix.join("bin").join("nexus-tui");
    let ok = std::fs::metadata(&candidate)
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    ok.then_some(candidate)
}

/// The environment and argv `launch_tui` hands `execv`: `NEXUS_TUI_LAUNCH_DIR` (the directory you launched
/// from) and `NEXUS_TUI_CORE_CMD` (the TUI's command is split on spaces).
pub fn prepare_launch(flags: &[String]) -> Result<(PathBuf, Vec<String>), String> {
    let tui = tui_path().ok_or_else(|| {
        "nexus: the terminal client (nexus-tui) is not installed. Install a release with install.sh, or build it \
         with `cargo build --release` in nexus-tui/."
            .to_string()
    })?;
    if std::env::var_os("NEXUS_TUI_LAUNCH_DIR").is_none() {
        let dir = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_else(|_| ".".into());
        unsafe { std::env::set_var("NEXUS_TUI_LAUNCH_DIR", dir) };
    }
    if std::env::var_os("NEXUS_TUI_CORE_CMD").is_none() {
        if let Some(me) = which("nexus") {
            let text = me.display().to_string();
            if !text.contains(' ') {
                unsafe { std::env::set_var("NEXUS_TUI_CORE_CMD", text) };
            }
        }
    }
    let mut argv = vec![tui.display().to_string()];
    argv.extend(flags.iter().cloned());
    Ok((tui, argv))
}

/// Replace this process with the TUI, which starts Core itself (`nexus daemon start`) when it is not running.
pub fn launch_tui(flags: &[String]) -> i32 {
    let (tui, argv) = match prepare_launch(flags) {
        Ok(pair) => pair,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    let _ = std::io::stdout().flush();
    let c_path = match CString::new(tui.as_os_str().as_encoded_bytes()) {
        Ok(c) => c,
        Err(_) => {
            eprintln!("nexus: the terminal client path contains a NUL byte");
            return 1;
        }
    };
    let c_args: Vec<CString> = argv
        .iter()
        .map(|a| CString::new(a.as_bytes()).unwrap_or_else(|_| CString::new("").unwrap_or_default()))
        .collect();
    let mut ptrs: Vec<*const libc::c_char> = c_args.iter().map(|a| a.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    unsafe {
        libc::execv(c_path.as_ptr(), ptrs.as_ptr());
    }
    let error = std::io::Error::last_os_error();
    eprintln!("nexus: could not start {}: {error}", tui.display());
    1
}

pub fn is_tui_path(path: &Path) -> bool {
    tui_path().as_deref() == Some(path)
}
