//! Project file browsing and the editor's save, confined to a workspace root (`files.py`).
//!
//! Everything here except the `async` functions blocks: call it from `spawn_blocking`.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::FileError;
use crate::proc::{self, Limits};
use crate::sys::{self, CREATE, DIRECTORY, READ, Stat};
use crate::{mime, search, trash_bin};

pub use crate::search::{invalidate_index, search_files};

pub const MAX_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_PATHS_EXIST: usize = 500;
pub const MAX_DUPLICATE_ENTRIES: usize = 2000;
pub const MAX_DUPLICATE_BYTES: u64 = 500 * 1024 * 1024;
const GIT_OUTPUT_MAX: usize = 32 * 1024 * 1024;

type Result<T> = std::result::Result<T, FileError>;

/// `files._git`: `(success, stdout)`; `Err` only when the output passes 32 MiB.
pub async fn git(root: &Path, args: &[&str]) -> Result<(bool, String)> {
    let command = proc::git_command(&proc::os_args(args), root);
    let limits = Limits { timeout: Duration::from_secs(10), new_session: false, ..Limits::default() };
    let mut out = Vec::new();
    let mut over = false;
    let done = proc::run(command, None, limits, |chunk| {
        over = out.len() + chunk.len() > GIT_OUTPUT_MAX;
        if !over {
            out.extend_from_slice(chunk);
        }
        !over
    })
    .await;
    if over {
        return Err(FileError::value("Git output exceeds 32 MiB"));
    }
    Ok(match done {
        Ok(done) => (done.code == 0, String::from_utf8_lossy(&out).into_owned()),
        Err(_) => (false, String::new()),
    })
}

/// `Path(name).parts` for a relative name; `None` for an absolute one.
fn parts(name: &str) -> Option<Vec<&str>> {
    (!name.starts_with('/')).then(|| name.split('/').filter(|p| !p.is_empty() && *p != ".").collect())
}

fn confined(name: &str) -> Result<Vec<&str>> {
    match parts(name) {
        Some(parts) if !parts.contains(&"..") => Ok(parts),
        _ => Err(FileError::value("path must stay within the workspace")),
    }
}

fn value_error(error: io::Error, name: &str) -> FileError {
    if error.kind() == io::ErrorKind::InvalidInput && error.raw_os_error().is_none() {
        return FileError::value("embedded null byte");
    }
    FileError::Value(sys::os_message(&error, Some(name)))
}

fn plain(error: io::Error) -> FileError {
    FileError::Value(sys::os_message(&error, None))
}

/// Open `name` beneath `root`, following no symlink in any part.
pub fn open_beneath(root: &Path, name: &str, directory: bool) -> Result<OwnedFd> {
    let parts = confined(name)?;
    let mut fd = sys::open(root, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .map_err(|e| value_error(e, &root.to_string_lossy()))?;
    for (index, part) in parts.iter().enumerate() {
        let is_dir = index + 1 < parts.len() || directory;
        let flags = READ | if is_dir { libc::O_DIRECTORY } else { 0 };
        fd = sys::openat(&fd, part, flags, 0).map_err(|e| value_error(e, part))?;
    }
    Ok(fd)
}

/// The casefolded sort of one directory level: directories first, then names.
fn sorted_entries(fd: &OwnedFd) -> io::Result<Vec<(OsString, Stat)>> {
    let mut entries = Vec::new();
    for name in sys::scandir(fd)? {
        let info = sys::lstat_at(fd, &name)?;
        entries.push((name, info));
    }
    entries.sort_by_cached_key(|(name, info)| (!info.is_dir(), search::casefold(&name.to_string_lossy())));
    Ok(entries)
}

fn directory_entries(fd: &OwnedFd, name: &str, statuses: &[(String, String)], ignored: &str) -> io::Result<Vec<Value>> {
    let ignored: HashSet<&str> = ignored.split('\0').collect();
    let base = parts(name).unwrap_or_default();
    let mut entries = Vec::new();
    for (leaf, info) in sorted_entries(fd)? {
        let leaf = leaf.to_string_lossy().into_owned();
        let mut pieces = base.clone();
        pieces.push(&leaf);
        let rel = pieces.join("/");
        let below = format!("{rel}/");
        let status = statuses
            .iter()
            .find(|(path, _)| *path == rel)
            .or_else(|| statuses.iter().find(|(path, _)| path.starts_with(&below)))
            .map(|(_, code)| code);
        let is_ignored = rel == ".git"
            || ignored.contains(rel.as_str())
            || ignored.contains(below.as_str())
            || ignored
                .iter()
                .any(|path| !path.is_empty() && rel.starts_with(&format!("{}/", path.trim_end_matches('/'))));
        let kind = if info.is_link() {
            "symlink"
        } else if info.is_dir() {
            "directory"
        } else {
            "file"
        };
        entries.push(json!({"name": leaf, "kind": kind, "size": info.size(), "mtime": info.mtime(),
                            "git_status": status, "ignored": is_ignored}));
    }
    Ok(entries)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| Err(FileError::value(e.to_string())))
}

