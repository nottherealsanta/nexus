//! Pinned Chrome for Testing ("Nexus Browser"): install, verify, and the browser paths (`browser_install.py`).
//!
//! Nexus does not bundle a browser. `nexus browser init` (or the consented Settings > Browser download,
//! `POST /api/browser/install`) fetches one pinned Chrome for Testing build into
//! `$NEXUS10_HOME/browser/chromium/<version>/`. Chrome for Testing publishes no sidecar checksum, so the
//! download is verified against the GCS object metadata (`size` and `md5Hash`). The install is atomic:
//! download and unzip into a temporary folder beside the destination, verify, then rename it into place. A
//! failed install leaves a `.failed` marker (state `broken`) and removes its temporary files.
//!
//! The profile (`$NEXUS10_HOME/browser/profile/`) is persistent and shared by every session. The extension
//! skeleton is packaged with Core and copied to `$NEXUS10_HOME/browser/extension/` at launch, refreshed when
//! its contents change.
//!
//! Nexus only downloads on this explicit consent path; a browser tool call never starts a download.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use md5::Md5;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::assets;
use crate::cdp::lock;
use crate::engines;
use crate::util::{hex, token_hex};

pub const VERSION: &str = "158.0.8127.107";
pub const ENGINE_VERSION: &str = "0.1.3";
pub const ENGINE_BASE: &str = "https://github.com/nottherealsanta/nexus-browser-engine/releases/download";
pub const ENGINE_BASE_ENV: &str = "NEXUS_BROWSER_ENGINE_BASE";
const BUCKET: &str = "chrome-for-testing-public";
pub const BASE: &str = "https://storage.googleapis.com/chrome-for-testing-public";
pub const OBJECT_API: &str = "https://storage.googleapis.com/storage/v1/b";
const PROGRESS_BYTES: u64 = 1_000_000;
const PROGRESS_SECONDS: f64 = 0.5;

pub const APP_NAME: &str = "Nexus Browser";
const PREPARED_MARK: &str = ".nexus-browser-prepared"; // beside the app: a file inside it would break the seal
const PREPARED_RECIPE: &str = "1";

#[derive(Debug)]
pub enum InstallError {
    /// The downloaded archive did not match the published size or checksum, or is not what was expected.
    Verify(String),
    /// An install is already running.
    Busy(String),
    Io(String),
    Http(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Verify(m) | Self::Busy(m) | Self::Io(m) | Self::Http(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for InstallError {}

impl From<io::Error> for InstallError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<reqwest::Error> for InstallError {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e.to_string())
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, InstallError> + Send + 'static,
) -> Result<T, InstallError> {
    tokio::task::spawn_blocking(work).await.map_err(|e| InstallError::Io(e.to_string()))?
}

/// One Chrome for Testing build: its platform folder, archive name and binary path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Build {
    pub platform: &'static str,
    pub archive: &'static str,
    pub binary: &'static [&'static str],
}

macro_rules! mac {
    ($dir:literal) => {
        &[$dir, "Google Chrome for Testing.app", "Contents", "MacOS", "Google Chrome for Testing"]
    };
}

/// Python's `sys.platform`.
pub fn platform_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// Python's `platform.machine()`.
pub fn machine() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "arm64",
        ("windows", "x86_64") => "AMD64",
        ("windows", "aarch64") => "ARM64",
        (_, other) => other,
    }
}

pub fn build_for(platform: &str, machine: &str) -> Option<Build> {
    let machine = if platform == "win32" && !["AMD64", "x86"].contains(&machine) { "AMD64" } else { machine };
    let make = |p, a, b| Some(Build { platform: p, archive: a, binary: b });
    match (platform, machine) {
        ("darwin", "arm64") => make("mac-arm64", "chrome-mac-arm64.zip", mac!("chrome-mac-arm64")),
        ("darwin", "x86_64") => make("mac-x64", "chrome-mac-x64.zip", mac!("chrome-mac-x64")),
        ("linux", "x86_64") => make("linux64", "chrome-linux64.zip", &["chrome-linux64", "chrome"]),
        ("linux", "aarch64") => make("linux-arm64", "chrome-linux-arm64.zip", &["chrome-linux-arm64", "chrome"]),
        ("win32", "AMD64") => make("win64", "chrome-win64.zip", &["chrome-win64", "chrome.exe"]),
        ("win32", "x86") => make("win32", "chrome-win32.zip", &["chrome-win32", "chrome.exe"]),
        _ => None,
    }
}

pub fn build() -> Option<Build> {
    build_for(platform_name(), machine())
}

