//! The descriptor-relative system calls `os` gives Python (`dir_fd`, `O_NOFOLLOW`).

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub const DIRECTORY: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
pub const READ: i32 = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
pub const CREATE: i32 = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;

pub const REPLACED: &str = "the path contains a replacement character (U+FFFD), so it may stand for a name that is not \
                            UTF-8 and reach a different file; change it in a terminal";

/// Whether a path cannot be trusted to name what the client saw: names that are not UTF-8 are shown with U+FFFD,
/// which another file may literally contain. Every change by name refuses such a path.
pub(crate) fn replaced(path: impl AsRef<OsStr>) -> bool {
    path.as_ref().to_string_lossy().contains('\u{FFFD}')
}

/// Lets a test change the filesystem between a check and the open that relies on it.
#[cfg(test)]
pub(crate) mod hook {
    use std::cell::RefCell;
    use std::ffi::OsStr;

    type Hook = Box<dyn FnMut(&OsStr)>;

    thread_local! {
        static OPEN: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub fn set(hook: Option<Hook>) {
        OPEN.with(|slot| *slot.borrow_mut() = hook);
    }

    pub fn before_open(name: &OsStr) {
        OPEN.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() {
                hook(name);
            }
        });
    }
}

pub fn cstr(name: impl AsRef<OsStr>) -> io::Result<CString> {
    CString::new(name.as_ref().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "embedded null byte"))
}

fn check(result: i32) -> io::Result<i32> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

fn owned(fd: i32) -> io::Result<OwnedFd> {
    let fd = check(fd)?;
    // SAFETY: `fd` was just returned by a successful open and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub fn open(path: impl AsRef<Path>, flags: i32) -> io::Result<OwnedFd> {
    let path = cstr(path.as_ref())?;
    // SAFETY: a valid NUL-terminated path.
    owned(unsafe { libc::open(path.as_ptr(), flags | libc::O_CLOEXEC) })
}

pub fn openat(dir: &OwnedFd, name: impl AsRef<OsStr>, flags: i32, mode: u32) -> io::Result<OwnedFd> {
    #[cfg(test)]
    hook::before_open(name.as_ref());
    let name = cstr(name)?;
    // SAFETY: a valid descriptor and NUL-terminated name; `mode` is passed as the variadic int.
    owned(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC, mode as libc::c_uint) })
}

#[derive(Clone, Copy)]
pub struct Stat(libc::stat);

#[allow(clippy::unnecessary_cast)] // mode_t and dev_t are u16/i32 on macOS and u32/u64 on Linux.
impl Stat {
    fn kind(&self) -> u32 {
        self.0.st_mode as u32 & libc::S_IFMT as u32
    }
    pub fn is_file(&self) -> bool {
        self.kind() == libc::S_IFREG as u32
    }
    pub fn is_dir(&self) -> bool {
        self.kind() == libc::S_IFDIR as u32
    }
    pub fn is_link(&self) -> bool {
        self.kind() == libc::S_IFLNK as u32
    }
    pub fn kind_name(&self) -> &'static str {
        let kind = self.kind();
        if self.is_file() {
            "file"
        } else if self.is_dir() {
            "directory"
        } else if kind == libc::S_IFIFO as u32 {
            "fifo"
        } else if kind == libc::S_IFSOCK as u32 {
            "socket"
        } else if kind == libc::S_IFCHR as u32 || kind == libc::S_IFBLK as u32 {
            "device"
        } else {
            "other"
        }
    }
    pub fn mode(&self) -> u32 {
        self.0.st_mode as u32 & 0o7777
    }
    pub fn size(&self) -> u64 {
        u64::try_from(self.0.st_size).unwrap_or(0)
    }
    pub fn mtime(&self) -> f64 {
        self.0.st_mtime as f64 + self.0.st_mtime_nsec as f64 * 1e-9
    }
    pub fn identity(&self) -> (u64, u64) {
        (self.0.st_dev as u64, self.0.st_ino)
    }
}

pub fn fstat(fd: &OwnedFd) -> io::Result<Stat> {
    // SAFETY: `stat` is plain data that fstat fills.
    let mut out: libc::stat = unsafe { std::mem::zeroed() };
    check(unsafe { libc::fstat(fd.as_raw_fd(), &mut out) })?;
    Ok(Stat(out))
}

/// `os.stat(name, dir_fd=dir, follow_symlinks=False)`.
pub fn lstat_at(dir: &OwnedFd, name: impl AsRef<OsStr>) -> io::Result<Stat> {
    let name = cstr(name)?;
    // SAFETY: as `fstat`, with a valid name.
    let mut out: libc::stat = unsafe { std::mem::zeroed() };
    check(unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut out, libc::AT_SYMLINK_NOFOLLOW) })?;
    Ok(Stat(out))
}

pub fn stat_path(path: &Path, follow: bool) -> io::Result<Stat> {
    let path = cstr(path)?;
    // SAFETY: as `fstat`, with a valid path.
    let mut out: libc::stat = unsafe { std::mem::zeroed() };
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    check(unsafe { libc::fstatat(libc::AT_FDCWD, path.as_ptr(), &mut out, flags) })?;
    Ok(Stat(out))
}

pub fn mkdir_at(dir: &OwnedFd, name: impl AsRef<OsStr>, mode: u32) -> io::Result<()> {
    let name = cstr(name)?;
    // SAFETY: valid descriptor and name.
    check(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), mode as libc::mode_t) }).map(drop)
}

pub fn unlink_at(dir: &OwnedFd, name: impl AsRef<OsStr>, is_dir: bool) -> io::Result<()> {
    let name = cstr(name)?;
    let flags = if is_dir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: valid descriptor and name.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }).map(drop)
}