pub async fn list_directory(root: &Path, name: &str) -> Result<Value> {
    let (owned_root, owned_name) = (root.to_path_buf(), name.to_string());
    let fd = blocking(move || open_beneath(&owned_root, &owned_name, true)).await?;
    let (is_git, prefix) = git(root, &["rev-parse", "--show-prefix"]).await?;
    let prefix = if is_git { prefix.strip_suffix('\n').unwrap_or(&prefix).to_string() } else { String::new() };
    let (_, status) = git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).await?;
    let (_, ignored) =
        git(root, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"]).await?;
    let mut statuses: Vec<(String, String)> = Vec::new();
    let mut records = status.split('\0');
    while let Some(record) = records.next() {
        if record.chars().count() < 4 {
            continue;
        }
        let xy: String = record.chars().take(2).collect();
        let rest: String = record.chars().skip(3).collect();
        if let Some(path) = rest.trim_end_matches('/').strip_prefix(&prefix) {
            let code = nx_base::compat::py_strip(&xy).to_string();
            match statuses.iter_mut().find(|(known, _)| known == path) {
                Some(entry) => entry.1 = code,
                None => statuses.push((path.to_string(), code)),
            }
        }
        if xy.contains('R') || xy.contains('C') {
            records.next();
        }
    }
    let name = name.to_string();
    blocking(move || {
        let entries = directory_entries(&fd, &name, &statuses, &ignored).map_err(plain)?;
        Ok(json!({"path": name, "entries": entries}))
    })
    .await
}

fn resolved_target(root: &Path, name: &str) -> String {
    let base = sys::realpath(root);
    match parts(name) {
        Some(parts) => parts.iter().fold(base, |path, part| path.join(part)),
        None => PathBuf::from(name),
    }
    .to_string_lossy()
    .into_owned()
}

fn system_opener() -> &'static str {
    if cfg!(target_os = "macos") { "open" } else { "xdg-open" }
}

/// The command `open_with_system` and `reveal_in_file_manager` run.
fn system_command(target: &str, reveal: bool, is_dir: bool) -> Vec<String> {
    let opener = system_opener().to_string();
    if !reveal {
        return vec![opener, target.into()];
    }
    if cfg!(target_os = "macos") {
        return if is_dir { vec![opener, target.into()] } else { vec![opener, "-R".into(), target.into()] };
    }
    let folder = if is_dir {
        target.to_string()
    } else {
        Path::new(target).parent().map_or_else(|| target.into(), |p| p.to_string_lossy().into_owned())
    };
    vec![opener, folder]
}

/// Hand a workspace file to the operating system's default application; returns its absolute path.
pub fn open_with_system(root: &Path, name: &str) -> Result<String> {
    let fd = open_beneath(root, name, false)?;
    if !sys::fstat(&fd).map_err(plain)?.is_file() {
        return Err(FileError::value("path is not a regular file"));
    }
    drop(fd);
    let target = resolved_target(root, name);
    proc::spawn_detached(&system_command(&target, false, false), true)
        .map_err(|e| FileError::value(format!("cannot open with the system: {}", sys::os_message(&e, None))))?;
    Ok(target)
}

/// Show a workspace file or folder in the system file manager (empty `name` is the root).
pub fn reveal_in_file_manager(root: &Path, name: &str) -> Result<String> {
    let fd = open_beneath(root, name, name.is_empty())?;
    let info = sys::fstat(&fd).map_err(plain)?;
    if !info.is_dir() && !info.is_file() {
        return Err(FileError::value("path is not a file or folder"));
    }
    drop(fd);
    let target = resolved_target(root, name);
    // macOS selects a named folder too; only the root itself is opened.
    let is_dir = if cfg!(target_os = "macos") { name.is_empty() } else { info.is_dir() };
    proc::spawn_detached(&system_command(&target, true, is_dir), true)
        .map_err(|e| FileError::value(format!("cannot open the file manager: {}", sys::os_message(&e, None))))?;
    Ok(target)
}

/// Open a workspace file for raw streaming without following symlinks; returns the file, size and mtime.
pub fn open_raw(root: &Path, name: &str) -> Result<(File, u64, f64)> {
    let fd = open_beneath(root, name, false)?;
    let info = sys::fstat(&fd).map_err(plain)?;
    if !info.is_file() {
        return Err(FileError::value("path is not a regular file"));
    }
    Ok((File::from(fd), info.size(), info.mtime()))
}

/// Whether a confined workspace path is a file, a directory or missing, without following symlinks.
pub fn path_exists(root: &Path, name: &str) -> &'static str {
    match open_beneath(root, name, false).ok().and_then(|fd| sys::fstat(&fd).ok()) {
        Some(info) if info.is_file() => "file",
        Some(info) if info.is_dir() => "dir",
        _ => "missing",
    }
}

pub fn paths_exist(root: &Path, names: &[String]) -> Value {
    Value::Object(names.iter().map(|name| (name.clone(), path_exists(root, name).into())).collect())
}

fn too_large(mime: Option<String>, size: u64) -> FileError {
    FileError::NotText {
        message: format!("file exceeds {MAX_FILE_BYTES} bytes"),
        mime,
        size: Some(size),
        reason: "too_large",
    }
}

fn text_of(data: Vec<u8>, mime: &Option<String>, size: u64) -> Result<String> {
    if data.len() > MAX_FILE_BYTES {
        return Err(too_large(mime.clone(), size));
    }
    let not_text = |message: &str| FileError::NotText {
        message: message.into(),
        mime: mime.clone(),
        size: Some(size),
        reason: "binary",
    };
    if data.contains(&0) {
        return Err(not_text("file is binary"));
    }
    String::from_utf8(data).map_err(|_| not_text("file is not UTF-8 text"))
}

