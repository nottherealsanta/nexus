//! What is installed on this machine: `uvx`, browsers, and the user's running browser (`browser.py`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engines;
use crate::install::{Dirs, platform_name};

pub const PACKAGE: &str = "browser-use[cli]==1.0.2";

/// The `[browser]` settings these modules read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowserSettings {
    pub engine: String,
    pub user_browser: String,
    pub user_browser_path: String,
    pub user_browser_profile: String,
}

/// Which directory entries of `PATH` hold this executable.
fn which(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// How to get a browser: Nexus Browser on consent, or a system one. Nexus never installs silently.
pub fn install_hint() -> String {
    install_hint_for(platform_name())
}

pub fn install_hint_for(platform: &str) -> String {
    let fallback = match platform {
        "darwin" => {
            "install Google Chrome (`brew install --cask google-chrome`) or Chromium (`brew install --cask chromium`)"
        }
        "win32" => "install Google Chrome or Microsoft Edge",
        _ => "install Google Chrome or Chromium with your distribution's package manager (not a Snap package)",
    };
    format!("run `nexus browser init` or open Settings > Browser to download Nexus Browser, or {fallback}")
}

/// `uvx` on PATH, else the one beside `uv` (Nexus installs uv; a GUI-started daemon may lack it on PATH).
pub fn find_uvx() -> Option<String> {
    if let Some(found) = which("uvx") {
        return Some(found.to_string_lossy().into_owned());
    }
    let home = nx_base::paths::user_home();
    let sibling = which("uv").map(|uv| uv.with_file_name("uvx"));
    [sibling, Some(home.join(".local/bin/uvx")), Some(home.join(".cargo/bin/uvx"))]
        .into_iter()
        .flatten()
        .find(|p| executable(p))
        .map(|p| p.to_string_lossy().into_owned())
}

/// Ubuntu's Snap Chromium: its confinement hides browser-use's temporary profile, so browser-use skips it.
fn snap(path: &str) -> bool {
    platform_name() == "linux" && std::fs::canonicalize(path).is_ok_and(|p| p.to_string_lossy().contains("/snap/"))
}

fn children(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(prefix)).map(|e| e.path()).collect()
}

/// A Chromium already in Playwright's cache, newest first, as browser-use 1.0.2 finds it. Nexus never downloads
/// one.
fn playwright_root(platform: &str) -> PathBuf {
    let home = nx_base::paths::user_home();
    let configured = std::env::var("PLAYWRIGHT_BROWSERS_PATH").unwrap_or_default();
    let configured = configured.trim();
    match configured {
        "" | "0" => match platform {
            "darwin" => home.join("Library/Caches/ms-playwright"),
            _ => home.join(".cache/ms-playwright"),
        },
        other => nx_base::paths::expand_user(other),
    }
}

fn playwright(platform: &str, root: &Path) -> Vec<(String, PathBuf)> {
    let number = |p: &PathBuf| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        name.rsplit('-').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(-1)
    };
    let mut builds = children(root, "chromium-");
    builds.sort_by_key(|p| std::cmp::Reverse(number(p)));
    let rels: &[(&str, &str)] = if platform == "darwin" {
        &[
            ("chrome-mac", "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"),
            ("chrome-mac", "Chromium.app/Contents/MacOS/Chromium"),
        ]
    } else {
        &[("chrome-linux", "chrome")]
    };
    let mut found = Vec::new();
    for build in &builds {
        for (folder, rest) in rels {
            for dir in children(build, folder) {
                let path = dir.join(rest);
                if path.exists() {
                    found.push(("Chromium (Playwright cache)".to_owned(), path));
                }
            }
        }
    }
    found
}

/// A Chromium browser a user may drive. Profiles are relative to Application Support, `%LOCALAPPDATA%` and
/// `~/.config`. `None`: not shipped there. Windows paths are not kept: the Core runs on macOS and Linux.
struct Brand {
    name: &'static str,
    mac: (&'static str, &'static str),
    mac_profile: &'static str,
    linux: &'static [&'static str],
    linux_profile: Option<&'static str>,
    scheme: &'static str,
}

macro_rules! brands {
    ($(($name:literal, $app:literal, $exe:literal, $mac:literal, [$($linux:literal),*], $lp:expr, $scheme:literal)),* $(,)?) => {
        &[$(Brand { name: $name, mac: ($app, $exe), mac_profile: $mac, linux: &[$($linux),*], linux_profile: $lp, scheme: $scheme }),*]
    };
}

