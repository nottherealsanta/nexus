//! `nexus update`: install a newer Nexus from a release or from a checkout (`update.py`).
//!
//! In Python this command refuses anything it cannot classify from PEP 610 install metadata. The Rust Core is a
//! single binary, not a `nexus10` wheel distribution: the checkout kind is recognised from the running binary's
//! own location (a Nexus checkout with `.git`, `install.sh` and `nexus-core/nexus`), and anything else is
//! reported as an unknown install with the same instructions. A release install hands off to the release's own
//! `install.sh`, pinned to the tag that was checked and verified against that tag's `SHA256SUMS`; a checkout
//! install only fast-forwards its upstream branch, then hands off to the checkout's `install.sh --source`.
//!
//! `--check` and `--json` stay report-only and never touch the install.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

pub const RELEASE_DOWNLOAD: &str = "https://github.com/nottherealsanta/nexus/releases/download";
pub const INSTALLER_URL: &str = "https://github.com/nottherealsanta/nexus/releases/latest/download/install.sh";
pub const MAX_CHECKSUM_BYTES: usize = 1 << 20;
pub const MAX_INSTALLER_BYTES: usize = 1 << 20;
pub const TIMEOUT_S: u64 = 30;

pub fn instructions() -> String {
    format!(
        "Reinstall with install.sh, then run `nexus update` again:\n  release:  curl -LsSf {INSTALLER_URL} | sh\n  \
         checkout: cd /path/to/nexus && ./install.sh --source"
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Install {
    /// "release", "checkout" or "unknown"
    pub kind: String,
    pub root: Option<PathBuf>,
    pub detail: String,
}

fn unknown(detail: impl Into<String>) -> Install {
    Install { kind: "unknown".into(), root: None, detail: detail.into() }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Checkout {
    pub root: PathBuf,
    pub branch: String,
    pub upstream: String,
    pub behind: i64,
    pub ahead: i64,
    pub head: String,
}

/// A Nexus checkout: `.git`, `install.sh` and `nexus-core/nexus`.
pub fn checkout_root(path: &Path) -> Option<PathBuf> {
    let candidates: Vec<PathBuf> =
        std::iter::once(path.to_path_buf()).chain(path.ancestors().skip(1).map(Path::to_path_buf)).collect();
    candidates.into_iter().find(|candidate| {
        candidate.join(".git").exists()
            && candidate.join("install.sh").is_file()
            && candidate.join("nexus-core").join("nexus").is_dir()
    })
}

/// Classify this install. Python reads `direct_url.json` of the `nexus10` distribution. Here `install.sh` leaves
/// `<prefix>/share/nexus/install`: `release <tag>`, or `source <checkout>`. A binary run from a checkout's build folder
/// is recognised from its own path.
pub fn installed() -> Install {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(exc) => return unknown(format!("could not read Nexus's executable path: {exc}")),
    };
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    if let Some(found) = exe.parent().and_then(Path::parent).and_then(marked) {
        return found;
    }
    if let Some(parent) = exe.parent()
        && let Some(root) = checkout_root(parent)
    {
        return Install { kind: "checkout".into(), detail: root.display().to_string(), root: Some(root) };
    }
    unknown(format!("{} was not installed by install.sh and is not in a Nexus checkout", exe.display()))
}

/// The prefix `install.sh` put this binary under, for the next run of it.
pub fn installed_prefix() -> Option<PathBuf> {
    let exe = std::fs::canonicalize(std::env::current_exe().ok()?).ok()?;
    let prefix = exe.parent()?.parent()?;
    prefix.join("share/nexus/install").is_file().then(|| prefix.to_path_buf())
}

fn marked(prefix: &Path) -> Option<Install> {
    let text = std::fs::read_to_string(prefix.join("share/nexus/install")).ok()?;
    let (kind, value) = text.trim().split_once(' ')?;
    match kind {
        "release" => Some(Install { kind: "release".into(), root: None, detail: value.to_owned() }),
        "source" => Some(match checkout_root(Path::new(value)) {
            Some(root) => Install { kind: "checkout".into(), detail: root.display().to_string(), root: Some(root) },
            None => unknown(format!("Nexus was installed from {value}, which is no longer a Nexus checkout")),
        }),
        _ => None,
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output();
    let done = match output {
        Ok(done) => done,
        Err(exc) => return Err(Error::expected(format!("git is not available: {exc}"))),
    };
    if !done.status.success() {
        let text = if !done.stderr.is_empty() { done.stderr } else { done.stdout };
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<&str> = text.trim().lines().collect();
        let message = lines.last().copied().unwrap_or("").to_string();
        return Err(Error::expected(if message.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            message
        }));
    }
    Ok(String::from_utf8_lossy(&done.stdout).trim().to_string())
}

/// A git query whose failure means "no answer" (a detached HEAD, no upstream).
fn git_optional(root: &Path, args: &[&str]) -> String {
    git(root, args).unwrap_or_default()
}

fn in_progress(root: &Path) -> Option<&'static str> {
    for (marker, name) in [
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ] {
        let Ok(found) = git(root, &["rev-parse", "--git-path", marker]) else { return None };
        let mut path = PathBuf::from(found);
        if !path.is_absolute() {
            path = root.join(path);
        }
        if path.exists() {
            return Some(name);
        }
    }
    for marker in ["rebase-merge", "rebase-apply"] {
        let Ok(found) = git(root, &["rev-parse", "--git-path", marker]) else { return None };
        let mut path = PathBuf::from(found);
        if !path.is_absolute() {
            path = root.join(path);
        }
        if path.exists() {
            return Some("rebase");
        }
    }
    None
}

/// Refuse unsafe checkouts before looking at upstream, then (optionally) fetch and compare.
pub fn checkout_state(root: &Path, fetch: bool) -> Result<Checkout> {
    let top = PathBuf::from(git(root, &["rev-parse", "--show-toplevel"])?);
    let top = std::fs::canonicalize(&top).unwrap_or(top);
    let branch = git_optional(&top, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if branch.is_empty() {
        return Err(Error::expected(
            "the checkout is on a detached HEAD; switch to a branch and run `nexus update` again",
        ));
    }
    let upstream = git_optional(&top, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
    if upstream.is_empty() {
        return Err(Error::expected(format!(
            "branch {branch} has no upstream; set one with `git branch --set-upstream-to`"
        )));
    }
    if let Some(operation) = in_progress(&top) {
        return Err(Error::expected(format!(
            "a {operation} is in progress in {}; finish or abort it, then run `nexus update` again",
            top.display()
        )));
    }
    let dirty = git(&top, &["status", "--porcelain", "--untracked-files=normal"])?;
    if !dirty.is_empty() {
        return Err(Error::expected(format!(
            "the checkout at {} has local changes (including untracked files); commit, stash or remove them first.\n\
             Nothing was changed.",
            top.display()
        )));
    }
    if fetch {
        let remote = git_optional(&top, &["config", &format!("branch.{branch}.remote")]);
        if remote != "." {
            // "." is a local upstream: there is nothing to fetch
            let remote = if remote.is_empty() { upstream.split('/').next().unwrap_or("").to_string() } else { remote };
            if remote.starts_with('-') {
                return Err(Error::expected(format!(
                    "branch {branch} names an unexpected remote {remote:?}; nothing was changed"
                )));
            }
            git(&top, &["fetch", "--quiet", "--", &remote])?;
        }
    }
    let behind =
        if fetch { git(&top, &["rev-list", "--count", &format!("HEAD..{upstream}")])?.parse().unwrap_or(0) } else { 0 };
    let ahead =
        if fetch { git(&top, &["rev-list", "--count", &format!("{upstream}..HEAD")])?.parse().unwrap_or(0) } else { 0 };
    let head = git(&top, &["rev-parse", "--short", "HEAD"])?;
    Ok(Checkout { root: top, branch, upstream, behind, ahead, head })
}

fn stdin_is_tty() -> bool {
    unsafe { libc::isatty(0) == 1 }
}

fn read_line() -> Option<String> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    Some(line.trim_end_matches(['\r', '\n']).to_string())
}

fn prefix_label() -> String {
    match std::env::var("PREFIX") {
        Ok(p) if !p.is_empty() => p,
        _ => nx_base::paths::user_home().join(".local").display().to_string(),
    }
}

fn confirm(action: &str, yes: bool) -> Result<bool> {
    println!("{action}");
    println!("Installer prefix: {} (set PREFIX if Nexus was installed elsewhere).", prefix_label());
    if yes {
        return Ok(true);
    }
    if !stdin_is_tty() {
        return Err(Error::expected("confirmation needs a terminal; pass --yes to update without a prompt"));
    }
    println!("Proceed? [y/N] ");
    let answer = read_line().unwrap_or_default().trim().to_lowercase();
    Ok(answer == "y" || answer == "yes")
}

/// Replace this process with the installer, which restarts a running daemon at the end.
pub(crate) fn exec_installer(script: &Path, args: &[&str]) -> Result<()> {
    use std::ffi::CString;
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let sh = CString::new("sh").map_err(|_| Error::expected("bad command"))?;
    let script = CString::new(script.as_os_str().as_encoded_bytes()).map_err(|_| Error::expected("bad script path"))?;
    let mut owned: Vec<CString> = vec![sh.clone(), script];
    for arg in args {
        owned.push(CString::new(*arg).map_err(|_| Error::expected("bad argument"))?);
    }
    let mut ptrs: Vec<*const libc::c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    keep_prefix();
    unsafe {
        libc::execvp(sh_ptr(), ptrs.as_ptr());
    }
    Err(Error::expected(format!("could not run sh: {}", std::io::Error::last_os_error())))
}

fn sh_ptr() -> *const libc::c_char {
    c"sh".as_ptr()
}

/// Run an already-verified installer from an unlinked temporary file.
pub(crate) fn exec_installer_bytes(content: &[u8], args: &[&str]) -> Result<()> {
    use std::ffi::CString;
    use std::io::{Seek, Write};
    use std::os::fd::AsRawFd;
    let io = |error: std::io::Error| Error::expected(error.to_string());
    // An unlinked private file as `sh`'s standard input: nothing is left behind, and unlike a pipe it holds any size.
    let mut file = tempfile::tempfile().map_err(io)?;
    file.write_all(content).map_err(io)?;
    file.rewind().map_err(io)?;
    // SAFETY: both descriptors are open; the process is replaced below.
    if unsafe { libc::dup2(file.as_raw_fd(), 0) } == -1 {
        return Err(io(std::io::Error::last_os_error()));
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let mut owned = Vec::new();
    for arg in ["sh", "-s", "--"].iter().chain(args) {
        owned.push(CString::new(*arg).map_err(|_| Error::expected("bad argument"))?);
    }
    let mut ptrs: Vec<*const libc::c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    keep_prefix();
    unsafe {
        libc::execvp(sh_ptr(), ptrs.as_ptr());
    }
    Err(Error::expected(format!("could not run sh: {}", std::io::Error::last_os_error())))
}

/// An update goes where this install is, unless the user says otherwise.
fn keep_prefix() {
    if let Some(prefix) = installed_prefix().filter(|_| std::env::var_os("PREFIX").is_none()) {
        // SAFETY: the process is replaced right after; nothing else reads the environment meanwhile.
        unsafe { std::env::set_var("PREFIX", prefix) };
    }
}

/// Fetch a small release asset, refusing anything over `limit`.
pub async fn download(url: &str, limit: usize) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .user_agent(nx_base::net::DEFAULT_USER_AGENT)
        .timeout(Duration::from_secs(TIMEOUT_S))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|e| Error::expected(format!("could not download {url}: {e}")))?;
    let mut response =
        client.get(url).send().await.map_err(|e| Error::expected(format!("could not download {url}: {e}")))?;
    if !response.status().is_success() {
        return Err(Error::expected(format!(
            "could not download {url}: HTTP status client error ({})",
            response.status()
        )));
    }
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) =
        response.chunk().await.map_err(|e| Error::expected(format!("could not download {url}: {e}")))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > limit {
            return Err(Error::expected(format!(
                "{url} is larger than expected ({limit} bytes); nothing was installed"
            )));
        }
    }
    Ok(body)
}