pub fn read_file(root: &Path, name: &str) -> Result<Value> {
    let fd = open_beneath(root, name, false)?;
    let info = sys::fstat(&fd).map_err(plain)?;
    if !info.is_file() {
        return Err(FileError::value("path is not a regular file"));
    }
    let mime = mime::guess_type(name);
    let data = sys::read_limited(fd, MAX_FILE_BYTES + 1).map_err(plain)?;
    let content = text_of(data, &mime, info.size())?;
    Ok(json!({"path": name, "content": content, "revision": sys::revision(content.as_bytes()), "language": mime}))
}

/// The revision and mode of `leaf`, or `(None, 0o644)` when it does not exist.
fn current_revision(
    parent: &OwnedFd,
    leaf: &OsStr,
    open_error: impl Fn(io::Error) -> FileError,
    error: impl Fn(&'static str, &'static str) -> FileError,
) -> Result<(Option<String>, u32)> {
    let fd = match sys::openat(parent, leaf, READ, 0) {
        Ok(fd) => fd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((None, 0o644)),
        Err(e) => return Err(open_error(e)),
    };
    let info = sys::fstat(&fd).map_err(&open_error)?;
    if !info.is_file() {
        return Err(error("path is not a regular file", "not_regular_file"));
    }
    let old = sys::read_limited(fd, MAX_FILE_BYTES + 1).map_err(&open_error)?;
    if old.len() > MAX_FILE_BYTES || old.contains(&0) {
        return Err(error("file is too large or binary to edit here", "not_text"));
    }
    Ok((Some(sys::revision(&old)), info.mode()))
}

fn check_revision(current: Option<String>, expected: &str) -> Result<()> {
    let wanted = (expected != "new").then_some(expected);
    if current.as_deref() == wanted {
        return Ok(());
    }
    let message = if current.is_some() { "the file changed since it was read" } else { "the file does not exist" };
    Err(FileError::Stale { message: message.into(), revision: current })
}

/// Write `data` to a temporary file beside `leaf` and rename it over, so a reader never sees half a file.
fn replace(
    parent: &OwnedFd,
    leaf: &OsStr,
    data: &[u8],
    mode: u32,
    open_error: impl Fn(io::Error) -> FileError,
    error: impl Fn(io::Error) -> FileError,
) -> Result<()> {
    let mut tmp = OsString::from(".");
    tmp.push(leaf);
    tmp.push(format!(".nexus-{}.tmp", std::process::id()));
    let result = (|| {
        let out = sys::openat(parent, &tmp, CREATE, mode).map_err(&open_error)?;
        File::from(out).write_all(data).map_err(&error)?;
        sys::rename_at(parent, &tmp, parent, leaf).map_err(&error)
    })();
    // Gone already after the rename.
    let _ = sys::unlink_at(parent, &tmp, false);
    result
}

/// Replace a text file only if it is still at `expected_revision` (`"new"` means it must not exist yet).
pub fn write_file(root: &Path, name: &str, content: &str, expected_revision: &str) -> Result<Value> {
    if sys::replaced(root) || sys::replaced(name) {
        return Err(FileError::value(sys::REPLACED));
    }
    let all: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if all.is_empty() && !name.starts_with('/') {
        return Err(FileError::value("path must name a file"));
    }
    let data = content.as_bytes();
    if data.len() > MAX_FILE_BYTES {
        return Err(FileError::NotText {
            message: format!("file exceeds {MAX_FILE_BYTES} bytes"),
            mime: None,
            size: None,
            reason: "binary",
        });
    }
    if data.contains(&0) {
        return Err(FileError::value("content must be text"));
    }
    let mut pieces = confined(name)?;
    let Some(leaf) = pieces.pop() else { return Err(FileError::value("path must name a file")) };
    let parent = open_beneath(root, &pieces.join("/"), true)?;
    let leaf = OsStr::new(leaf);
    let (current, mode) =
        current_revision(&parent, leaf, |e| value_error(e, &leaf.to_string_lossy()), |m, _| FileError::value(m))?;
    check_revision(current, expected_revision)?;
    replace(&parent, leaf, data, mode, plain, plain)?;
    Ok(json!({"path": name, "revision": sys::revision(data), "bytes": data.len()}))
}

/// Count descendants without following symlinks, within a bounded budget.
pub fn count_entries(root: &Path, name: &str) -> Result<u64> {
    count_within(root, name, Duration::from_secs(3))
}

pub(crate) fn count_within(root: &Path, name: &str, budget: Duration) -> Result<u64> {
    let mut pending = vec![open_beneath(root, name, true)?];
    let mut total = 0;
    let deadline = Instant::now() + budget;
    while let Some(directory) = pending.pop() {
        for entry in sys::scandir(&directory).map_err(plain)? {
            total += 1;
            if total > 50_000 || Instant::now() > deadline {
                return Err(FileError::value("folder is too large to count safely"));
            }
            if sys::lstat_at(&directory, &entry).map_err(plain)?.is_dir() {
                pending.push(sys::openat(&directory, &entry, DIRECTORY, 0).map_err(plain)?);
            }
        }
    }
    Ok(total)
}

/// A failure inside a mutation before it is mapped to the caller's error shape.
enum OpError {
    Io(io::Error),
    File(FileError),
}