/// `os.replace` between two directory descriptors.
pub fn rename_at(src: &OwnedFd, from: impl AsRef<OsStr>, dst: &OwnedFd, to: impl AsRef<OsStr>) -> io::Result<()> {
    let (from, to) = (cstr(from)?, cstr(to)?);
    // SAFETY: valid descriptors and names.
    check(unsafe { libc::renameat(src.as_raw_fd(), from.as_ptr(), dst.as_raw_fd(), to.as_ptr()) }).map(drop)
}

/// Rename without replacing a destination, atomically against other writers.
pub fn rename_exclusive(
    src: &OwnedFd,
    from: impl AsRef<OsStr>,
    dst: &OwnedFd,
    to: impl AsRef<OsStr>,
) -> io::Result<()> {
    let (from, to) = (cstr(from)?, cstr(to)?);
    // SAFETY: valid descriptors and names.
    #[cfg(target_os = "macos")]
    let result =
        unsafe { libc::renameatx_np(src.as_raw_fd(), from.as_ptr(), dst.as_raw_fd(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(libc::SYS_renameat2, src.as_raw_fd(), from.as_ptr(), dst.as_raw_fd(), to.as_ptr(), 1u32) as i32
    };
    check(result).map(drop)
}

pub fn symlink_at(target: &OsStr, dir: &OwnedFd, name: impl AsRef<OsStr>) -> io::Result<()> {
    let (target, name) = (cstr(target)?, cstr(name)?);
    // SAFETY: valid descriptor and strings.
    check(unsafe { libc::symlinkat(target.as_ptr(), dir.as_raw_fd(), name.as_ptr()) }).map(drop)
}

pub fn readlink_at(dir: &OwnedFd, name: impl AsRef<OsStr>) -> io::Result<OsString> {
    let name = cstr(name)?;
    let mut buffer = vec![0u8; 16 * 1024];
    // SAFETY: the buffer length is passed with the buffer.
    let length = unsafe { libc::readlinkat(dir.as_raw_fd(), name.as_ptr(), buffer.as_mut_ptr().cast(), buffer.len()) };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(length as usize);
    Ok(OsString::from_vec(buffer))
}

pub fn fchmod(fd: &OwnedFd, mode: u32) -> io::Result<()> {
    // SAFETY: a valid descriptor.
    check(unsafe { libc::fchmod(fd.as_raw_fd(), mode as libc::mode_t) }).map(drop)
}

fn clear_errno() {
    // SAFETY: the thread's own errno.
    unsafe {
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = 0;
        }
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = 0;
        }
    }
}

/// `os.scandir(fd)`: the entry names in directory order, without `.` and `..`.
pub fn scandir(fd: &OwnedFd) -> io::Result<Vec<OsString>> {
    // A separate open description, so the caller's descriptor keeps its own offset.
    let own = openat(fd, ".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    let raw = std::os::fd::IntoRawFd::into_raw_fd(own);
    // SAFETY: `raw` is an open directory descriptor that the stream takes over.
    let stream = unsafe { libc::fdopendir(raw) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: fdopendir failed, so `raw` is still ours.
        unsafe { libc::close(raw) };
        return Err(error);
    }
    let mut names = Vec::new();
    let result = loop {
        clear_errno();
        // SAFETY: an open stream; the entry is read before the next call.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            break if error.raw_os_error().unwrap_or(0) == 0 { Ok(()) } else { Err(error) };
        }
        // SAFETY: `d_name` is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            names.push(OsString::from_vec(name.to_vec()));
        }
    };
    // SAFETY: closes the stream and its descriptor once.
    unsafe { libc::closedir(stream) };
    result.map(|()| names)
}

/// `str(OSError)`: `[Errno N] text: 'name'`.
pub fn os_message(error: &io::Error, name: Option<&str>) -> String {
    let Some(code) = error.raw_os_error() else { return error.to_string() };
    // SAFETY: strerror returns a NUL-terminated string that is copied at once.
    let text = unsafe { CStr::from_ptr(libc::strerror(code)) }.to_string_lossy().into_owned();
    match name {
        Some(name) => format!("[Errno {code}] {text}: {}", nx_base::compat::py_repr(name)),
        None => format!("[Errno {code}] {text}"),
    }
}

/// Read at most `limit` bytes.
pub fn read_limited(fd: OwnedFd, limit: usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    File::from(fd).take(limit as u64).read_to_end(&mut data)?;
    Ok(data)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn revision(data: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(data)))
}

/// `os.path.realpath`: symlinks resolved as far as possible; missing parts are kept.
pub fn realpath(path: impl AsRef<Path>) -> PathBuf {
    let path = std::path::absolute(path.as_ref()).unwrap_or_else(|_| path.as_ref().to_path_buf());
    let mut pending: Vec<OsString> = path.iter().skip(1).map(OsStr::to_os_string).collect();
    pending.reverse();
    let mut out = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = pending.pop() {
        if part == "." || part.is_empty() {
            continue;
        }
        if part == ".." {
            out.pop();
            continue;
        }
        let next = out.join(&part);
        match std::fs::read_link(&next) {
            // A loop is left unresolved, as Python does.
            Ok(target) if links < 40 => {
                links += 1;
                if target.is_absolute() {
                    out = PathBuf::from("/");
                }
                let parts: Vec<OsString> = target.iter().filter(|p| *p != "/").map(OsStr::to_os_string).collect();
                pending.extend(parts.into_iter().rev());
            }
            _ => out = next,
        }
    }
    out
}