/// Where the browser files live.
#[derive(Clone, Debug)]
pub struct Dirs {
    /// The Nexus home.
    pub home: PathBuf,
    /// Where `install.sh` (or `nexus browser init`) unpacks the CEF engine: `$PREFIX/lib/nexus/browser-engine`.
    pub engine_root: PathBuf,
}

impl Dirs {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        let base = std::env::var("PREFIX")
            .ok()
            .filter(|p| !p.is_empty())
            .map(|p| nx_base::paths::expand_user(&p))
            .unwrap_or_else(|| nx_base::paths::user_home().join(".local"));
        Self { home: home.into(), engine_root: base.join("lib/nexus/browser-engine") }
    }

    pub fn engine_dir(&self, version: &str) -> PathBuf {
        self.engine_root.join(version)
    }

    /// The installed `nexus-browser-engine` executable under `$PREFIX/lib/nexus/browser-engine/<ver>/`.
    pub fn installed_engine_binary(&self, version: &str) -> Option<PathBuf> {
        let root = self.engine_dir(version);
        [root.join("Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine"), root.join("nexus-browser-engine")]
            .into_iter()
            .find(|p| p.is_file())
    }

    pub fn root(&self) -> PathBuf {
        self.home.join("browser")
    }
    pub fn chromium_root(&self) -> PathBuf {
        self.root().join("chromium")
    }
    pub fn install_dir(&self, version: &str) -> PathBuf {
        self.chromium_root().join(version)
    }
    pub fn profile_dir(&self) -> PathBuf {
        self.root().join("profile")
    }
    pub fn extension_dir(&self) -> PathBuf {
        self.root().join("extension")
    }
    pub fn theme_dir(&self) -> PathBuf {
        self.root().join("theme")
    }

    /// The installed Nexus Browser executable.
    pub fn binary(&self, version: &str, build: Option<Build>) -> Option<PathBuf> {
        let build = build.or_else(crate::install::build)?;
        let path = build.binary.iter().fold(self.install_dir(version), |p, part| p.join(part));
        path.is_file().then_some(path)
    }

    /// The branded copy's executable (macOS), or `None` when it has not been prepared.
    pub fn prepared_binary(&self, version: &str, build: Option<Build>) -> Option<PathBuf> {
        let build = build.or_else(crate::install::build)?;
        mac_app(build)?;
        let base = self.install_dir(version).join(build.binary[0]);
        let path = base.join(format!("{APP_NAME}.app/Contents/MacOS/{APP_NAME}"));
        let mark = fs::read_to_string(base.join(PREPARED_MARK)).ok()?;
        (path.is_file() && mark.trim() == PREPARED_RECIPE).then_some(path)
    }

    /// Make (once) a branded copy of the verified Chrome for Testing app and return its executable.
    ///
    /// macOS shows the bundle's name in the Dock, menu bar, Cmd-Tab and Activity Monitor, so the copy is named
    /// `Nexus Browser.app`, its Info.plist and executable are renamed, and it is ad-hoc re-signed (editing the
    /// plist breaks the original signature). The downloaded app stays untouched, so the verified bytes are
    /// never altered and a failed or interrupted preparation falls back to it. Other platforms return `None`.
    /// Blocking.
    pub fn prepare_app(&self, version: &str, build: Option<Build>) -> Option<PathBuf> {
        let build = build.or_else(crate::install::build)?;
        let app = mac_app(build)?;
        if platform_name() != "darwin" {
            return None;
        }
        if let Some(ready) = self.prepared_binary(version, Some(build)) {
            return Some(ready);
        }
        let base = self.install_dir(version).join(build.binary[0]);
        let source = self.install_dir(version).join(app);
        if !source.is_dir() {
            return None;
        }
        let destination = base.join(format!("{APP_NAME}.app"));
        let temporary = base.join(format!(".prepare-{}.app", token_hex(4)));
        let prepare = || -> io::Result<()> {
            let _ = fs::remove_dir_all(&temporary);
            let cloned = std::process::Command::new("cp").arg("-cR").arg(&source).arg(&temporary).output();
            if !cloned.is_ok_and(|o| o.status.success()) {
                let _ = fs::remove_dir_all(&temporary);
                copy_tree(&source, &temporary, true)?;
            }
            let contents = temporary.join("Contents");
            fs::rename(contents.join("MacOS").join(build.binary[4]), contents.join("MacOS").join(APP_NAME))?;
            let plist_path = contents.join("Info.plist");
            let mut info = plist::Value::from_file(&plist_path).map_err(io::Error::other)?;
            let dict = info.as_dictionary_mut().ok_or_else(|| io::Error::other("Info.plist is not a dictionary"))?;
            for key in ["CFBundleName", "CFBundleDisplayName", "CFBundleExecutable"] {
                dict.insert(key.into(), APP_NAME.into());
            }
            dict.insert("CFBundleIdentifier".into(), "app.nexus.browser".into());
            info.to_file_xml(&plist_path).map_err(io::Error::other)?;
            let signed = std::process::Command::new("codesign")
                .args(["--force", "--deep", "--sign", "-"])
                .arg(&temporary)
                .output()?;
            if !signed.status.success() {
                return Err(io::Error::other("codesign failed"));
            }
            let _ = fs::remove_file(base.join(PREPARED_MARK));
            let _ = fs::remove_dir_all(&destination);
            fs::rename(&temporary, &destination)?;
            fs::write(base.join(PREPARED_MARK), format!("{PREPARED_RECIPE}\n"))
        };
        if let Err(error) = prepare() {
            tracing::debug!("the branded browser copy could not be prepared: {error}");
            let _ = fs::remove_dir_all(&temporary);
            return None;
        }
        self.prepared_binary(version, Some(build))
    }

    /// What Core launches: the branded copy when it can be made, else the verified original.
    pub fn launch_binary(&self, version: &str, build: Option<Build>) -> Option<PathBuf> {
        let original = self.binary(version, build)?;
        Some(self.prepare_app(version, build).unwrap_or(original))
    }

    fn failure_marker(&self, version: &str) -> PathBuf {
        self.install_dir(version).join(".failed")
    }

    fn write_failure(&self, error: &str, version: &str) {
        // Best effort: `status()` still reports the failure from memory.
        let _ = fs::create_dir_all(self.install_dir(version))
            .and_then(|()| fs::write(self.failure_marker(version), format!("{error}\n")));
    }

    /// The install as it is on disk: ready, broken (an attempt failed or is partial) or missing.
    pub fn disk_status(&self, version: &str) -> Value {
        if let Some(engine) = self.installed_engine_binary(ENGINE_VERSION) {
            return json!({"state": "ready", "version": ENGINE_VERSION, "path": engine.to_string_lossy()});
        }
        let directory = self.install_dir(version);
        if let Some(found) = self.binary(version, None) {
            return json!({"state": "ready", "version": version, "path": found.to_string_lossy()});
        }
        if directory.exists() {
            let mut result = json!({"state": "broken", "version": version, "path": directory.to_string_lossy()});
            let error = fs::read_to_string(self.failure_marker(version)).unwrap_or_default();
            if !error.trim().is_empty() {
                result["error"] = error.trim().into();
            }
            return result;
        }
        json!({"state": "missing", "version": version, "path": directory.to_string_lossy()})
    }

    /// Copy the packaged extension to its folder in the Nexus home, refreshing it when its contents change.
    /// Blocking.
    pub fn ensure_extension(&self) -> Option<PathBuf> {
        self.ensure_extension_from(&self.packaged("browser_extension"))
    }

    /// An unpacked asset folder; an earlier one when the home cannot be written.
    fn packaged(&self, name: &str) -> PathBuf {
        let root = assets::unpack(&self.home).unwrap_or_else(|error| {
            tracing::warn!("the browser files could not be written: {error}");
            self.root().join("assets")
        });
        root.join(name)
    }

    /// [`Self::ensure_extension`] from another packaged folder. Blocking.
    pub fn ensure_extension_from(&self, source: &Path) -> Option<PathBuf> {
        let copy = ensure_copy(source, &self.extension_dir());
        if let Some(copy) = &copy {
            stamp_version(copy);
        }
        copy
    }

    /// Copy the packaged Nexus theme (an unpacked theme extension) the same way. Blocking.
    pub fn ensure_theme(&self) -> Option<PathBuf> {
        ensure_copy(&self.packaged("browser_theme"), &self.theme_dir())
    }
}