impl From<io::Error> for OpError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<FileError> for OpError {
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

type Op<T> = std::result::Result<T, OpError>;

fn refuse(message: &str) -> OpError {
    OpError::File(FileError::value(message))
}

/// Hands one absolute path to the system trash.
pub type Trasher<'a> = &'a dyn Fn(&Path) -> std::result::Result<(), String>;

fn trash_checked(path: &Path, trash: Trasher) -> Op<()> {
    let unavailable = |message: String| OpError::File(FileError::fs_status(message, "trash_unavailable", 503));
    trash(path).map_err(|e| unavailable(format!("trash is unavailable: {e}")))?;
    if path.symlink_metadata().is_ok() {
        return Err(unavailable("trash is unavailable".into()));
    }
    Ok(())
}

fn copy_name(leaf: &OsStr, index: u64) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let bytes = leaf.as_bytes();
    let dots = bytes.iter().take_while(|b| **b == b'.').count();
    let at = bytes[dots..].iter().rposition(|b| *b == b'.').map_or(bytes.len(), |i| dots + i);
    let mut name = bytes[..at].to_vec();
    name.extend_from_slice(b" copy");
    if index > 1 {
        name.extend_from_slice(format!(" {index}").as_bytes());
    }
    name.extend_from_slice(&bytes[at..]);
    OsString::from_vec(name)
}

/// Check a folder's descendant entry count and file bytes without following symlinks.
fn scan_tree(parent: &OwnedFd, leaf: &OsStr) -> Op<()> {
    let too_big = || OpError::File(FileError::fs("folder is too large to duplicate", "too_large"));
    let mut pending = vec![sys::openat(parent, leaf, DIRECTORY, 0)?];
    let (mut entries, mut size) = (0usize, 0u64);
    while let Some(directory) = pending.pop() {
        for name in sys::scandir(&directory)? {
            entries += 1;
            if entries > MAX_DUPLICATE_ENTRIES {
                return Err(too_big());
            }
            let info = sys::lstat_at(&directory, &name)?;
            if info.is_file() {
                size += info.size();
                if size > MAX_DUPLICATE_BYTES {
                    return Err(too_big());
                }
            } else if info.is_dir() {
                pending.push(sys::openat(&directory, &name, DIRECTORY, 0)?);
            } else if !info.is_link() {
                return Err(refuse("path is not a regular file, directory or symlink"));
            }
        }
    }
    Ok(())
}

fn copy_file(src: &OwnedFd, name: &OsStr, dst: &OwnedFd, target: &OsStr, mode: u32) -> Op<()> {
    let source = sys::openat(src, name, READ, 0)?;
    if !sys::fstat(&source)?.is_file() {
        return Err(refuse("path is not a regular file"));
    }
    let out = sys::openat(dst, target, CREATE, mode)?;
    let mut reader = File::from(source);
    let mut writer = File::from(out);
    let mut chunk = vec![0; 65536];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        writer.write_all(&chunk[..n])?;
    }
    sys::fchmod(&writer.into(), mode)?;
    Ok(())
}

fn copy_tree(src: &OwnedFd, dst: &OwnedFd) -> Op<()> {
    for name in sys::scandir(src)? {
        let info = sys::lstat_at(src, &name)?;
        if info.is_link() {
            sys::symlink_at(&sys::readlink_at(src, &name)?, dst, &name)?;
        } else if info.is_dir() {
            sys::mkdir_at(dst, &name, info.mode())?;
            let child_src = sys::openat(src, &name, DIRECTORY, 0)?;
            let child_dst = sys::openat(dst, &name, DIRECTORY, 0)?;
            sys::fchmod(&child_dst, info.mode())?;
            copy_tree(&child_src, &child_dst)?;
        } else if info.is_file() {
            copy_file(src, &name, dst, &name, info.mode())?;
        } else {
            return Err(refuse("path is not a regular file, directory or symlink"));
        }
    }
    Ok(())
}

/// `shutil.rmtree(name, dir_fd=parent)`: never leaves the tree through a symlink.
fn remove_tree(parent: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let directory = sys::openat(parent, name, DIRECTORY, 0)?;
    for entry in sys::scandir(&directory)? {
        if sys::lstat_at(&directory, &entry)?.is_dir() {
            remove_tree(&directory, &entry)?;
        } else {
            sys::unlink_at(&directory, &entry, false)?;
        }
    }
    sys::unlink_at(parent, name, true)
}

fn exists_error(error: &OpError) -> bool {
    matches!(error, OpError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists)
}

/// Copy one file or folder beside the original under the first free `name copy` name.
fn duplicate_entry(parent: &OwnedFd, leaf: &OsStr) -> Op<OsString> {
    let info = sys::lstat_at(parent, leaf)?;
    if info.is_link() {
        return Err(refuse("symlinks cannot be mutated"));
    }
    if !info.is_dir() && !info.is_file() {
        return Err(refuse("path is not a regular file or directory"));
    }
    if info.is_dir() {
        scan_tree(parent, leaf)?;
    }
    let mut index = 1;
    loop {
        let candidate = copy_name(leaf, index);
        index += 1;
        if info.is_dir() {
            match sys::mkdir_at(parent, &candidate, info.mode()) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                other => other?,
            }
            let copied = (|| {
                let child_src = sys::openat(parent, leaf, DIRECTORY, 0)?;
                let child_dst = sys::openat(parent, &candidate, DIRECTORY, 0)?;
                sys::fchmod(&child_dst, info.mode())?;
                copy_tree(&child_src, &child_dst)
            })();
            if let Err(error) = copied {
                remove_tree(parent, &candidate)?;
                return Err(error);
            }
            return Ok(candidate);
        }
        match copy_file(parent, leaf, parent, &candidate, info.mode()) {
            Ok(()) => return Ok(candidate),
            Err(error) if exists_error(&error) => continue,
            Err(error) => {
                let _ = sys::unlink_at(parent, &candidate, false);
                return Err(error);
            }
        }
    }
}

