//! Find executables Core runs and probe their versions (`executables.py`).

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

const VERSION_TIMEOUT: Duration = Duration::from_secs(2);
const SYSTEM_FALLBACK_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

type VersionCache = HashMap<PathBuf, (SystemTime, Option<String>)>;
static VERSIONS: LazyLock<Mutex<VersionCache>> = LazyLock::new(Mutex::default);

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).filter(|d| !d.as_os_str().is_empty()).collect())
        .unwrap_or_default();
    if let Ok(prefix) = std::env::var("HOMEBREW_PREFIX")
        && !prefix.is_empty()
    {
        dirs.push(Path::new(&prefix).join("bin"));
    }
    let home = crate::paths::user_home();
    dirs.extend(SYSTEM_FALLBACK_DIRS.map(PathBuf::from));
    dirs.push(home.join(".local/bin"));
    dirs.push(home.join(".cargo/bin"));
    let mut unique: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let dir = dir.to_str().map_or_else(|| dir.clone(), crate::paths::expand_user);
        if !unique.contains(&dir) {
            unique.push(dir);
        }
    }
    unique
}

/// The absolute path of executable `name`.
pub fn find(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    search_dirs().into_iter().map(|d| d.join(name)).find_map(|candidate| {
        let meta = std::fs::metadata(&candidate).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .then(|| std::path::absolute(&candidate).ok())
            .flatten()
    })
}

/// The `--version` string, cached by path and modification time. Blocks for up to two seconds.
pub fn version(path: &Path) -> Option<String> {
    let mtime = std::fs::metadata(path).ok()?.modified().ok()?;
    if let Some((at, value)) = VERSIONS.lock().unwrap_or_else(|e| e.into_inner()).get(path)
        && *at == mtime
    {
        return value.clone();
    }
    let value = probe(path);
    VERSIONS.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_owned(), (mtime, value.clone()));
    value
}

fn probe(path: &Path) -> Option<String> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    parse_version(&output)
}

/// The first token that starts like `v?1.2`.
fn parse_version(output: &str) -> Option<String> {
    output.split_whitespace().find_map(|token| {
        let token = token.trim_end_matches([',', ';']);
        let token = token.strip_prefix('v').unwrap_or(token);
        let end = token.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(token.len());
        let mut parts = token[..end].split('.');
        let mut version = parts.next().filter(|p| !p.is_empty())?.to_string();
        let mut dots = 0;
        for part in parts.take_while(|p| !p.is_empty()) {
            version.push('.');
            version.push_str(part);
            dots += 1;
        }
        (dots > 0).then_some(version)
    })
}

/// The install command for the first package manager this machine has, else cargo.
pub fn install_command(package: &str) -> String {
    for (manager, command) in [
        ("brew", "brew install"),
        ("apt", "sudo apt install"),
        ("dnf", "sudo dnf install"),
        ("pacman", "sudo pacman -S"),
    ] {
        if find(manager).is_some() {
            return format!("{command} {package}");
        }
    }
    format!("cargo install {package}")
}

pub fn ripgrep_status() -> Value {
    let path = find("rg");
    let version = path.as_deref().and_then(version);
    json!({"found": path.is_some(), "path": path.map(|p| p.to_string_lossy().into_owned()),
           "version": version, "install_command": install_command("ripgrep")})
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert_eq!(super::parse_version("ripgrep 14.1.1 (rev x)").as_deref(), Some("14.1.1"));
        assert_eq!(super::parse_version("git version v2.4, more").as_deref(), Some("2.4"));
        assert_eq!(super::parse_version("tool 3"), None);
        assert!(super::find("sh").is_some());
    }
}