fn mac_app(build: Build) -> Option<PathBuf> {
    (build.binary.len() == 5 && build.binary[1].ends_with(".app"))
        .then(|| Path::new(build.binary[0]).join(build.binary[1]))
}

fn copy_tree(source: &Path, destination: &Path, symlinks: bool) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let (from, to) = (entry.path(), destination.join(entry.file_name()));
        if symlinks && entry.file_type()?.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&from)?, to)?;
        } else if from.is_dir() {
            copy_tree(&from, &to, symlinks)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn files_under(path: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        if path.is_dir() {
            files_under(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn tree_digest(path: &Path) -> io::Result<String> {
    let mut files = Vec::new();
    files_under(path, &mut files)?;
    files.sort();
    let mut digest = Sha256::new();
    for item in files {
        digest.update(item.strip_prefix(path).unwrap_or(&item).as_os_str().as_encoded_bytes());
        digest.update(fs::read(&item)?);
    }
    Ok(hex(&digest.finalize()))
}

/// Make the manifest version follow the contents: Chrome keeps an unpacked extension's service worker script
/// cached in the profile and only refetches it when the version changes (a stale worker ignored `voice-start`).
fn stamp_version(extension: &Path) {
    let manifest = extension.join("manifest.json");
    let stamp = || -> Option<()> {
        let mut data: Value = serde_json::from_str(&fs::read_to_string(&manifest).ok()?).ok()?;
        let marker = fs::read_to_string(extension.join(".nexus-digest")).ok()?;
        let build = u32::from_str_radix(marker.trim().get(..4)?, 16).ok()? + 1;
        let version = data.get("version").and_then(Value::as_str).unwrap_or("0.0").to_owned();
        let base = version.split('.').take(2).collect::<Vec<_>>().join(".");
        let stamped = format!("{base}.{build}");
        if data.get("version").and_then(Value::as_str) != Some(&stamped) {
            data.as_object_mut()?.insert("version".into(), stamped.into());
            let text = nx_base::json::py_dumps(&data, &nx_base::json::PyOptions::default().indented(2));
            fs::write(&manifest, text + "\n").ok()?;
        }
        Some(())
    };
    let _ = stamp(); // an unreadable manifest is left as it is
}

fn ensure_copy(source: &Path, destination: &Path) -> Option<PathBuf> {
    let existing = || destination.join("manifest.json").is_file().then(|| destination.to_owned());
    if !source.join("manifest.json").is_file() {
        return existing();
    }
    let copy = || -> io::Result<()> {
        let digest = tree_digest(source)?;
        let marker = fs::read_to_string(destination.join(".nexus-digest")).unwrap_or_default();
        if destination.join("manifest.json").is_file() && marker.trim() == digest {
            return Ok(());
        }
        let parent = destination.parent().ok_or_else(|| io::Error::other("no parent"))?;
        fs::create_dir_all(parent)?;
        let name = destination.file_name().unwrap_or_default().to_string_lossy();
        let temporary = parent.join(format!(".{name}-{}", token_hex(4)));
        copy_tree(source, &temporary, false)?;
        fs::write(temporary.join(".nexus-digest"), format!("{digest}\n"))?;
        if destination.exists() {
            fs::remove_dir_all(destination)?;
        }
        fs::rename(&temporary, destination)
    };
    match copy() {
        Ok(()) => Some(destination.to_owned()),
        Err(_) => existing(),
    }
}

fn quote(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code =
            (bytes[i] == b'%').then(|| text.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn escape_error(name: &str) -> InstallError {
    InstallError::Verify(format!("the archive has an entry outside the destination: {name}"))
}

/// `..` applied lexically; `None` when the path leaves the root.
fn stays_inside(path: &Path) -> bool {
    let mut depth = 0i64;
    for part in path.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Extract, restoring Unix modes and symlinks. An entry (or link) that leaves the destination fails the install.
fn extract_zip(archive: &Path, destination: &Path) -> Result<(), InstallError> {
    use std::os::unix::fs::PermissionsExt;
    let bad = |e: zip::result::ZipError| InstallError::Verify(format!("the archive cannot be read: {e}"));
    fs::create_dir_all(destination)?;
    let root = destination.canonicalize()?;
    let mut bundle = zip::ZipArchive::new(File::open(archive)?).map_err(bad)?;
    for index in 0..bundle.len() {
        let mut entry = bundle.by_index(index).map_err(bad)?;
        let name = entry.name().to_owned();
        let relative = PathBuf::from(&name);
        if !stays_inside(&relative) || relative.components().any(|c| c == Component::ParentDir) {
            return Err(escape_error(&name));
        }
        let target = destination.join(&relative);
        let mode = entry.unix_mode().unwrap_or(0);
        let folder = if entry.is_dir() { target.as_path() } else { target.parent().unwrap_or(destination) };
        // An earlier symlink must not redirect this entry outside.
        let existing = folder.ancestors().find(|p| p.exists()).unwrap_or(destination);
        if !existing.canonicalize()?.starts_with(&root) {
            return Err(escape_error(&name));
        }
        fs::create_dir_all(folder)?;
        if entry.is_dir() {
            continue;
        }
        if fs::symlink_metadata(&target).is_ok_and(|m| m.is_symlink()) {
            fs::remove_file(&target)?;
        }
        if mode & 0o170000 == 0o120000 {
            let mut link = String::new();
            entry.read_to_string(&mut link)?;
            let from_root = relative.parent().unwrap_or(Path::new("")).join(&link);
            if Path::new(&link).is_absolute() || !stays_inside(&from_root) {
                return Err(escape_error(&name));
            }
            let _ = fs::remove_file(&target);
            std::os::unix::fs::symlink(&link, &target)?;
            // A link through earlier links can leave the root although its text does not.
            if target.canonicalize().is_ok_and(|real| !real.starts_with(&root)) {
                fs::remove_file(&target)?;
                return Err(escape_error(&name));
            }
        } else {
            io::copy(&mut entry, &mut File::create(&target)?)?;
            if mode != 0 {
                fs::set_permissions(&target, fs::Permissions::from_mode(mode & 0o7777))?;
            }
        }
    }
    Ok(())
}

fn extract_tar_gz(archive: &Path, destination: &Path) -> Result<(), InstallError> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(File::open(archive)?));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().into_owned();
        // `unpack_in` refuses entries that would land outside, and reports it as `false`.
        if !entry.unpack_in(destination)? {
            return Err(escape_error(&name));
        }
    }
    Ok(())
}

fn client() -> Result<reqwest::Client, InstallError> {
    Ok(reqwest::Client::builder()
        .user_agent(nx_base::net::DEFAULT_USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(300))
        .build()?)
}

async fn get(url: &str) -> Result<reqwest::Response, InstallError> {
    Ok(client()?.get(url).send().await?.error_for_status()?)
}

/// Publishes a `browser.install` event.
pub type Progress = Arc<dyn Fn(Value) + Send + Sync>;

struct Live {
    state: &'static str,
    bytes: u64,
    total: Option<u64>,
    error: Option<String>,
    task: Option<tokio::task::JoinHandle<()>>,
    emitted: (Instant, u64),
}

/// One install attempt, with the state the API reports while it runs.
pub struct Installer {
    pub dirs: Dirs,
    pub version: String,
    pub build: Option<Build>,
    /// The download and metadata roots (tests point them at a local server).
    pub base_url: String,
    pub api_url: String,
    live: Mutex<Live>,
}

impl Installer {
    pub fn new(dirs: Dirs) -> Self {
        Self {
            dirs,
            version: VERSION.into(),
            build: None,
            base_url: BASE.into(),
            api_url: OBJECT_API.into(),
            live: Mutex::new(Live {
                state: "missing",
                bytes: 0,
                total: None,
                error: None,
                task: None,
                emitted: (Instant::now(), 0),
            }),
        }
    }

    pub fn download_url(&self, build: Build) -> String {
        format!("{}/{}/{}/{}", self.base_url, self.version, build.platform, build.archive)
    }

    pub fn metadata_url(&self, build: Build) -> String {
        let name = quote(&format!("{}/{}/{}", self.version, build.platform, build.archive));
        format!("{}/{BUCKET}/o/{name}", self.api_url)
    }

    pub fn active(&self) -> bool {
        lock(&self.live).task.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn emit(&self, publish: Option<&Progress>) {
        let Some(publish) = publish else { return };
        let data = {
            let live = lock(&self.live);
            let mut data = json!({"state": live.state, "bytes": live.bytes});
            if let Some(total) = live.total {
                data["total"] = total.into();
            }
            if let Some(error) = live.error.as_deref().filter(|e| !e.is_empty()) {
                data["error"] = error.into();
            }
            data
        };
        publish(data);
    }

    fn progress(&self, publish: Option<&Progress>, received: u64) {
        let due = {
            let mut live = lock(&self.live);
            live.bytes = received;
            let (at, bytes) = live.emitted;
            let due =
                received - bytes.min(received) >= PROGRESS_BYTES || at.elapsed().as_secs_f64() >= PROGRESS_SECONDS;
            if due {
                live.emitted = (Instant::now(), received);
            }
            due
        };
        if due {
            self.emit(publish);
        }
    }

    fn set(&self, state: &'static str, bytes: u64, total: Option<u64>, error: Option<String>) {
        let mut live = lock(&self.live);
        (live.state, live.bytes, live.total, live.error) = (state, bytes, total, error);
    }

    async fn fetch(&self, build: Build, temporary: &Path, publish: Option<&Progress>) -> Result<u64, InstallError> {
        let metadata: Value = serde_json::from_slice(&get(&self.metadata_url(build)).await?.bytes().await?)
            .map_err(|e| InstallError::Http(e.to_string()))?;
        let size = &metadata["size"];
        let total: u64 = size
            .as_u64()
            .or_else(|| size.as_str().and_then(|s| s.parse().ok()))
            .ok_or_else(|| InstallError::Http("'size'".into()))?;
        let published = metadata["md5Hash"].as_str().ok_or_else(|| InstallError::Http("'md5Hash'".into()))?;
        lock(&self.live).total = Some(total);
        self.emit(publish);
        let archive = temporary.join(build.archive);
        let mut digest = Md5::new();
        let mut received = 0u64;
        {
            let mut response = get(&self.download_url(build)).await?;
            let mut sink = tokio::fs::File::create(&archive).await?;
            while let Some(chunk) = response.chunk().await? {
                tokio::io::AsyncWriteExt::write_all(&mut sink, &chunk).await?;
                digest.update(&chunk);
                received += chunk.len() as u64;
                self.progress(publish, received);
            }
            tokio::io::AsyncWriteExt::flush(&mut sink).await?;
        }
        if received != total {
            return Err(InstallError::Verify(format!("downloaded {received} bytes, expected {total}")));
        }
        if base64::engine::general_purpose::STANDARD.encode(digest.finalize()) != published {
            return Err(InstallError::Verify("download checksum did not match the published md5".into()));
        }
        Ok(total)
    }

    async fn install(&self, publish: Option<&Progress>) -> Result<(), InstallError> {
        let build = self.build.or_else(build).ok_or_else(|| {
            InstallError::Verify(format!("Chrome for Testing is not published for {}/{}", platform_name(), machine()))
        })?;
        let destination = self.dirs.install_dir(&self.version);
        if self.dirs.binary(&self.version, Some(build)).is_some() {
            let mut live = lock(&self.live);
            (live.state, live.error) = ("ready", None);
            drop(live);
            self.emit(publish);
            return Ok(());
        }
        let temporary = self.dirs.chromium_root().join(format!(".install-{}", token_hex(6)));
        // The guard removes the temporary folder however this future ends; it is made where the folder is, so
        // that a future dropped while that runs still drops it.
        let guard = {
            let (destination, temporary) = (destination.clone(), temporary.clone());
            blocking(move || {
                let _ = fs::remove_dir_all(&destination);
                fs::create_dir_all(&temporary)?;
                Ok(Temporary(temporary))
            })
            .await?
        };
        let total = self.fetch(build, &temporary, publish).await?;
        blocking(move || {
            let _guard = guard;
            let extracted = temporary.join("extracted");
            extract_zip(&temporary.join(build.archive), &extracted)?;
            if !build.binary.iter().fold(extracted.clone(), |p, part| p.join(part)).is_file() {
                return Err(InstallError::Verify("the archive does not contain the expected Chrome binary".into()));
            }
            let _ = fs::remove_dir_all(&destination);
            Ok(fs::rename(&extracted, &destination)?)
        })
        .await?;
        self.set("ready", total, Some(total), None);
        self.emit(publish);
        Ok(())
    }

    /// Install the pinned build. Sets `ready` or `broken`; returns the failure.
    pub async fn run(&self, publish: Option<&Progress>) -> Result<(), InstallError> {
        self.set("downloading", 0, None, None);
        lock(&self.live).emitted = (Instant::now(), 0);
        self.emit(publish);
        let result = self.install(publish).await;
        if let Err(error) = &result {
            let message = error.to_string();
            {
                let mut live = lock(&self.live);
                (live.state, live.error) = ("broken", Some(message.clone()));
            }
            self.dirs.write_failure(&message, &self.version);
            self.emit(publish);
        }
        result
    }

    /// The install state for `GET /api/browser`: missing, downloading, ready or broken.
    pub fn status(&self) -> Value {
        let mut result = self.dirs.disk_status(VERSION);
        let active = self.active();
        let live = lock(&self.live);
        if active || live.state == "downloading" {
            let mut running = json!({"state": "downloading", "version": VERSION, "path": result["path"],
                                     "bytes": live.bytes});
            if let Some(total) = live.total {
                running["total"] = total.into();
            }
            if let Some(error) = &live.error {
                running["error"] = error.as_str().into();
            }
            return running;
        }
        if live.state == "broken"
            && result["state"] == "missing"
            && let Some(error) = &live.error
        {
            result["state"] = "broken".into();
            result["error"] = error.as_str().into();
        }
        result
    }

    /// Begin the consented download; 202/409 behaviour belongs to the caller. Returns the new status.
    pub fn start(self: &Arc<Self>, publish: Option<Progress>) -> Result<Value, InstallError> {
        {
            let mut live = lock(&self.live);
            if live.task.as_ref().is_some_and(|t| !t.is_finished()) {
                return Err(InstallError::Busy("a Nexus Browser download is already running".into()));
            }
            (live.state, live.bytes, live.total, live.error) = ("downloading", 0, None, None);
            let me = self.clone();
            live.task = Some(tokio::spawn(async move {
                // The failure is in `status()` and the `browser.install` event.
                let _ = me.run(publish.as_ref()).await;
            }));
        }
        Ok(self.status())
    }
}

struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn engine_platform() -> Option<(&'static str, &'static str)> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        _ => return None,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        _ => return None,
    };
    Some((os, arch))
}

pub fn engine_base() -> String {
    let base = std::env::var(ENGINE_BASE_ENV).ok().filter(|b| !b.is_empty());
    base.as_deref().unwrap_or(ENGINE_BASE).trim_end_matches('/').to_owned()
}

fn file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = rest.find('/').map_or("", |at| &rest[at..]);
    Some(PathBuf::from(unquote(path.split(['?', '#']).next().unwrap_or(""))))
}

/// `(received, total)`.
pub type ByteProgress = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;

async fn fetch_bytes(url: &str) -> Result<Vec<u8>, InstallError> {
    if let Some(path) = file_url_path(url) {
        return Ok(tokio::fs::read(path).await?);
    }
    Ok(get(url).await?.bytes().await?.to_vec())
}

async fn fetch_to(url: &str, destination: &Path, publish: Option<&ByteProgress>) -> Result<(), InstallError> {
    if let Some(source) = file_url_path(url) {
        let length = tokio::fs::copy(source, destination).await?;
        if let Some(publish) = publish {
            publish(length, Some(length));
        }
        return Ok(());
    }
    let mut response = get(url).await?;
    let total = response.content_length();
    let mut received = 0u64;
    let mut sink = tokio::fs::File::create(destination).await?;
    while let Some(chunk) = response.chunk().await? {
        tokio::io::AsyncWriteExt::write_all(&mut sink, &chunk).await?;
        received += chunk.len() as u64;
        if let Some(publish) = publish {
            publish(received, total);
        }
    }
    tokio::io::AsyncWriteExt::flush(&mut sink).await?;
    Ok(())
}

/// Download, verify against SHA256SUMS, and atomically unpack the pinned CEF engine.
///
/// Returns the installed executable path, or `None` when no asset is published for this platform.
pub async fn install_engine(
    dirs: &Dirs,
    base: &str,
    version: &str,
    publish: Option<&ByteProgress>,
) -> Result<Option<PathBuf>, InstallError> {
    let Some((os, arch)) = engine_platform() else { return Ok(None) };
    let asset = format!("nexus-browser-engine-{version}-{os}-{arch}.tar.gz");
    let base = format!("{base}/v{version}");
    let sums = String::from_utf8(fetch_bytes(&format!("{base}/SHA256SUMS")).await?)
        .map_err(|e| InstallError::Verify(e.to_string()))?;
    let expected = sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let (digest, name) = (parts.next()?, parts.next()?);
        (name.trim_start_matches('*') == asset).then(|| digest.to_owned())
    });
    let Some(expected) = expected else { return Ok(None) };
    let temporary = dirs.engine_root.join(format!(".install-{}", token_hex(6)));
    let guard = {
        let temporary = temporary.clone();
        blocking(move || {
            fs::create_dir_all(&temporary)?;
            Ok(Temporary(temporary))
        })
        .await?
    };
    let archive = temporary.join(&asset);
    fetch_to(&format!("{base}/{asset}"), &archive, publish).await?;
    let destination = dirs.engine_dir(version);
    let name = asset.clone();
    blocking(move || {
        let _guard = guard;
        let mut digest = Sha256::new();
        let mut handle = File::open(&archive)?;
        let mut chunk = vec![0; 1024 * 1024];
        loop {
            let read = handle.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            digest.update(&chunk[..read]);
        }
        if hex(&digest.finalize()) != expected {
            return Err(InstallError::Verify(format!(
                "the checksum of {name} does not match SHA256SUMS; nothing was installed"
            )));
        }
        let stage = temporary.join("stage");
        fs::create_dir(&stage)?;
        extract_tar_gz(&archive, &stage)?;
        let _ = fs::remove_dir_all(&destination);
        Ok(fs::rename(&stage, &destination)?)
    })
    .await?;
    match dirs.installed_engine_binary(version) {
        Some(found) => Ok(Some(found)),
        None => {
            Err(InstallError::Verify(format!("{asset} did not contain the expected nexus-browser-engine executable")))
        }
    }
}