/// Mutate an entry beneath a workspace without following symlinks.
pub fn mutate_path(root: &Path, action: &str, name: &str, destination: Option<&str>) -> Result<Value> {
    mutate_path_with(root, action, name, destination, &trash_bin::send)
}

pub fn mutate_path_with(
    root: &Path,
    action: &str,
    name: &str,
    destination: Option<&str>,
    trash: Trasher,
) -> Result<Value> {
    let parent = |path: &str| -> Result<(OwnedFd, String)> {
        let refused = || FileError::value("path must name an entry within the workspace");
        let mut pieces = parts(path).filter(|p| !p.contains(&"..")).ok_or_else(refused)?;
        let leaf = pieces.pop().ok_or_else(refused)?.to_string();
        Ok((open_beneath(root, &pieces.join("/"), true)?, leaf))
    };
    if !["create_file", "create_dir", "rename", "delete", "duplicate", "trash"].contains(&action) {
        return Err(FileError::value("unknown file action"));
    }
    if sys::replaced(root) || sys::replaced(name) || destination.is_some_and(sys::replaced) {
        return Err(FileError::value(sys::REPLACED));
    }
    let (src, leaf) = parent(name)?;
    let leaf_os = OsStr::new(&leaf);
    let mut new_name = None;
    let outcome: Op<()> = (|| {
        match action {
            "create_file" => drop(sys::openat(&src, leaf_os, CREATE, 0o644)?),
            "create_dir" => sys::mkdir_at(&src, leaf_os, 0o777)?,
            _ => {
                let info = sys::lstat_at(&src, leaf_os)?;
                if info.is_link() {
                    return Err(refuse("symlinks cannot be mutated"));
                }
                let regular = info.is_dir() || info.is_file();
                if action != "rename" && !regular {
                    return Err(refuse("path is not a regular file or directory"));
                }
                match action {
                    "delete" if info.is_dir() => remove_tree(&src, leaf_os)?,
                    "delete" => sys::unlink_at(&src, leaf_os, false)?,
                    "trash" => {
                        let target = parts(name).unwrap_or_default();
                        trash_checked(&target.iter().fold(sys::realpath(root), |path, part| path.join(part)), trash)?;
                    }
                    "duplicate" => new_name = Some(duplicate_entry(&src, leaf_os)?),
                    _ => {
                        let destination = destination.ok_or_else(|| refuse("rename requires a destination"))?;
                        let (dst, target) = parent(destination)?;
                        sys::rename_exclusive(&src, leaf_os, &dst, &target).map_err(|error| {
                            // A rename's error names no file; an existing destination has its own words.
                            refuse(&if error.raw_os_error() == Some(libc::EEXIST) {
                                format!("[Errno {}] destination already exists", libc::EEXIST)
                            } else {
                                sys::os_message(&error, None)
                            })
                        })?;
                    }
                }
            }
        }
        Ok(())
    })();
    outcome.map_err(|error| match error {
        OpError::File(error) => error,
        OpError::Io(error) => FileError::Value(sys::os_message(&error, Some(&leaf))),
    })?;
    invalidate_index(Some(root));
    let mut result = json!({"action": action, "path": name});
    if action == "rename" {
        result["to"] = destination.into();
    } else if let Some(new_name) = new_name {
        let mut pieces = parts(name).unwrap_or_default();
        pieces.pop();
        let new_name = new_name.to_string_lossy().into_owned();
        pieces.push(&new_name);
        result["to"] = pieces.join("/").into();
    }
    Ok(result)
}

/// Return the workspace's Git branch and changed paths.
pub async fn git_status(root: &Path) -> Result<Value> {
    let (mut ok, mut branch) = git(root, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    if !ok {
        (ok, branch) = git(root, &["symbolic-ref", "--short", "HEAD"]).await?;
        if !ok {
            return Err(FileError::value("workspace is not a Git repository"));
        }
    }
    let (_, prefix) = git(root, &["rev-parse", "--show-prefix"]).await?;
    let prefix = prefix.strip_suffix('\n').unwrap_or(&prefix);
    let (_, upstream) = git(root, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]).await?;
    let counts: Vec<&str> = upstream.split_whitespace().collect();
    let (ahead, behind) = match counts[..] {
        [a, b] => (a.parse::<i64>().unwrap_or(0), b.parse::<i64>().unwrap_or(0)),
        _ => (0, 0),
    };
    let (_, raw) = git(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]).await?;
    let mut records = raw.split('\0');
    let mut changes = Vec::new();
    while let Some(record) = records.next() {
        if record.chars().count() < 4 {
            continue;
        }
        let code: String = record.chars().take(2).collect();
        let path: String = record.chars().skip(3).collect();
        let old_path = if code.contains('R') || code.contains('C') { records.next() } else { None };
        let Some(path) = path.strip_prefix(prefix) else { continue };
        let mut chars = code.chars();
        let (index, worktree) = (chars.next(), chars.next());
        changes.push(json!({"path": path, "staged": !matches!(index, Some(' ' | '?')),
                            "unstaged": worktree != Some(' '), "status": code, "old_path": old_path}));
    }
    let mut stats = std::collections::HashMap::<String, (i64, i64)>::new();
    let unstaged: &[&str] = &["diff", "--no-ext-diff", "--no-textconv", "--numstat", "-z"];
    let staged: &[&str] = &["diff", "--no-ext-diff", "--no-textconv", "--cached", "--numstat", "-z"];
    for args in [unstaged, staged] {
        let (_, output) = git(root, args).await?;
        for (added, removed, path) in numstat(&output) {
            let Some(path) = path.strip_prefix(prefix) else { continue };
            let total = stats.entry(path.to_string()).or_default();
            total.0 += added.parse::<i64>().unwrap_or(0);
            total.1 += removed.parse::<i64>().unwrap_or(0);
        }
    }
    for change in &mut changes {
        let (added, removed) = change["path"].as_str().and_then(|p| stats.get(p)).copied().unwrap_or_default();
        change["added"] = added.into();
        change["removed"] = removed.into();
    }
    Ok(json!({"branch": branch.strip_suffix('\n').unwrap_or(&branch), "ahead": ahead, "behind": behind,
              "changes": changes}))
}