#[rustfmt::skip]
const BRANDS: &[Brand] = brands![
    ("Google Chrome", "Google Chrome", "Google Chrome", "Google/Chrome",
        ["google-chrome-stable", "google-chrome"], Some("google-chrome"), "chrome"),
    ("Google Chrome Beta", "Google Chrome Beta", "Google Chrome Beta", "Google/Chrome Beta",
        ["google-chrome-beta"], Some("google-chrome-beta"), "chrome"),
    ("Google Chrome Canary", "Google Chrome Canary", "Google Chrome Canary", "Google/Chrome Canary",
        ["google-chrome-canary", "google-chrome-unstable"], Some("google-chrome-unstable"), "chrome"),
    ("Chromium", "Chromium", "Chromium", "Chromium", ["chromium", "chromium-browser"], Some("chromium"), "chrome"),
    ("Brave Browser", "Brave Browser", "Brave Browser", "BraveSoftware/Brave-Browser",
        ["brave-browser", "brave"], Some("BraveSoftware/Brave-Browser"), "brave"),
    ("Brave Browser Beta", "Brave Browser Beta", "Brave Browser Beta", "BraveSoftware/Brave-Browser-Beta",
        ["brave-browser-beta"], Some("BraveSoftware/Brave-Browser-Beta"), "brave"),
    ("Brave Browser Nightly", "Brave Browser Nightly", "Brave Browser Nightly", "BraveSoftware/Brave-Browser-Nightly",
        ["brave-browser-nightly"], Some("BraveSoftware/Brave-Browser-Nightly"), "brave"),
    ("Microsoft Edge", "Microsoft Edge", "Microsoft Edge", "Microsoft Edge",
        ["microsoft-edge-stable", "microsoft-edge"], Some("microsoft-edge"), "edge"),
    ("Microsoft Edge Beta", "Microsoft Edge Beta", "Microsoft Edge Beta", "Microsoft Edge Beta",
        ["microsoft-edge-beta"], Some("microsoft-edge-beta"), "edge"),
    ("Microsoft Edge Dev", "Microsoft Edge Dev", "Microsoft Edge Dev", "Microsoft Edge Dev",
        ["microsoft-edge-dev"], Some("microsoft-edge-dev"), "edge"),
    ("Arc", "Arc", "Arc", "Arc/User Data", [], None, "chrome"),
    ("Dia", "Dia", "Dia", "Dia/User Data", [], None, "chrome"),
    ("Comet", "Comet", "Comet", "Comet", [], None, "chrome"),
    ("Helium", "Helium", "Helium", "net.imput.helium", ["helium", "helium-browser"], Some("net.imput.helium"), "chrome"),
    ("Vivaldi", "Vivaldi", "Vivaldi", "Vivaldi", ["vivaldi-stable", "vivaldi"], Some("vivaldi"), "vivaldi"),
    ("Opera", "Opera", "Opera", "com.operasoftware.Opera", ["opera"], Some("opera"), "opera"),
    ("Opera GX", "Opera GX", "Opera", "com.operasoftware.OperaGX", [], None, "opera"),
    ("Thorium", "Thorium", "Thorium", "Thorium", ["thorium-browser"], Some("thorium"), "chrome"),
    ("Yandex Browser", "Yandex", "Yandex", "Yandex/YandexBrowser", ["yandex-browser"], Some("yandex-browser"), "chrome"),
    ("Sidekick", "Sidekick", "Sidekick", "Sidekick", [], None, "chrome"),
];

fn application_roots() -> [PathBuf; 2] {
    [PathBuf::from("/Applications"), nx_base::paths::user_home().join("Applications")]
}

/// Installed user-facing Chromium browsers, not Nexus or Playwright builds: `[{name, path}]`.
pub fn detected_user_browsers() -> Vec<Value> {
    let mut candidates: Vec<(&str, String)> = Vec::new();
    for brand in BRANDS {
        if platform_name() == "darwin" {
            let (app, exe) = brand.mac;
            for root in application_roots() {
                let path = root.join(format!("{app}.app/Contents/MacOS/{exe}"));
                candidates.push((brand.name, path.to_string_lossy().into_owned()));
            }
        } else {
            candidates.extend(
                brand.linux.iter().filter_map(|c| which(c)).map(|p| (brand.name, p.to_string_lossy().into_owned())),
            );
        }
    }
    let mut found: Vec<Value> = Vec::new();
    for (name, path) in candidates {
        if Path::new(&path).is_file() && !snap(&path) && !found.iter().any(|item| item["name"] == name) {
            found.push(json!({"name": name, "path": path}));
        }
    }
    found
}