fn print_progress(name: &str, received: u64, total: Option<u64>) {
    let megabytes = |n: u64| n as f64 / 1_000_000.0;
    match total.filter(|t| *t > 0) {
        Some(total) => print!(
            "\r› Downloading {name}: {}% ({:.1}/{:.1} MB)",
            received.saturating_mul(100) / total,
            megabytes(received),
            megabytes(total)
        ),
        None => print!("\r› Downloading {name}: {:.1} MB", megabytes(received)),
    }
    let _ = io::stdout().flush(); // progress only
}

/// Where [`init`] downloads from; tests point it at local files and servers.
#[derive(Clone, Debug)]
pub struct Sources {
    pub engine_base: String,
    pub base_url: String,
    pub api_url: String,
    pub version: String,
    pub build: Option<Build>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            engine_base: engine_base(),
            base_url: BASE.into(),
            api_url: OBJECT_API.into(),
            version: VERSION.into(),
            build: None,
        }
    }
}

/// `2` means no asset exists for this platform.
async fn init_engine(dirs: &Dirs, sources: &Sources) -> i32 {
    let progress: ByteProgress = Arc::new(|received, total| {
        print_progress(&format!("Nexus Browser Engine {ENGINE_VERSION}"), received, total);
    });
    match install_engine(dirs, &sources.engine_base, ENGINE_VERSION, Some(&progress)).await {
        Ok(Some(found)) => {
            println!();
            println!("Nexus Browser Engine {ENGINE_VERSION} installed at {}.", found.display());
            println!(
                "It starts with the first browser tool call; its profile lives under {}.",
                dirs.profile_dir().display()
            );
            0
        }
        Ok(None) => 2,
        Err(error) => {
            eprintln!("\nNexus Browser Engine install failed: {error}");
            1
        }
    }
}

