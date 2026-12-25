//! Fingerprint of the code this process runs and of the code on disk now (`doctor.source_fingerprint`).
//!
//! While the Python package is still in the checkout, the fingerprint is the SHA-256 of `nexus/**/*.py`
//! computed exactly as `doctor.py` does (signature of path/mtime/size cached in `home/cache/
//! source-fingerprint.json`, 16 hex digits), so the Python and Rust Cores report the same `code`.
//! Installed without the Python tree, it falls back to the same 16-hex digest of the running binary.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

static CACHE: Mutex<Option<(String, String, String)>> = Mutex::new(None);

fn executable() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// The `nexus` package directory in the checkout, if this is a development run.
fn python_root() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(exe) = executable() {
        for ancestor in exe.ancestors() {
            candidates.push(ancestor.join("nexus"));
            candidates.push(ancestor.join("nexus-core").join("nexus"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors() {
            candidates.push(ancestor.join("nexus"));
            candidates.push(ancestor.join("nexus-core").join("nexus"));
        }
    }
    candidates.into_iter().find(|dir| dir.join("__init__.py").is_file() && dir.join("server.py").is_file())
}

fn python_files(root: &Path) -> Vec<(String, PathBuf, u128, u64)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf, u128, u64)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_dir() {
                walk(&path, root, out);
            } else if path.extension().is_some_and(|ext| ext == "py")
                && let Ok(meta) = std::fs::metadata(&path)
                && let Ok(modified) = meta.modified()
                && let Ok(mtime) = modified.duration_since(UNIX_EPOCH)
            {
                let name = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                out.push((name, path, mtime.as_nanos(), meta.len()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn hex16(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>().chars().take(16).collect()
}

fn cache_path() -> Option<PathBuf> {
    nx_base::paths::home().ok().map(|home| home.join("cache").join("source-fingerprint.json"))
}

fn python_fingerprint(root: &Path) -> String {
    let files = python_files(root);
    let root_text = root.to_string_lossy().into_owned();
    let mut signature_text = root_text.clone();
    for (name, _, mtime_ns, size) in &files {
        signature_text.push('\n');
        signature_text.push_str(&format!("{name}:{mtime_ns}:{size}"));
    }
    let signature = hex_bytes(&Sha256::digest(signature_text.as_bytes()));
    let cache = cache_path();
    if let Some(cache) = &cache
        && let Ok(text) = std::fs::read_to_string(cache)
        && let Ok(saved) = nx_base::json::loads(&text)
        && saved.get("signature").and_then(serde_json::Value::as_str) == Some(signature.as_str())
        && let Some(value) = saved.get("fingerprint")
    {
        return match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
    }
    let mut digest = Sha256::new();
    for (name, path, _, _) in &files {
        digest.update(name.as_bytes());
        if let Ok(bytes) = std::fs::read(path) {
            digest.update(bytes);
        }
    }
    let fingerprint = hex16(&digest.finalize());
    if let Some(cache) = cache
        && cache.parent().and_then(Path::parent).is_some_and(Path::is_dir)
    {
        if let Some(parent) = cache.parent() {
            let _ = std::fs::create_dir_all(parent);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let saved = serde_json::json!({"signature": signature, "fingerprint": fingerprint});
        let temp = cache.with_file_name(format!(
            "{}.{}.tmp",
            cache
                .file_name()
                .map_or_else(|| "source-fingerprint.json".to_owned(), |n| n.to_string_lossy().into_owned()),
            std::process::id()
        ));
        if std::fs::write(&temp, saved.to_string()).is_ok() {
            let _ = std::fs::rename(&temp, cache);
        }
    }
    fingerprint
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn exe_fingerprint() -> String {
    let Some(path) = executable() else { return String::new() };
    let Ok(meta) = std::fs::metadata(&path) else { return String::new() };
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    let signature = format!("{}:{mtime}:{}", path.display(), meta.len());
    let key = path.to_string_lossy().into_owned();
    if let Ok(cache) = CACHE.lock()
        && let Some((cached_key, cached_signature, value)) = cache.as_ref()
        && *cached_key == key
        && *cached_signature == signature
    {
        return value.clone();
    }
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(&path) else {
        return CACHE.lock().ok().and_then(|c| c.as_ref().map(|(_, _, v)| v.clone())).unwrap_or_default();
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(_) => return String::new(),
        }
    }
    let value = hex16(&hasher.finalize());
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((key, signature, value.clone()));
    }
    value
}

/// The checkout's fingerprint now; a vanished or replaced file falls back to the last known value.
pub fn fingerprint() -> String {
    match python_root() {
        Some(root) => python_fingerprint(&root),
        None => exe_fingerprint(),
    }
}
