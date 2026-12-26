//! Fingerprint of the code this process runs and of the code on disk now (`doctor.source_fingerprint`): the first 16 hex
//! digits of the binary's SHA-256. Python hashed its source files; here the binary is the code, also in a checkout.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

static CACHE: Mutex<Option<(String, String, String)>> = Mutex::new(None);

fn executable() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

fn hex16(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>().chars().take(16).collect()
}

/// The binary's fingerprint now; one that vanished or is being replaced keeps its last known value.
pub fn fingerprint() -> String {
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