async fn init_chrome_for_testing(dirs: &Dirs, sources: &Sources) -> i32 {
    let version = sources.version.clone();
    let progress: Progress = Arc::new(move |data| match data["state"].as_str() {
        Some("downloading") => print_progress(
            &format!("Nexus Browser {version}"),
            data["bytes"].as_u64().unwrap_or(0),
            data["total"].as_u64(),
        ),
        Some("ready") => println!(),
        Some("broken") => {
            eprintln!("\nNexus Browser install failed: {}", data["error"].as_str().unwrap_or("unknown error"));
        }
        _ => {}
    });
    let mut installer = Installer::new(dirs.clone());
    (installer.version, installer.build) = (sources.version.clone(), sources.build);
    (installer.base_url, installer.api_url) = (sources.base_url.clone(), sources.api_url.clone());
    if installer.run(Some(&progress)).await.is_err() {
        return 1; // `progress` already printed the reason
    }
    let version = &sources.version;
    let found = dirs.binary(version, sources.build).map_or_else(|| "None".into(), |p| p.display().to_string());
    println!("Nexus Browser {version} installed at {found}.");
    println!(
        "It starts with the first browser tool call, headed and minimised on a display host and headless on a \
         displayless one; its profile and extension live under {}.",
        dirs.root().display()
    );
    0
}

