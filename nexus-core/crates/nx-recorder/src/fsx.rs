//! Secure filesystem primitives shared by the store, the transcript log and the service.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use sha2::{Digest, Sha256};

use crate::error::{RecorderError, Result};

pub(crate) const PRIVATE_MODE: u32 = 0o600;
pub(crate) const PRIVATE_DIR_MODE: u32 = 0o700;
pub(crate) const READ_BLOCK: usize = 64 * 1024;

/// path -> (dev, inode) whose parent entry was fsynced in this process.
static DURABLE_DIRS: LazyLock<Mutex<HashMap<PathBuf, (u64, u64)>>> = LazyLock::new(Mutex::default);

/// Test-only fault injection and barrier recording, per thread.
#[cfg(test)]
pub(crate) mod faults {
    use std::cell::RefCell;
    use std::io;
    use std::path::Path;

    type Hook = Box<dyn FnMut(&'static str, &Path) -> io::Result<()>>;
    thread_local!(static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) });

    pub(crate) fn set(hook: impl FnMut(&'static str, &Path) -> io::Result<()> + 'static) {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    }
    pub(crate) fn clear() {
        HOOK.with(|h| *h.borrow_mut() = None);
    }
    pub(crate) fn hit(op: &'static str, path: &Path) -> io::Result<()> {
        HOOK.with(|h| h.borrow_mut().as_mut().map_or(Ok(()), |hook| hook(op, path)))
    }
}

/// A named durability step: `write`, `fsync_file`, `rename` or `fsync_dir`.
pub(crate) fn fault(op: &'static str, path: &Path) -> io::Result<()> {
    #[cfg(test)]
    faults::hit(op, path)?;
    let _ = (op, path);
    Ok(())
}

pub(crate) fn uid() -> u32 {
    // SAFETY: getuid cannot fail and has no preconditions.
    unsafe { libc::getuid() }
}

pub(crate) fn lstat(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn unsafe_dir(path: &Path) -> RecorderError {
    RecorderError::security(
        "directory_unsafe",
        format!("recorder directory is not a real directory: {}", path.display()),
    )
}

fn mkdir(path: &Path, parents: bool) -> io::Result<()> {
    fs::DirBuilder::new().mode(PRIVATE_DIR_MODE).recursive(parents).create(path)
}

pub(crate) fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Create or validate a private directory (0700, owned, not a symlink).
pub(crate) fn private_directory(path: &Path, parents: bool) -> Result<PathBuf> {
    let info = match lstat(path)? {
        Some(info) => info,
        None => {
            mkdir(path, parents)?;
            chmod(path, PRIVATE_DIR_MODE)?;
            fs::symlink_metadata(path)?
        }
    };
    if !info.is_dir() {
        return Err(unsafe_dir(path));
    }
    if info.uid() != uid() {
        return Err(RecorderError::security(
            "directory_owner",
            format!("recorder directory is not owned by this user: {}", path.display()),
        ));
    }
    if info.mode() & 0o7777 != PRIVATE_DIR_MODE {
        return Err(RecorderError::security(
            "directory_mode",
            format!("recorder directory must be mode 0700: {}", path.display()),
        ));
    }
    Ok(path.to_path_buf())
}

/// Open a regular file without following symlinks and require a private (0600) file.
/// `options` carries the access mode.
pub(crate) fn open_private(path: &Path, options: &mut OpenOptions, create: bool) -> Result<File> {
    let existed = path.exists();
    let file = options
        .mode(PRIVATE_MODE)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                RecorderError::security(
                    "file_symlink",
                    format!("refusing to follow a recorder symlink: {}", path.display()),
                )
            } else {
                e.into()
            }
        })?;
    if create && !existed {
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_MODE))?;
    }
    let info = file.metadata()?;
    let fail = |code: &str, what: &str| {
        Err(RecorderError::security(code, format!("recorder file {what}: {}", path.display())))
    };
    if !info.is_file() {
        return fail("file_type", "is not a regular file");
    }
    if info.uid() != uid() {
        return fail("file_owner", "is not owned by this user");
    }
    if info.mode() & 0o7777 != PRIVATE_MODE {
        return fail("file_mode", "must be mode 0600");
    }
    Ok(file)
}

