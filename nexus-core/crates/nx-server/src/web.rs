//! Locate and run the installed NSH web host (`web.py`, behind `nexus web`).

use std::path::{Path, PathBuf};
use std::process::Command;

const MISSING_BUNDLE: &str = "NSH web bundle not found. Install a release that includes the web client, \
    or set NEXUS_WEB_DIR to the bundle directory (or PREFIX to its install prefix).";

fn set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn user_home() -> PathBuf {
    set("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn bundle_path() -> Result<PathBuf, String> {
    let candidate = match set("NEXUS_WEB_DIR") {
        Some(directory) => nx_base::paths::expand_user(&directory),
        None => {
            let prefix = set("PREFIX").map(PathBuf::from).or_else(|| {
                let exe = std::env::current_exe().ok()?;
                Some(exe.parent()?.parent()?.to_path_buf())
            });
            prefix.unwrap_or_else(|| user_home().join(".local")).join("share/nexus/web")
        }
    };
    if candidate.join("serve.mjs").is_file() && candidate.join("Nexus/index.html").is_file() {
        return candidate.canonicalize().map_err(|error| error.to_string());
    }
    Err(MISSING_BUNDLE.to_owned())
}

/// The numbers in an nvm version directory name, for "newest first".
fn version_key(node: &Path) -> Vec<u64> {
    let name = node.parent().and_then(Path::parent).and_then(Path::file_name).and_then(|n| n.to_str());
    name.unwrap_or_default().split(|c: char| !c.is_ascii_digit()).filter_map(|part| part.parse().ok()).collect()
}

fn recent_enough(node: &Path) -> bool {
    let Ok(output) = Command::new(node).arg("--version").output() else { return false };
    let version = String::from_utf8_lossy(&output.stdout);
    let major = version.trim().trim_start_matches('v').split('.').next().and_then(|v| v.parse::<u32>().ok());
    output.status.success() && major.is_some_and(|major| major >= 22)
}

/// A Node.js 22 or newer, wherever a version manager put it. Blocking.
pub fn node_path() -> Option<PathBuf> {
    let home = user_home();
    let on_path = std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join("node")).find(|node| node.is_file()));
    let nvm = set("NVM_DIR").map(PathBuf::from).unwrap_or_else(|| home.join(".nvm")).join("versions/node");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(nvm)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with('v'))
        .map(|entry| entry.path().join("bin/node"))
        .collect();
    versions.sort_by_key(|node| std::cmp::Reverse(version_key(node)));
    let fixed = [".volta/bin/node", ".local/share/fnm/aliases/default/bin/node"].map(|p| home.join(p));
    on_path
        .into_iter()
        .chain(versions)
        .chain(fixed)
        .chain(["/opt/homebrew/bin/node", "/usr/local/bin/node"].map(PathBuf::from))
        .find(|node| recent_enough(node))
}

/// Serve the web client until it exits. The caller makes sure the daemon is running.
pub fn run(port: Option<u16>, allow_hosts: &[String], open_browser: bool) -> Result<i32, String> {
    let bundle = bundle_path()?;
    let node = node_path()
        .ok_or("Node.js 22 or newer is required for nexus web; install it from https://nodejs.org/ or with nvm.")?;
    let mut command = Command::new(node);
    command.arg(bundle.join("serve.mjs")).arg("--static").arg(bundle.join("Nexus"));
    if let Some(port) = port {
        command.args(["--port", &port.to_string()]);
    }
    for host in allow_hosts {
        command.args(["--allow-host", host]);
    }
    let shown = port.map(|p| p.to_string()).or_else(|| set("NEXUS_NSH_PORT")).unwrap_or_else(|| "4820".into());
    let url = format!("http://127.0.0.1:{shown}");
    println!("NSH web: {url}");
    if open_browser {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let _ = Command::new(opener).arg(&url).spawn();
    }
    let status = command.status().map_err(|error| error.to_string())?;
    Ok(status.code().unwrap_or(130))
}