/// `nexus browser init`: install the selected engine.
///
/// No `engine` keeps the original behaviour: the CEF engine, falling back to Chrome for Testing only when no
/// engine asset is published for this platform. An explicit engine never falls back to another one.
pub async fn init(dirs: &Dirs, engine: Option<&str>) -> i32 {
    init_from(dirs, engine, &Sources::default()).await
}

pub async fn init_from(dirs: &Dirs, engine: Option<&str>, sources: &Sources) -> i32 {
    match engine {
        None => match init_engine(dirs, sources).await {
            2 => init_chrome_for_testing(dirs, sources).await,
            status => status,
        },
        Some(engines::CEF) => match init_engine(dirs, sources).await {
            2 => {
                eprintln!(
                    "No nexus-browser-engine release is published for this platform; nothing was installed. \
                     Install Chrome for Testing with `nexus browser init --engine chrome-for-testing`, or set \
                     browser.engine = chrome-for-testing."
                );
                1
            }
            status => status,
        },
        Some(engines::CHROME_FOR_TESTING) => init_chrome_for_testing(dirs, sources).await,
        Some(other) => {
            eprintln!("Unknown browser engine {}; choose cef or chrome-for-testing.", nx_base::compat::py_repr(other));
            2
        }
    }
}

#[cfg(test)]
mod user_agent_tests {
    use super::*;

    #[tokio::test]
    async fn browser_download_names_itself() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut stream = listener.accept().unwrap().0;
            let mut head = Vec::new();
            let mut chunk = [0; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                head.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            String::from_utf8(head).unwrap()
        });
        assert!(get(&url).await.is_err());
        assert!(server.join().unwrap().contains("user-agent: python-httpx/0.28.1\r\n"));
    }
}