/// `--numstat -z` records as `(added, removed, new path)`.
pub(crate) fn numstat(output: &str) -> Vec<(&str, &str, &str)> {
    let mut entries = output.split('\0');
    let mut out = Vec::new();
    while let Some(entry) = entries.next() {
        let fields: Vec<&str> = entry.splitn(3, '\t').collect();
        let [added, removed, mut path] = fields[..] else { continue };
        if path.is_empty() {
            // A rename's old and new paths follow separately.
            entries.next();
            path = entries.next().unwrap_or("");
        }
        out.push((added, removed, path));
    }
    out
}

pub async fn git_diff(root: &Path, path: &str) -> Result<Value> {
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|p| p == "..") {
        return Err(FileError::value("path must be relative to the workspace"));
    }
    let base: [&str; 4] = ["--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv"];
    let (ok, unstaged) = git(root, &[&base[..], &["--", path]].concat()).await?;
    if !ok {
        return Err(FileError::value("workspace is not a Git repository"));
    }
    let (_, staged) = git(root, &[&base[..], &["--cached", "--", path]].concat()).await?;
    let clip = |text: String| -> (String, bool) {
        if text.len() <= MAX_FILE_BYTES {
            return (text, false);
        }
        (String::from_utf8_lossy(&text.as_bytes()[..MAX_FILE_BYTES]).into_owned(), true)
    };
    let (staged, staged_clipped) = clip(staged);
    let (unstaged, unstaged_clipped) = clip(unstaged);
    Ok(json!({"path": path, "staged": staged, "unstaged": unstaged,
              "staged_clipped": staged_clipped, "unstaged_clipped": unstaged_clipped}))
}

/// Check a host-scoped path: absolute after expanding a leading `~` or `~/`. Returns requested, resolved.
pub fn requested_path(path: &str) -> Result<(String, PathBuf)> {
    let expanded = absolute_requested(path, "path")?;
    Ok((path.to_string(), sys::realpath(expanded)))
}

fn absolute_requested(path: &str, field: &str) -> Result<String> {
    if path.is_empty() {
        return Err(FileError::fs(format!("{field} is required"), "invalid_path"));
    }
    if path.contains('\0') {
        return Err(FileError::fs(format!("{field} contains a NUL byte"), "invalid_path"));
    }
    let expanded = if path == "~" || path.starts_with("~/") {
        nx_base::paths::expand_user(path).to_string_lossy().into_owned()
    } else {
        path.to_string()
    };
    if !expanded.starts_with('/') {
        return Err(FileError::fs(format!("{field} must be absolute"), "path_not_absolute"));
    }
    Ok(expanded)
}

fn open_any_fd(resolved: &Path, directory: bool) -> Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | if directory { libc::O_DIRECTORY } else { 0 };
    sys::open(resolved, flags).map_err(|e| match e.raw_os_error() {
        Some(libc::ENOENT) => FileError::fs_status("path does not exist", "not_found", 404),
        Some(libc::ENOTDIR) => FileError::fs("path is not a directory", "not_directory"),
        Some(libc::EACCES | libc::EPERM) => FileError::fs_status("permission denied", "permission_denied", 403),
        Some(libc::ENXIO | libc::ENODEV | libc::EOPNOTSUPP) => {
            FileError::fs("path is not a regular file", "not_regular_file")
        }
        _ => FileError::fs(sys::os_message(&e, Some(&resolved.to_string_lossy())), "unreadable"),
    })
}

