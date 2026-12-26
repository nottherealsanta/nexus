//! `test_browser_install.py`: install, verify, launch arguments and engine discovery.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use nx_browser::engines;
use nx_browser::install::*;
use nx_browser::launcher::{self, LaunchedSpec};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::support::*;

const BUILD: Build = Build { platform: "testplat", archive: "chrome-test.zip", binary: &["chrome-test", "chrome"] };

/// Serves what `route` says for each request path; `None` sends half a body and then stalls.
pub async fn serve(route: impl Fn(&str) -> Option<Vec<u8>> + Send + 'static) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut stalled = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 4096];
            let n = stream.read(&mut request).await.unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..n]).into_owned();
            let body = route(line.split(' ').nth(1).unwrap_or_default());
            let length = body.as_ref().map_or(1000, Vec::len);
            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n");
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body.as_deref().unwrap_or(b"half")).await;
            if body.is_none() {
                stalled.push(stream);
            }
        }
    });
    url
}

/// `(name, mode, contents)`; a mode of `0o12xxxx` makes a symlink.
fn zip_of(entries: &[(&str, u32, &str)]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(&mut out);
    for (name, mode, contents) in entries {
        let options = zip::write::SimpleFileOptions::default().unix_permissions(mode & 0o7777);
        if mode & 0o170000 == 0o120000 {
            writer.add_symlink(*name, *contents, options).unwrap();
        } else {
            writer.start_file(*name, options).unwrap();
            writer.write_all(contents.as_bytes()).unwrap();
        }
    }
    writer.finish().unwrap();
    out.into_inner()
}

fn archive() -> Vec<u8> {
    zip_of(&[("chrome-test/chrome", 0o100755, "#!/bin/sh\nexit 0\n"), ("chrome-test/current", 0o120777, "chrome")])
}

fn md5(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(<md5::Md5 as md5::Digest>::digest(data))
}

async fn mirror(payload: Vec<u8>, size: usize, digest: String) -> String {
    let meta = json!({"size": size.to_string(), "md5Hash": digest}).to_string().into_bytes();
    serve(move |path| Some(if path.contains("/o/") { meta.clone() } else { payload.clone() })).await
}

fn installer(home: &Path, url: &str) -> Arc<Installer> {
    let mut installer = Installer::new(dirs(home));
    (installer.version, installer.build) = ("9.9.9".into(), Some(BUILD));
    (installer.base_url, installer.api_url) = (url.into(), url.into());
    Arc::new(installer)
}

fn events() -> (Progress, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let into = seen.clone();
    (Arc::new(move |data| locked(&into).push(data)), seen)
}

fn leftovers(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(".install-")).collect()
}

#[tokio::test]
async fn install_downloads_verifies_renames_atomically_and_is_then_reused() {
    let home = tempfile::tempdir().unwrap();
    let payload = archive();
    let url = mirror(payload.clone(), payload.len(), md5(&payload)).await;
    let first = installer(home.path(), &url);
    let (publish, seen) = events();
    first.run(Some(&publish)).await.unwrap();

    let installed = first.dirs.binary("9.9.9", Some(BUILD)).unwrap();
    assert_ne!(std::fs::metadata(&installed).unwrap().permissions().mode() & 0o111, 0);
    assert!(installed.with_file_name("current").is_symlink());
    let seen = locked(&seen).clone();
    assert_eq!(seen[0]["state"], "downloading");
    let last = seen.last().unwrap();
    assert_eq!((last["state"].as_str(), last["bytes"].as_u64()), (Some("ready"), Some(payload.len() as u64)));
    assert_eq!(last["total"], last["bytes"]);
    assert!(leftovers(&first.dirs.chromium_root()).is_empty());

    // Nothing answers there: a ready install must not download again.
    let second = installer(home.path(), "http://127.0.0.1:1");
    let (publish, seen) = events();
    second.run(Some(&publish)).await.unwrap();
    assert_eq!(locked(&seen).last().unwrap()["state"], "ready");
}

