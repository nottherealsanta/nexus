//! Bundled skill files, resolved fail-closed.
//!
//! A skill may carry `scripts/` and `references/`. The `skill` tool can return one of them as text. Everything
//! else is refused: absolute paths, `..`, backslashes, `~`, NUL bytes, other folders, symlinks that leave the
//! skill directory, directories, special files, oversized files and non-UTF-8 content.

use std::io::Read;
use std::path::Path;

use crate::py;
use crate::read::sha256_hex;

const KINDS: [&str; 2] = ["scripts", "references"];
pub const MAX_RESOURCE_BYTES: usize = 128 * 1024;
pub const MAX_LISTED: usize = 200;
const MAX_PATH: usize = 512;

pub struct Resource {
    pub path: String,
    pub text: String,
    pub size: usize,
    pub sha256: String,
}

fn normalize(relative: &str) -> Result<Vec<&str>, String> {
    if relative.is_empty() || relative.contains('\0') {
        return Err("resource must be a non-empty path string".into());
    }
    if py::len(relative) > MAX_PATH {
        return Err("resource path is too long".into());
    }
    if relative.starts_with(['/', '~']) || relative.contains('\\') || relative.chars().nth(1) == Some(':') {
        return Err("resource path must be relative to the skill, with '/' separators".into());
    }
    let parts: Vec<&str> = relative.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.contains(&"..") {
        return Err("resource path must not contain '..'".into());
    }
    if !parts.first().is_some_and(|p| KINDS.contains(p)) {
        return Err("a resource lives under scripts/ or references/".into());
    }
    if parts.len() < 2 {
        return Err("name a file, not a folder".into());
    }
    Ok(parts)
}

pub fn read(skill_dir: &Path, relative: &str) -> Result<Resource, String> {
    let parts = normalize(relative)?;
    let name = parts.join("/");
    let root = nx_types::resolve_path(skill_dir);
    let Ok(target) = root.join(&name).canonicalize() else {
        let files = listing(&root);
        let mut available = files.iter().take(40).cloned().collect::<Vec<_>>().join(", ");
        if available.is_empty() {
            available = "none".into();
        }
        if files.len() > 40 {
            available.push_str(", …");
        }
        return Err(format!("{name} does not exist; available resources: {available}"));
    };
    if !target.starts_with(&root) {
        return Err(format!("{name} resolves outside the skill folder"));
    }
    let unreadable = |e: std::io::Error| format!("{name} cannot be read: {e}");
    let info = target.metadata().map_err(unreadable)?;
    if !info.is_file() {
        return Err(format!("{name} is not a regular file"));
    }
    if info.len() > MAX_RESOURCE_BYTES as u64 {
        return Err(format!("{name} is {} bytes; the limit is {MAX_RESOURCE_BYTES}", info.len()));
    }
    let mut data = Vec::new();
    std::fs::File::open(&target)
        .and_then(|f| f.take(MAX_RESOURCE_BYTES as u64 + 1).read_to_end(&mut data))
        .map_err(unreadable)?;
    if data.len() > MAX_RESOURCE_BYTES {
        return Err(format!("{name} is larger than {MAX_RESOURCE_BYTES} bytes"));
    }
    if data.contains(&0) {
        return Err(format!("{name} is binary (contains a NUL byte)"));
    }
    let size = data.len();
    let sha256 = sha256_hex(&data);
    let text = String::from_utf8(data).map_err(|_| format!("{name} is not valid UTF-8"))?;
    Ok(Resource { path: name, text, size, sha256 })
}

/// Relative paths of regular files under `scripts/` and `references/` (links that escape are left out).
pub fn listing(skill_dir: &Path) -> Vec<String> {
    let root = nx_types::resolve_path(skill_dir);
    let mut found = Vec::new();
    for kind in KINDS {
        let mut files = Vec::new();
        let mut stack = vec![root.join(kind)];
        // Bounded so a huge tree cannot stall a listing.
        while let Some(directory) = stack.pop() {
            if files.len() > 10_000 {
                break;
            }
            for path in super::sorted_entries(&directory) {
                if path.is_dir() && !path.is_symlink() {
                    stack.push(path);
                } else if path.is_file() && path.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
                    files.push(path);
                }
            }
        }
        files.sort();
        for path in files {
            if let Ok(relative) = path.strip_prefix(&root) {
                found.push(relative.to_string_lossy().into_owned());
                if found.len() >= MAX_LISTED {
                    return found;
                }
            }
        }
    }
    found
}