/// fsync; on macOS also ask for a full device flush (the plan's B1 durability barrier).
fn sync(file: &File) -> io::Result<()> {
    // SAFETY: the descriptor is open for the lifetime of `file`.
    if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(target_os = "macos")]
    // SAFETY: as above; F_FULLFSYNC takes no argument.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } == -1 {
        let error = io::Error::last_os_error();
        // Some filesystems (and directory descriptors) do not support F_FULLFSYNC.
        if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP | libc::ENOTTY)) {
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn fsync_file(file: &File, path: &Path) -> io::Result<()> {
    fault("fsync_file", path)?;
    sync(file)
}

pub(crate) fn fsync_dir(path: &Path) -> Result<()> {
    fault("fsync_dir", path)?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    Ok(sync(&dir)?)
}

pub(crate) fn rename(from: &Path, to: &Path) -> Result<()> {
    fault("rename", to)?;
    Ok(fs::rename(from, to)?)
}

fn dir_identity(path: &Path) -> Result<(u64, u64)> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() {
        return Err(unsafe_dir(path));
    }
    Ok((info.dev(), info.ino()))
}

fn durable_dirs() -> std::sync::MutexGuard<'static, HashMap<PathBuf, (u64, u64)>> {
    DURABLE_DIRS.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn forget_durable_dirs(under: &Path) {
    durable_dirs().retain(|path, _| !path.starts_with(under));
}

/// Fsync a directory's parent once per process/inode, including after a failed earlier attempt.
fn ensure_dir_entry_durable(path: &Path) -> Result<()> {
    let identity = dir_identity(path)?;
    if durable_dirs().get(path) == Some(&identity) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fsync_dir(if parent.as_os_str().is_empty() { Path::new(".") } else { parent })?;
    }
    durable_dirs().insert(path.to_path_buf(), identity);
    Ok(())
}

/// Create a directory and missing ancestors at 0700, fsyncing each parent that gains an entry.
pub(crate) fn durable_mkdir(path: &Path) -> Result<bool> {
    for _ in 0..4 {
        if let Some(info) = lstat(path)? {
            if !info.is_dir() {
                return Err(unsafe_dir(path));
            }
            ensure_dir_entry_durable(path)?;
            return Ok(false);
        }
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            durable_mkdir(parent)?;
        }
        fault("mkdir", path)?;
        match mkdir(path, false) {
            Ok(()) => {}
            // Re-inspect the winner: preserve its owner/mode and fsync its parent.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
        chmod(path, PRIVATE_DIR_MODE)?;
        fsync_dir(parent.unwrap_or(Path::new(".")))?;
        let identity = dir_identity(path)?;
        durable_dirs().insert(path.to_path_buf(), identity);
        return Ok(true);
    }
    Err(RecorderError::base(
        "directory_race",
        format!("directory kept changing while being created: {}", path.display()),
    ))
}

/// Write one new private file completely and fsync it.
pub(crate) fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    fault("write", path)?;
    let mut file = open_private(path, OpenOptions::new().write(true).create_new(true), true)?;
    file.write_all(data)?;
    fsync_file(&file, path)?;
    Ok(())
}

/// At most `limit + 1` bytes are ever held; `None` when the file is larger than `limit`.
pub(crate) fn read_limited(file: &mut File, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    file.take((limit as u64).saturating_add(1)).read_to_end(&mut data)?;
    Ok((data.len() <= limit).then_some(data))
}

pub(crate) fn read_private(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut file = open_private(path, OpenOptions::new().read(true), false)?;
    read_limited(&mut file, limit)?.ok_or_else(|| {
        RecorderError::corrupt("file_too_large", format!("recorder file is too large: {}", path.display()))
    })
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub(crate) fn file_sha256(path: &Path) -> Result<String> {
    let mut file = open_private(path, OpenOptions::new().read(true), false)?;
    let mut digest = Sha256::new();
    let mut block = vec![0; READ_BLOCK];
    loop {
        match file.read(&mut block)? {
            0 => break,
            n => digest.update(block.get(..n).unwrap_or_default()),
        }
    }
    Ok(hex(&digest.finalize()))
}

pub(crate) fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Unlink, treating a missing file as done.
pub(crate) fn unlink_quietly(path: &Path) {
    // Best effort: a leftover temporary is removed again by the next recovery.
    let _ = fs::remove_file(path);
}