fn unreadable(error: io::Error) -> FileError {
    FileError::fs(sys::os_message(&error, None), "unreadable")
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Stat any absolute path after following symlinks; opens first so FIFOs never block.
pub fn stat_any(path: &str) -> Result<Value> {
    let (requested, resolved) = requested_path(path)?;
    let fd = open_any_fd(&resolved, false)?;
    let info = sys::fstat(&fd).map_err(unreadable)?;
    let kind = info.kind_name();
    let mime = mime::guess_type(&text(&resolved));
    let (mut too_large, mut editable) = (false, false);
    if kind == "file" {
        too_large = info.size() > MAX_FILE_BYTES as u64;
        if !too_large {
            let data = sys::read_limited(fd, MAX_FILE_BYTES + 1).map_err(unreadable)?;
            too_large = data.len() > MAX_FILE_BYTES;
            editable = !too_large && !data.contains(&0) && std::str::from_utf8(&data).is_ok();
        }
    }
    Ok(json!({"path": text(&resolved), "requested": requested, "kind": kind, "size": info.size(),
              "mtime": info.mtime(), "mime": mime, "editable": editable, "too_large": too_large}))
}

/// List one directory level at any absolute path, with the same entry fields as a project listing.
pub fn list_any(path: &str) -> Result<Value> {
    let (requested, resolved) = requested_path(path)?;
    let fd = open_any_fd(&resolved, true)?;
    let entries: Vec<Value> = sorted_entries(&fd)
        .map_err(unreadable)?
        .into_iter()
        .map(|(name, info)| {
            let kind = if info.is_link() {
                "symlink"
            } else if info.is_dir() {
                "directory"
            } else if info.is_file() {
                "file"
            } else {
                "other"
            };
            let name = name.to_string_lossy();
            json!({"name": name, "kind": kind, "size": info.size(), "mtime": info.mtime(),
                   "git_status": Value::Null, "ignored": name == ".git"})
        })
        .collect();
    Ok(json!({"path": text(&resolved), "requested": requested, "entries": entries}))
}

fn open_regular_any(path: &str) -> Result<(OwnedFd, Stat, PathBuf, String)> {
    let (requested, resolved) = requested_path(path)?;
    let fd = open_any_fd(&resolved, false)?;
    let info = sys::fstat(&fd).map_err(unreadable)?;
    if !info.is_file() {
        return Err(FileError::fs("path is not a regular file", "not_regular_file"));
    }
    Ok((fd, info, resolved, requested))
}

/// Read UTF-8 text at any absolute path; binary or oversized files fail as `NotText` with the same facts.
pub fn read_any(path: &str) -> Result<Value> {
    let (fd, info, resolved, requested) = open_regular_any(path)?;
    let mime = mime::guess_type(&text(&resolved));
    let data = sys::read_limited(fd, MAX_FILE_BYTES + 1).map_err(unreadable)?;
    let content = text_of(data, &mime, info.size())?;
    Ok(json!({"path": text(&resolved), "requested": requested, "content": content,
              "revision": sys::revision(content.as_bytes()), "language": mime}))
}

/// Replace the resolved target of any absolute path atomically, keeping a symlink a symlink.
pub fn write_any(path: &str, content: &str, expected_revision: &str) -> Result<Value> {
    let (requested, resolved) = requested_path(path)?;
    if expected_revision.is_empty() {
        return Err(FileError::fs("content and revision are required", "invalid_request"));
    }
    if sys::replaced(path) {
        return Err(FileError::fs(sys::REPLACED, "invalid_path"));
    }
    let data = content.as_bytes();
    if data.len() > MAX_FILE_BYTES {
        return Err(FileError::fs(format!("file exceeds {MAX_FILE_BYTES} bytes"), "too_large"));
    }
    if data.contains(&0) {
        return Err(FileError::fs("content must be text", "invalid_content"));
    }
    let (Some(leaf), Some(folder)) = (resolved.file_name(), resolved.parent()) else {
        return Err(FileError::fs("path must name a file", "invalid_path"));
    };
    let parent =
        sys::open(folder, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => FileError::fs_status("parent directory does not exist", "not_found", 404),
            _ => FileError::fs(sys::os_message(&e, Some(&text(folder))), "unwritable"),
        })?;
    let leaf_text = leaf.to_string_lossy();
    let unwritable = |e: io::Error| FileError::fs(sys::os_message(&e, None), "unwritable");
    let (current, mode) = current_revision(
        &parent,
        leaf,
        |e| FileError::fs(sys::os_message(&e, Some(&leaf_text)), "not_regular_file"),
        FileError::fs,
    )?;
    check_revision(current, expected_revision)?;
    replace(&parent, leaf, data, mode, unwritable, unwritable)?;
    Ok(json!({"path": text(&resolved), "requested": requested, "revision": sys::revision(data),
              "bytes": data.len()}))
}

/// Open a regular file at any absolute path for raw streaming; returns file, size, mtime, resolved, requested.
pub fn open_any_raw(path: &str) -> Result<(File, u64, f64, String, String)> {
    let (fd, info, resolved, requested) = open_regular_any(path)?;
    Ok((File::from(fd), info.size(), info.mtime(), text(&resolved), requested))
}

/// Open a path with the system app or reveal it in the file manager; returns resolved and requested.
pub fn system_open_any(path: &str, action: &str) -> Result<(String, String)> {
    let (requested, resolved) = requested_path(path)?;
    let fd = open_any_fd(&resolved, false)?;
    let info = sys::fstat(&fd).map_err(unreadable)?;
    if action == "open" && !info.is_file() {
        return Err(FileError::fs("path is not a regular file", "not_regular_file"));
    }
    if action == "reveal" && !(info.is_file() || info.is_dir()) {
        return Err(FileError::fs("path is not a file or folder", "not_regular_file"));
    }
    drop(fd);
    let target = text(&resolved);
    proc::spawn_detached(&system_command(&target, action != "open", info.is_dir()), true).map_err(|e| {
        FileError::fs(format!("cannot open with the system: {}", sys::os_message(&e, None)), "open_failed")
    })?;
    Ok((target, requested))
}

/// An entry path with its parent resolved but a final symlink left in place; the flag says it is a root.
fn entry_path(path: &str, field: &str) -> Result<(PathBuf, bool)> {
    let expanded = absolute_requested(path, field)?;
    let stripped = expanded.trim_end_matches('/');
    let stripped = if stripped.is_empty() { "/" } else { stripped };
    let (head, leaf) = stripped.rsplit_once('/').unwrap_or(("", stripped));
    if matches!(leaf, "" | "." | "..") {
        let target = sys::realpath(&expanded);
        let is_root = target.parent().is_none();
        return Ok((target, is_root));
    }
    let head = head.trim_end_matches('/');
    Ok((sys::realpath(if head.is_empty() { "/" } else { head }).join(leaf), false))
}