#[tokio::test]
async fn a_checksum_or_size_mismatch_is_broken_and_cleans_its_temporary_files() {
    for (size_error, digest, needle) in
        [(0, Some("not the archive"), "checksum"), (5, None, "expected")]
    {
        let home = tempfile::tempdir().unwrap();
        let payload = archive();
        let digest = md5(digest.map_or(payload.as_slice(), str::as_bytes));
        let url = mirror(payload.clone(), payload.len() + size_error, digest).await;
        let broken = installer(home.path(), &url);
        let (publish, seen) = events();
        let error = broken.run(Some(&publish)).await.unwrap_err();
        assert!(matches!(error, InstallError::Verify(_)) && error.to_string().contains(needle), "{error}");
        let last = locked(&seen).last().unwrap().clone();
        assert!(last["state"] == "broken" && last["error"].as_str().unwrap().contains(needle), "{last}");
        assert!(broken.dirs.install_dir("9.9.9").join(".failed").is_file());
        assert!(broken.dirs.binary("9.9.9", Some(BUILD)).is_none());
        assert!(leftovers(&broken.dirs.chromium_root()).is_empty());
        assert_eq!(broken.dirs.disk_status("9.9.9")["state"], "broken");
    }
}

#[tokio::test]
async fn an_archive_cannot_write_or_link_outside_its_folder() {
    let cases: [&[(&str, u32, &str)]; 5] = [
        &[("../../escape", 0o100644, "x")],
        &[("/tmp/nx-browser-escape", 0o100644, "x")],
        &[("chrome-test/out", 0o120777, "../../..")],
        &[("chrome-test/out", 0o120777, "/etc")],
        // Each link stays inside by its text; followed one through the other the second one does not.
        &[("chrome-test/up", 0o120777, ".."), ("chrome-test/out", 0o120777, "up/..")],
    ];
    for entries in cases {
        let home = tempfile::tempdir().unwrap();
        let payload = zip_of(entries);
        let url = mirror(payload.clone(), payload.len(), md5(&payload)).await;
        let installer = installer(home.path(), &url);
        let error = installer.run(None).await.unwrap_err().to_string();
        assert!(error.contains("outside the destination"), "{entries:?}: {error}");
        assert!(!home.path().join("browser/chromium/escape").exists());
        assert!(!home.path().join("browser/escape").exists());
        assert!(leftovers(&installer.dirs.chromium_root()).is_empty(), "{entries:?}");
    }
    assert!(!Path::new("/tmp/nx-browser-escape").exists());
}

#[tokio::test]
async fn an_interrupted_install_leaves_no_files_and_the_next_one_replaces_the_partial_folder() {
    let home = tempfile::tempdir().unwrap();
    let meta = json!({"size": "1000", "md5Hash": "x"}).to_string().into_bytes();
    let url = serve(move |path| path.contains("/o/").then(|| meta.clone())).await;
    let stuck = installer(home.path(), &url);
    let (publish, seen) = events();
    let running = tokio::spawn({
        let stuck = stuck.clone();
        async move { stuck.run(Some(&publish)).await }
    });
    let archive_path = |root: PathBuf| leftovers(&root).first().map(|n| root.join(n).join(BUILD.archive));
    while !archive_path(stuck.dirs.chromium_root()).is_some_and(|p| p.is_file()) {
        tokio::task::yield_now().await;
    }
    assert_eq!(locked(&seen)[0]["state"], "downloading");
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert!(leftovers(&stuck.dirs.chromium_root()).is_empty());

    // A partial folder from a killed daemon: broken until a later install replaces it.
    let partial = stuck.dirs.install_dir("9.9.9");
    std::fs::create_dir_all(partial.join("chrome-test")).unwrap();
    std::fs::write(partial.join("chrome-test/half"), "x").unwrap();
    assert_eq!(stuck.dirs.disk_status("9.9.9")["state"], "broken");
    let payload = archive();
    let url = mirror(payload.clone(), payload.len(), md5(&payload)).await;
    let again = installer(home.path(), &url);
    again.run(None).await.unwrap();
    assert!(!partial.join("chrome-test/half").exists() && !partial.join(".failed").exists());
    assert!(again.dirs.binary("9.9.9", Some(BUILD)).is_some());
}

#[tokio::test]
async fn a_second_start_is_busy_and_status_shows_the_download() {
    let home = tempfile::tempdir().unwrap();
    let meta = json!({"size": "1000", "md5Hash": "x"}).to_string().into_bytes();
    let url = serve(move |path| path.contains("/o/").then(|| meta.clone())).await;
    let installer = installer(home.path(), &url);
    let (publish, _) = events();
    assert_eq!(installer.start(Some(publish)).unwrap()["state"], "downloading");
    assert!(installer.active());
    let busy = installer.start(None).unwrap_err();
    assert!(matches!(busy, InstallError::Busy(_)) && busy.to_string().contains("already running"), "{busy}");
    assert_eq!(installer.status()["version"], VERSION);
}