/// The browser browser-use 1.0.2 would launch: an installed Chrome, Chromium or Edge, then Playwright's
/// Chromium. `chrome_only`: Google Chrome alone (what "Use my Chrome profile" drives).
pub fn find_browser(chrome_only: bool) -> Option<(String, PathBuf)> {
    let platform = platform_name();
    find_browser_on(platform, chrome_only, &application_roots(), &which, &playwright_root(platform))
}

/// [`find_browser`] for a platform, its application folders, `PATH` lookup and Playwright cache.
pub fn find_browser_on(
    platform: &str,
    chrome_only: bool,
    applications: &[PathBuf],
    which: &dyn Fn(&str) -> Option<PathBuf>,
    cache: &Path,
) -> Option<(String, PathBuf)> {
    let names: &[&str] = if chrome_only {
        &["Google Chrome"]
    } else {
        &["Google Chrome", "Chromium", "Microsoft Edge", "Google Chrome Canary"]
    };
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for name in names {
        if platform == "darwin" {
            for root in applications {
                found.push(((*name).to_owned(), root.join(format!("{name}.app/Contents/MacOS/{name}"))));
            }
        } else {
            let commands: &[&str] = match *name {
                "Google Chrome" => &["google-chrome-stable", "google-chrome"],
                "Chromium" => &["chromium", "chromium-browser"],
                "Microsoft Edge" => &["microsoft-edge-stable", "microsoft-edge"],
                _ => &[],
            };
            found.extend(commands.iter().filter_map(|c| which(c)).map(|p| ((*name).to_owned(), p)));
        }
    }
    if !chrome_only {
        found.extend(playwright(platform, cache));
    }
    found.into_iter().find(|(_, path)| path.is_file() && !snap(&path.to_string_lossy()))
}

/// What the user's browser lookup reads from the machine.
#[derive(Clone, Debug)]
pub struct Host {
    /// Python's `sys.platform`.
    pub platform: &'static str,
    pub installed: Vec<Value>,
    /// The command lines of running processes, or why they could not be listed.
    pub processes: Result<Vec<String>, String>,
    /// Application Support or `$XDG_CONFIG_HOME`.
    pub config_root: PathBuf,
}

fn running_processes() -> Result<Vec<String>, String> {
    let mut command = Command::new("ps");
    command.args(["-axo", "command"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let mut pipe = child.stdout.take().ok_or("no output")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut pipe, &mut out).map(|_| out)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => break,
            Some(status) => return Err(format!("Command 'ps' returned non-zero {status}")),
            None if Instant::now() >= deadline => {
                // Both only tidy up a child that is being abandoned.
                let _ = child.kill();
                let _ = child.wait();
                return Err("Command 'ps' timed out after 5 seconds".into());
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let out = reader.join().map_err(|_| "no output")?.map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out).lines().map(str::to_owned).collect())
}

impl Host {
    /// Blocking.
    pub fn local() -> Self {
        let home = nx_base::paths::user_home();
        let config_root = if platform_name() == "darwin" {
            home.join("Library/Application Support")
        } else {
            std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from)
        };
        Self {
            platform: platform_name(),
            installed: detected_user_browsers(),
            processes: running_processes(),
            config_root,
        }
    }
}