fn is_protected(target: &Path, roots: &[PathBuf]) -> bool {
    if target.is_symlink() {
        return false;
    }
    let Some(parent) = target.parent() else { return true };
    let Ok(info) = sys::stat_path(target, false) else {
        return false; // nothing there, so nothing to protect
    };
    // A mount point: another device than its parent.
    if info.is_dir() && sys::stat_path(parent, false).is_ok_and(|p| p.identity().0 != info.identity().0) {
        return true;
    }
    // Compare the folders themselves, not their names: macOS ignores letter case and Unicode form, so
    // `/USERS/ME` is the home folder although the paths differ.
    let home = nx_base::paths::user_home();
    std::iter::once(&home).chain(roots).any(|base| {
        sys::realpath(base)
            .ancestors()
            .any(|folder| sys::stat_path(folder, true).is_ok_and(|held| held.identity() == info.identity()))
    })
}

fn host_error(error: io::Error, name: &str) -> FileError {
    match error.raw_os_error() {
        Some(libc::ENOENT) => FileError::fs_status("path does not exist", "not_found", 404),
        Some(libc::EEXIST) => FileError::fs("destination already exists", "already_exists"),
        Some(libc::EACCES | libc::EPERM) => FileError::fs_status("permission denied", "permission_denied", 403),
        Some(libc::EXDEV) => FileError::fs("cannot move across filesystems", "cross_device"),
        _ => FileError::fs(sys::os_message(&error, Some(name)), "fs_error"),
    }
}

fn open_parent(target: &Path) -> Result<(OwnedFd, &OsStr)> {
    let (Some(folder), Some(leaf)) = (target.parent(), target.file_name()) else {
        return Err(FileError::fs("path must name an entry", "invalid_path"));
    };
    let fd = sys::open(folder, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK).map_err(|e| {
        match e.raw_os_error() {
            Some(libc::ENOENT) => FileError::fs_status("parent directory does not exist", "not_found", 404),
            Some(libc::EACCES | libc::EPERM) => FileError::fs_status("permission denied", "permission_denied", 403),
            _ => FileError::fs(sys::os_message(&e, Some(&text(folder))), "unreadable"),
        }
    })?;
    Ok((fd, leaf))
}

/// Mutate an absolute host path; rename and trash act on a final symlink itself.
pub fn mutate_any(action: &str, path: &str, destination: Option<&str>, protected: &[PathBuf]) -> Result<Value> {
    mutate_any_with(action, path, destination, protected, &trash_bin::send)
}

pub fn mutate_any_with(
    action: &str,
    path: &str,
    destination: Option<&str>,
    protected: &[PathBuf],
    trash: Trasher,
) -> Result<Value> {
    if !["create_file", "create_dir", "rename", "duplicate", "trash"].contains(&action) {
        return Err(FileError::fs("unknown file action", "unknown_action"));
    }
    if sys::replaced(path) || destination.is_some_and(sys::replaced) {
        return Err(FileError::fs(sys::REPLACED, "invalid_path"));
    }
    let done = |path: &Path, to: Option<String>| json!({"action": action, "path": text(path), "to": to});
    let outcome: Op<Value> = (|| {
        if action == "create_file" || action == "create_dir" {
            let (target, is_root) = entry_path(path, "path")?;
            if is_root || target.file_name().is_none() {
                return Err(FileError::fs("path must name an entry", "invalid_path").into());
            }
            let (parent, leaf) = open_parent(&target)?;
            if action == "create_file" {
                drop(sys::openat(&parent, leaf, CREATE, 0o644)?);
            } else {
                sys::mkdir_at(&parent, leaf, 0o777)?;
            }
            return Ok(done(&target, None));
        }
        if action == "duplicate" {
            let (_, target) = requested_path(path)?;
            if target.parent().is_none() {
                return Err(FileError::fs("cannot duplicate a filesystem root", "fs_error").into());
            }
            let (parent, leaf) = open_parent(&target)?;
            let new_name = duplicate_entry(&parent, leaf).map_err(|error| match error {
                OpError::File(FileError::Value(message)) => FileError::fs(message, "fs_error").into(),
                other => other,
            })?;
            let to = target.with_file_name(new_name);
            return Ok(done(&target, Some(text(&to))));
        }
        let (target, is_root) = entry_path(path, "path")?;
        if is_root || is_protected(&target, protected) {
            return Err(FileError::fs_status("path is protected", "protected_path", 403).into());
        }
        if action == "trash" {
            let (parent, leaf) = open_parent(&target)?;
            sys::lstat_at(&parent, leaf)?;
            drop(parent);
            trash_checked(&target, trash)?;
            return Ok(done(&target, None));
        }
        let destination = destination.ok_or_else(|| FileError::fs("rename requires a destination", "invalid_path"))?;
        let (dest, dest_is_root) = entry_path(destination, "to")?;
        if dest_is_root || dest.file_name().is_none() || is_protected(&dest, protected) {
            return Err(FileError::fs_status("destination is protected", "protected_path", 403).into());
        }
        let (src_parent, leaf) = open_parent(&target)?;
        sys::lstat_at(&src_parent, leaf)?;
        let (dst_parent, dest_leaf) = open_parent(&dest)?;
        sys::rename_exclusive(&src_parent, leaf, &dst_parent, dest_leaf)?;
        Ok(done(&target, Some(text(&dest))))
    })();
    outcome.map_err(|error| match error {
        OpError::File(FileError::Value(message)) => FileError::fs(message, "fs_error"),
        OpError::File(error) => error,
        OpError::Io(error) => host_error(error, path),
    })
}