#[test]
fn launch_arguments_are_the_spike_recipe() {
    let (profile, extension, theme) = (Path::new("/p"), Path::new("/ext"), Path::new("/theme"));
    let args = launcher::launch_args(profile, Some(extension), false, None);
    for flag in [
        "--user-data-dir=/p",
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-startup-window",
        "--load-extension=/ext",
        "--disable-extensions-except=/ext",
        "--disable-background-timer-throttling",
        "--disable-renderer-backgrounding",
        "--disable-backgrounding-occluded-windows",
        "--use-mock-keychain",
    ] {
        assert!(args.iter().any(|a| a == flag), "{flag}");
    }
    assert!(!args.iter().any(|a| a == "--headless=new" || a == "--window-size=1440,900"));
    let headless = launcher::launch_args(profile, None, true, None);
    assert!(headless.iter().any(|a| a == "--headless=new") && headless.iter().any(|a| a == "--window-size=1440,900"));
    assert!(!headless.iter().any(|a| a.starts_with("--load-extension")));
    let themed = launcher::launch_args(profile, Some(extension), false, Some(theme));
    assert!(themed.iter().any(|a| a == "--load-extension=/ext,/theme"));
}

#[test]
fn display_detection_decides_headed_or_headless() {
    let with = |platform, set: &'static [&str]| launcher::has_display_for(platform, |name| set.contains(&name));
    assert!(!with("darwin", &["SSH_CONNECTION"]));
    assert!(with("darwin", &[]));
    assert!(!with("linux", &[]));
    assert!(with("linux", &["DISPLAY"]) && with("linux", &["WAYLAND_DISPLAY"]));
    assert!(with("win32", &[]));
}