/// Resolve a selected running browser's existing debugging endpoint; never launch a profile. `Err` is the
/// `ChromeUnreachable` message.
pub fn user_browser_endpoint(settings: &BrowserSettings, host: &Host) -> Result<(String, String), String> {
    let name = settings.user_browser.clone();
    let path = if name == "Custom" {
        settings.user_browser_path.clone()
    } else {
        host.installed
            .iter()
            .find(|item| item["name"] == name.as_str())
            .and_then(|item| item["path"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let brand = BRANDS.iter().find(|b| b.name == name);
    let hint = match brand {
        Some(brand) => format!(
            "In {name}, open {}://inspect/#remote-debugging, enable remote debugging if available, then allow the \
             connection.",
            brand.scheme
        ),
        None => "Enable remote debugging in this browser's inspect page if supported, and allow the connection.".into(),
    };
    if path.is_empty() || !Path::new(&path).is_file() {
        return Err(format!("{name} is not installed or its executable was not found. {hint}"));
    }
    let processes = host
        .processes
        .as_ref()
        .map_err(|error| format!("Could not check whether {name} is running: {error}. {hint}"))?;
    if !processes.iter().any(|line| *line == path || line.starts_with(&format!("{path} "))) {
        return Err(format!("{name} is not running. Start it with your usual profile. {hint}"));
    }
    let relative = brand.and_then(|b| if host.platform == "darwin" { Some(b.mac_profile) } else { b.linux_profile });
    let custom = settings.user_browser_profile.trim();
    if relative.is_none() && custom.is_empty() {
        return Err(format!("Set the custom user-data directory in Settings for {name}. {hint}"));
    }
    let profile = match relative {
        Some(relative) if name != "Custom" => host.config_root.join(relative),
        _ => nx_base::paths::expand_user(&settings.user_browser_profile),
    };
    let read = || -> Option<(u16, String)> {
        let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
        let mut lines = text.lines();
        let port: u16 = lines.next()?.trim().parse().ok().filter(|p| *p > 0)?;
        let endpoint = lines.next()?;
        let id = endpoint.strip_prefix("/devtools/browser/")?;
        (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
            .then(|| (port, endpoint.to_owned()))
    };
    let (port, endpoint) =
        read().ok_or_else(|| format!("{name} remote debugging is not enabled or its port cannot be read. {hint}"))?;
    Ok((name, format!("ws://127.0.0.1:{port}{endpoint}")))
}

/// What the browser tools need on this machine: `uvx` and a browser for Nexus's own, and Google Chrome for
/// `browser: "chrome"` (optional: only that choice needs it).
///
/// `ok` is false when a Nexus browser call would fail to start. `problems` say how to fix each gap. Chrome's
/// remote debugging switch cannot be read from outside Chrome, so `note` only reminds of it. `mode` is
/// deprecated and kept for older clients: "chrome" when `always_allow_chrome` is on, else "own". Blocking.
pub fn requirements(dirs: &Dirs, settings: &BrowserSettings, always_allow_chrome: bool) -> Value {
    let engine = crate::launcher::engine_status(dirs, &settings.engine);
    let chrome = find_browser(true).map(|(name, path)| json!({"name": name, "path": path.to_string_lossy()}));
    requirements_from(find_uvx(), engine, chrome, detected_user_browsers(), always_allow_chrome)
}

pub fn requirements_from(
    uvx: Option<String>,
    engine: Value,
    chrome: Option<Value>,
    user_browsers: Vec<Value>,
    always_allow_chrome: bool,
) -> Value {
    let browser = (!engine["resolved"].is_null()).then(|| json!({"name": engine["name"], "path": engine["binary"]}));
    let mut problems: Vec<Value> = Vec::new();
    if uvx.is_none() {
        problems.push(
            "uvx was not found (it comes with uv, which the Nexus install sets up): install uv from \
             https://docs.astral.sh/uv/ and restart the daemon"
                .into(),
        );
    }
    if browser.is_none() {
        problems.push(if engine["selected"] == engines::AUTO {
            format!("no Chrome, Chromium or Edge was found and Nexus Browser is not installed: {}", install_hint())
                .into()
        } else {
            engine["error"].clone()
        });
    }
    let mut result = serde_json::Map::new();
    let mut put = |key: &str, value: Value| {
        result.insert(key.into(), value);
    };
    put("ok", (uvx.is_some() && browser.is_some()).into());
    put("engine", engine);
    put("mode", if always_allow_chrome { "chrome" } else { "own" }.into());
    put("uvx", uvx.map_or(Value::Null, Value::from));
    put("browser", browser.unwrap_or(Value::Null));
    put("chrome", chrome.unwrap_or(Value::Null));
    put("user_browsers", user_browsers.into());
    put("package", PACKAGE.into());
    put("problems", problems.into());
    put("always_allow_chrome", always_allow_chrome.into());
    put("always_allow_user", always_allow_chrome.into());
    put(
        "note",
        "Nexus Browser uses its own persistent profile; your Chrome profile is never touched. Your Chrome is used only \
         when a session is allowed to (per session, or Always allow) and its remote debugging is on \
         (chrome://inspect/#remote-debugging); Nexus cannot check that switch."
            .into(),
    );
    Value::Object(result)
}