/// Whether `tag` is `v<digits>(.<digits>)+(-<prerelease>)?`.
pub fn valid_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else { return false };
    let (core, pre) = match rest.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (rest, None),
    };
    if core.is_empty() || !core.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    if core.split('.').count() < 2 {
        return false;
    }
    match pre {
        None => true,
        Some(pre) => {
            let mut chars = pre.chars();
            match chars.next() {
                Some(c) if c.is_ascii_alphanumeric() => {}
                _ => return false,
            }
            chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        }
    }
}

pub fn expected_sha(sums: &[u8], name: &str) -> Result<String> {
    let text = String::from_utf8_lossy(sums);
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let listed = parts[1].trim_start_matches('*');
        if listed == name {
            let digest = parts[0].to_lowercase();
            if digest.len() == 64 && digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Ok(digest);
            }
            return Err(Error::expected(format!(
                "SHA256SUMS lists an invalid checksum for {name}; nothing was installed"
            )));
        }
    }
    Err(Error::expected(format!("this release's SHA256SUMS does not list {name}; nothing was installed")))
}

fn quote_tag(tag: &str) -> String {
    let mut out = String::new();
    for byte in tag.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Download and checksum-verify one release's `install.sh`, pinned to `tag`.
pub async fn release_installer(tag: &str) -> Result<Vec<u8>> {
    if !valid_tag(tag) {
        return Err(Error::expected(format!("refusing an unexpected release tag {}", crate::argparse::py_repr(tag))));
    }
    let base = format!("{RELEASE_DOWNLOAD}/{}", quote_tag(tag));
    let sums = download(&format!("{base}/SHA256SUMS"), MAX_CHECKSUM_BYTES).await?;
    let installer = download(&format!("{base}/install.sh"), MAX_INSTALLER_BYTES).await?;
    check_installer(&sums, &installer)
}

/// The checksum check between a release's `SHA256SUMS` and its downloaded `install.sh`.
pub fn check_installer(sums: &[u8], installer: &[u8]) -> Result<Vec<u8>> {
    let expected = expected_sha(sums, "install.sh")?;
    let mut hasher = Sha256::new();
    hasher.update(installer);
    let actual: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if actual != expected {
        return Err(Error::expected(
            "the downloaded install.sh does not match this release's SHA256SUMS; nothing was installed",
        ));
    }
    Ok(installer.to_vec())
}

pub async fn update_release(report: &Value, release: Option<&Value>, yes: bool) -> Result<i32> {
    let state = report.get("state").and_then(Value::as_str).unwrap_or("");
    if state == "none" || state == "unknown" {
        let detail = report.get("detail").and_then(Value::as_str).unwrap_or("could not find a release to install");
        return Err(Error::expected(detail));
    }
    if state != "available" {
        println!("{}", report.get("detail").and_then(Value::as_str).unwrap_or("Nexus is up to date"));
        return Ok(0);
    }
    let tag = match release.and_then(|r| r.get("tag_name")) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    if !valid_tag(&tag) {
        return Err(Error::expected(format!(
            "the latest release has an unexpected tag {}; nothing was installed",
            crate::argparse::py_repr(&tag)
        )));
    }
    let action = format!(
        "Install Nexus {tag} from its release (all assets are checksum-verified) and restart a running Core daemon \
         (active turns are interrupted)?\nIf the restart is interrupted, the daemon stays stopped; run `nexus daemon \
         start` to start it."
    );
    if !confirm(&action, yes)? {
        println!("Nothing changed.");
        return Ok(0);
    }
    let installer = release_installer(&tag).await?;
    exec_installer_bytes(&installer, &["--release", &tag])?;
    Ok(0)
}

pub fn update_checkout(root: &Path, yes: bool) -> Result<i32> {
    let state = checkout_state(root, false)?; // refuses dirty, detached, diverged-in-progress or upstream-less checkouts first
    let script = state.root.join("install.sh");
    if !script.is_file() {
        return Err(Error::expected(format!("{} is missing; nothing was changed", script.display())));
    }
    let action = format!(
        "Fast-forward {} to {} in {}, then rebuild and reinstall from this checkout (this can take several minutes) \
         and restart a running Core daemon (active turns are interrupted)?\nIf the restart is interrupted, the daemon \
         stays stopped; run `nexus daemon start` to start it.",
        state.branch,
        state.upstream,
        state.root.display()
    );
    if !confirm(&action, yes)? {
        println!("Nothing changed.");
        return Ok(0);
    }
    let state = checkout_state(&state.root, true)?;
    if state.ahead > 0 {
        return Err(Error::expected(format!(
            "{} has commits that are not on {}; refusing to discard them.\nNothing was changed.",
            state.branch, state.upstream
        )));
    }
    if state.behind == 0 {
        println!(
            "{} is up to date with {} ({}). Reinstalling from this checkout.",
            state.branch, state.upstream, state.head
        );
    } else {
        git(&state.root, &["merge", "--ff-only", "--quiet", "--", &state.upstream])?;
        let head = git(&state.root, &["rev-parse", "--short", "HEAD"])?;
        println!(
            "Fast-forwarded {} to {} ({} -> {head}). Reinstalling from this checkout.",
            state.branch, state.upstream, state.head
        );
    }
    exec_installer(&script, &["--source"])?;
    Ok(0)
}

/// Update this install, or refuse with an explicit reason. `current` is the running version.
pub async fn apply(current: &str, yes: bool) -> Result<i32> {
    let install = installed();
    if install.kind == "unknown" {
        return Err(Error::expected(format!("{}.\n{}\nNothing was changed.", install.detail, instructions())));
    }
    if install.kind == "checkout"
        && let Some(root) = install.root
    {
        return tokio::task::spawn_blocking(move || update_checkout(&root, yes))
            .await
            .map_err(|e| Error::expected(e.to_string()))?;
    }
    let (report, release) = crate::doctor::check_release(current).await;
    update_release(&report, release.as_ref(), yes).await
}

/// The non-mutating check: the only mode `--check` and `--json` use.
pub async fn report(current: &str, as_json: bool) -> Result<i32> {
    let result = crate::doctor::update_check(current).await;
    if as_json {
        println!("{}", nx_base::json::py_dumps(&result, &nx_base::json::PyOptions::default().indented(2)));
        return Ok(0);
    }
    println!("{}", result.get("detail").and_then(Value::as_str).unwrap_or("could not check for a release"));
    if result.get("state").and_then(Value::as_str) == Some("available") {
        if let Some(url) = result.get("url").and_then(Value::as_str) {
            println!("{url}");
        }
        println!("Run `nexus update` to install it; `--check` and `--json` only report.");
    }
    Ok(0)
}

pub async fn run(current: &str, check_only: bool, as_json: bool, yes: bool) -> Result<i32> {
    if check_only || as_json {
        return report(current, as_json).await;
    }
    apply(current, yes).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn digest(data: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(data);
        hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn the_installer_is_checked_against_the_pinned_release() {
        let installer = b"#!/bin/sh\necho install\n";
        let sums = format!("{}  install.sh\n", digest(installer));
        assert_eq!(check_installer(sums.as_bytes(), installer).unwrap(), installer.to_vec());
    }

    #[test]
    fn a_checksum_mismatch_installs_nothing() {
        let sums = format!("{}  install.sh\n", "0".repeat(64));
        let error = check_installer(sums.as_bytes(), b"tampered").unwrap_err().to_string();
        assert!(error.contains("does not match"), "{error}");
        let bad = b"xyz  install.sh\n";
        let error = check_installer(bad, b"x").unwrap_err().to_string();
        assert!(error.contains("invalid checksum"), "{error}");
        let error = check_installer(b"", b"x").unwrap_err().to_string();
        assert!(error.contains("does not list install.sh"), "{error}");
    }

    #[test]
    fn an_unexpected_tag_is_refused() {
        assert!(valid_tag("v1.2.3"));
        assert!(valid_tag("v1.2.3-rc.1"));
        assert!(!valid_tag("../../evil"));
        assert!(!valid_tag("1.2.3"));
        assert!(!valid_tag("v1"));
        assert!(!valid_tag("v1.2.3-"));
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn repository(tmp: &Path) -> (PathBuf, PathBuf) {
        let seed = tmp.join("seed");
        std::fs::create_dir_all(seed.join("nexus-core/nexus")).unwrap();
        git(tmp, &["init", "-q", "-b", "main", seed.to_str().unwrap()]);
        git(&seed, &["config", "user.email", "test@example.com"]);
        git(&seed, &["config", "user.name", "Test"]);
        std::fs::write(seed.join("install.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(seed.join("nexus-core/nexus/cli.py"), "VERSION = 1\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "-q", "-m", "first"]);
        let remote = tmp.join("remote.git");
        Command::new("git")
            .args(["clone", "-q", "--bare", seed.to_str().unwrap(), remote.to_str().unwrap()])
            .status()
            .unwrap();
        git(&seed, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&seed, &["push", "-q", "-u", "origin", "main"]);
        let work = tmp.join("work");
        Command::new("git").args(["clone", "-q", remote.to_str().unwrap(), work.to_str().unwrap()]).status().unwrap();
        git(&work, &["config", "user.email", "test@example.com"]);
        git(&work, &["config", "user.name", "Test"]);
        (seed, work)
    }

    fn commit(seed: &Path, name: &str, text: &str) {
        std::fs::write(seed.join(name), text).unwrap();
        git(seed, &["add", name]);
        git(seed, &["commit", "-q", "-m", &format!("add {name}")]);
        git(seed, &["push", "-q", "origin", "main"]);
    }

    #[test]
    fn checkout_states_and_refusals() {
        let tmp = tempfile::tempdir().unwrap();
        let (seed, work) = repository(tmp.path());
        let state = checkout_state(&work, false).unwrap();
        assert_eq!(state.branch, "main");
        assert_eq!(state.upstream, "origin/main");
        assert_eq!(state.behind, 0);
        assert_eq!(state.ahead, 0);
        commit(&seed, "new.txt", "new");
        let state = checkout_state(&work, true).unwrap();
        assert_eq!(state.behind, 1);
        // untracked files refuse before fetching
        std::fs::write(work.join("scratch.txt"), "mine").unwrap();
        let error = checkout_state(&work, true).unwrap_err().to_string();
        assert!(error.contains("untracked"), "{error}");
        std::fs::remove_file(work.join("scratch.txt")).unwrap();
        // local commits are not discarded
        std::fs::write(work.join("local.txt"), "local").unwrap();
        git(&work, &["add", "local.txt"]);
        git(&work, &["commit", "-q", "-m", "local"]);
        let state = checkout_state(&work, true).unwrap();
        assert_eq!(state.ahead, 1);
        let error = update_checkout(&work, true).unwrap_err().to_string();
        assert!(error.contains("not on"), "{error}");
        assert!(work.join("local.txt").exists() && !work.join("new.txt").exists());
    }

    #[test]
    fn a_detached_checkout_and_a_branch_without_upstream_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, work) = repository(tmp.path());
        git(&work, &["checkout", "-q", "--detach"]);
        let error = checkout_state(&work, false).unwrap_err().to_string();
        assert!(error.contains("detached"), "{error}");
        git(&work, &["checkout", "-q", "main"]);
        git(&work, &["checkout", "-q", "-b", "topic"]);
        let error = checkout_state(&work, false).unwrap_err().to_string();
        assert!(error.contains("no upstream"), "{error}");
    }

    #[test]
    fn checkout_root_needs_git_install_sh_and_nexus_core() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("checkout");
        std::fs::create_dir_all(root.join("nexus-core/nexus")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        assert!(checkout_root(&root).is_none());
        std::fs::write(root.join("install.sh"), "#!/bin/sh\n").unwrap();
        let nested = root.join("nexus-core");
        assert_eq!(checkout_root(&nested).unwrap(), root);
    }

    #[test]
    fn install_sh_says_how_a_binary_was_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let (prefix, root) = (tmp.path().join("prefix"), tmp.path().join("checkout"));
        let mark = |text: &str| {
            std::fs::create_dir_all(prefix.join("share/nexus")).unwrap();
            std::fs::write(prefix.join("share/nexus/install"), text).unwrap();
            marked(&prefix).map(|found| (found.kind, found.root))
        };
        assert!(marked(&prefix).is_none());
        assert_eq!(mark("release v0.26.0\n"), Some(("release".into(), None)));
        let source = format!("source {}\n", root.display());
        assert_eq!(mark(&source).unwrap().0, "unknown");
        std::fs::create_dir_all(root.join("nexus-core/nexus")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("install.sh"), "").unwrap();
        assert_eq!(mark(&source), Some(("checkout".into(), Some(root))));
    }

    #[test]
    fn an_unknown_install_refuses_with_the_instructions() {
        let text = instructions();
        assert!(text.contains("Reinstall with install.sh, then run `nexus update` again:"));
        assert!(text.contains(INSTALLER_URL));
    }
}

#[cfg(test)]
mod user_agent_tests {
    use super::*;

    #[tokio::test]
    async fn download_names_itself() {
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
        assert!(download(&url, 10).await.is_err());
        assert!(server.join().unwrap().contains("user-agent: python-httpx/0.28.1\r\n"));
    }
}