#[test]
fn the_packaged_extension_is_copied_refreshed_and_versioned_by_its_contents() {
    let home = tempfile::tempdir().unwrap();
    let dirs = dirs(home.path());
    let source = home.path().join("packaged");
    std::fs::create_dir_all(source.join("nested")).unwrap();
    std::fs::write(source.join("manifest.json"), r#"{"manifest_version": 3, "version": "0.1.0"}"#).unwrap();
    std::fs::write(source.join("nested/content.js"), "// one").unwrap();
    let destination = dirs.ensure_extension_from(&source).unwrap();
    assert_eq!(destination, dirs.extension_dir());
    let content = || std::fs::read_to_string(destination.join("nested/content.js")).unwrap();
    let version = || -> String {
        let text = std::fs::read_to_string(destination.join("manifest.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["version"].as_str().unwrap().to_owned()
    };
    assert_eq!(content(), "// one");
    let one = version();
    dirs.ensure_extension_from(&source).unwrap();
    assert_eq!(version(), one);
    std::fs::write(source.join("nested/content.js"), "// two").unwrap();
    dirs.ensure_extension_from(&source).unwrap();
    assert_eq!(content(), "// two");
    assert_ne!(version(), one);

    let theme = dirs.ensure_theme().unwrap();
    assert_eq!(theme, dirs.theme_dir());
    assert!(std::fs::read_to_string(theme.join("manifest.json")).unwrap().contains("\"theme\""));
    assert_eq!(dirs.ensure_theme(), Some(theme));
}

#[test]
fn the_packaged_extension_is_loadable_and_holds_no_secrets() {
    let home = tempfile::tempdir().unwrap();
    let copy = dirs(home.path()).ensure_extension().unwrap();
    let read = |name: &str| std::fs::read_to_string(copy.join(name)).unwrap();
    let manifest: Value = serde_json::from_str(&read("manifest.json")).unwrap();
    assert_eq!(manifest["manifest_version"], 3);
    assert!(copy.join(manifest["background"]["service_worker"].as_str().unwrap()).is_file());
    for script in manifest["content_scripts"].as_array().unwrap() {
        assert!(copy.join(script["js"][0].as_str().unwrap()).is_file());
    }
    assert!(!copy.join("config.json").exists());
    let permissions = manifest["permissions"].as_array().unwrap();
    assert!(permissions.contains(&json!("tabs")) && permissions.contains(&json!("debugger")));
    assert!(manifest.get("web_accessible_resources").is_none());
    assert!(!read("background.js").contains("attach("));
    let content = read("content.js");
    for needle in [
        "'Enter sends · Shift+Enter newline · Hold Space to talk'",
        "voiceUnavailable(id), 8000",
        "pop-stack",
        "e.metaKey || e.ctrlKey",
        "pins.length >= MAX_PINS",
        "pins.filter((p) => p.comment.trim()).length",
        "popPin.fresh = false;\n    closePopover();\n    refreshActions();",
    ] {
        assert!(content.contains(needle), "{needle}");
    }
    assert!(!content.contains("'Hold Space to talk'"));
    assert!(read("offscreen.js").contains("respond({ ok: true })") && read("background.js").contains("ack.ok"));

    launcher::write_extension_config(&copy, &json!({"token": "a"})).unwrap();
    launcher::write_extension_config(&copy, &json!({"token": "b"})).unwrap();
    assert!(read("config.json").contains("\"b\""));
    assert_eq!(std::fs::metadata(copy.join("config.json")).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn prepare_app_is_a_noop_without_a_mac_app() {
    let home = tempfile::tempdir().unwrap();
    let linux = Build { platform: "linux64", archive: "c.zip", binary: &["chrome-linux64", "chrome"] };
    assert_eq!(dirs(home.path()).prepare_app("9.9.9", Some(linux)), None);
}

fn script(path: &Path, text: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_owned()
}

#[test]
fn engine_discovery_handles_binary_app_bundle_installed_release_and_missing() {
    let home = tempfile::tempdir().unwrap();
    let dirs = dirs(home.path());
    assert_eq!(launcher::engine_binary(&dirs, None).unwrap(), None);
    let exe = script(&home.path().join("nexus-browser-engine"), "#!/bin/sh\n");
    assert_eq!(launcher::engine_binary(&dirs, exe.to_str()).unwrap(), Some(exe));
    let app = home.path().join("Nexus Browser Engine.app");
    let inner = script(&app.join("Contents/MacOS/nexus-browser-engine"), "#!/bin/sh\n");
    assert_eq!(launcher::engine_binary(&dirs, app.to_str()).unwrap(), Some(inner));
    assert!(launcher::engine_binary(&dirs, home.path().join("missing").to_str()).is_err());

    let installed = dirs.engine_dir(ENGINE_VERSION).join("Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine");
    script(&installed, "#!/bin/sh\n");
    assert_eq!(launcher::engine_binary(&dirs, None).unwrap(), Some(installed.clone()));
    assert_eq!(dirs.disk_status(VERSION)["state"], "ready");
    if std::env::var_os(launcher::ENGINE_ENV).is_none() {
        let found = launcher::resolve_engine(&dirs, engines::AUTO).unwrap();
        assert_eq!((found.engine, found.name.as_str(), found.binary), (engines::CEF, "Nexus Browser", installed));
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../install.sh");
    let text = std::fs::read_to_string(script).unwrap();
    let pinned = text.lines().find_map(|l| l.strip_prefix("ENGINE_VERSION=")).unwrap();
    assert_eq!(pinned.trim(), ENGINE_VERSION);
}

/// A release folder under `root` for `version`, holding an engine archive and its `SHA256SUMS`.
fn release(root: &Path, version: &str) -> PathBuf {
    let folder = root.join(format!("v{version}"));
    std::fs::create_dir_all(&folder).unwrap();
    let os = if cfg!(target_os = "macos") { "darwin" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
    let asset = folder.join(format!("nexus-browser-engine-{version}-{os}-{arch}.tar.gz"));
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), Default::default()));
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o755);
    header.set_cksum();
    let name = "Nexus Browser Engine.app/Contents/MacOS/nexus-browser-engine";
    tar.append_data(&mut header, name, &b"ok"[..]).unwrap();
    let bytes = tar.into_inner().unwrap().finish().unwrap();
    std::fs::write(&asset, &bytes).unwrap();
    let sum: String = <sha2::Sha256 as sha2::Digest>::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    let file = asset.file_name().unwrap().to_str().unwrap();
    std::fs::write(folder.join("SHA256SUMS"), format!("{sum}  {file}\n")).unwrap();
    asset
}

#[tokio::test]
async fn the_engine_installs_from_a_mirror_and_a_tampered_or_cut_off_archive_installs_nothing() {
    let mirror_dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let dirs = dirs(home.path());
    let asset = release(mirror_dir.path(), "1");
    let base = format!("file://{}", mirror_dir.path().display());
    let found = install_engine(&dirs, &base, "1", None).await.unwrap().unwrap();
    assert_eq!(dirs.installed_engine_binary("1"), Some(found.clone()));

    std::fs::write(&asset, b"bad").unwrap();
    let error = install_engine(&dirs, &base, "1", None).await.unwrap_err().to_string();
    assert!(error.contains("SHA256SUMS"), "{error}");
    assert!(found.is_file(), "a failed replacement keeps the installed engine");
    assert!(leftovers(&dirs.engine_root).is_empty());

    // Interrupted while the asset downloads.
    let sums = std::fs::read(asset.parent().unwrap().join("SHA256SUMS")).unwrap();
    let url = serve(move |path| path.ends_with("SHA256SUMS").then(|| sums.clone())).await;
    let fresh = tempfile::tempdir().unwrap();
    let other = crate::support::dirs(fresh.path());
    let running = tokio::spawn({
        let other = other.clone();
        async move { install_engine(&other, &url, "1", None).await.map(|_| ()) }
    });
    while !leftovers(&other.engine_root).iter().any(|n| other.engine_root.join(n).read_dir().unwrap().count() > 0) {
        tokio::task::yield_now().await;
    }
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert!(leftovers(&other.engine_root).is_empty() && !other.engine_dir("1").exists());
}

#[tokio::test]
async fn init_with_an_explicit_engine_installs_only_that_engine() {
    let mirror_dir = tempfile::tempdir().unwrap();
    release(mirror_dir.path(), ENGINE_VERSION);
    let payload = archive();
    let url = mirror(payload.clone(), payload.len(), md5(&payload)).await;
    let sources = Sources {
        engine_base: format!("file://{}", mirror_dir.path().display()),
        base_url: url.clone(),
        api_url: url,
        version: "9.9.9".into(),
        build: Some(BUILD),
    };
    let home = tempfile::tempdir().unwrap();
    let cef = dirs(home.path());
    assert_eq!(init_from(&cef, Some(engines::CEF), &sources).await, 0);
    assert!(cef.installed_engine_binary(ENGINE_VERSION).is_some() && !cef.install_dir("9.9.9").exists());

    let home = tempfile::tempdir().unwrap();
    let chrome = dirs(home.path());
    assert_eq!(init_from(&chrome, Some(engines::CHROME_FOR_TESTING), &sources).await, 0);
    assert!(chrome.binary("9.9.9", Some(BUILD)).is_some() && !chrome.engine_root.exists());

    // No engine asset for this platform: explicit cef does not fall back, no choice does.
    let empty = mirror_dir.path().join(format!("v{ENGINE_VERSION}/SHA256SUMS"));
    std::fs::write(empty, "").unwrap();
    let home = tempfile::tempdir().unwrap();
    let none = dirs(home.path());
    assert_eq!(init_from(&none, Some(engines::CEF), &sources).await, 1);
    assert!(!none.install_dir("9.9.9").exists());
    assert_eq!(init_from(&none, None, &sources).await, 0);
    assert!(none.binary("9.9.9", Some(BUILD)).is_some());
    assert_eq!(init_from(&none, Some("flamefox"), &sources).await, 2);
}

#[test]
fn the_gateway_file_and_cdp_url() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("NexusGatewayPort");
    assert_eq!(launcher::parse_gateway_port(&file), None);
    std::fs::write(&file, "bad\n/devtools/tok/browser\n").unwrap();
    assert_eq!(launcher::parse_gateway_port(&file), None);
    std::fs::write(&file, "54321\n/devtools/abc_123/browser\n").unwrap();
    let parsed = Some((54321, "ws://127.0.0.1:54321/devtools/abc_123/browser".to_owned()));
    assert_eq!(launcher::parse_gateway_port(&file), parsed);
    let launched = |token: Option<&str>| {
        let mut spec = LaunchedSpec::new(FakeCdp::window());
        (spec.port, spec.cdp_token) = (54321, token.map(str::to_owned));
        nx_browser::launcher::Launched::new(spec).cdp_url()
    };
    assert_eq!(launched(Some("abc_123")), "http://127.0.0.1:54321/devtools/abc_123");
    assert_eq!(launched(None), "http://127.0.0.1:54321");
}
