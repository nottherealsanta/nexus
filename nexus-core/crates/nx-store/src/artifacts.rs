//! Durable storage for media a session produced (`artifacts.py`). Bytes live once per content in
//! `<home>/artifacts/<sha256>`; the `artifact` table says which session made each one.

use std::io::{self, Write};
use std::path::PathBuf;

use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};

use crate::error::{Error, Result};

pub const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
/// What providers take as input.
pub const MODEL_IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

pub fn directory() -> Result<PathBuf> {
    Ok(nx_base::paths::home().map_err(|e| Error::Io(io::Error::other(e.to_string())))?.join("artifacts"))
}

fn is_sha(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn blob_path(sha: &str) -> Result<PathBuf> {
    if !is_sha(sha) {
        return Err(Error::value("not an artifact hash"));
    }
    Ok(directory()?.join(sha))
}

pub fn clean_mime(mime: Option<&str>) -> String {
    let mime = mime.unwrap_or_default().split(';').next().unwrap_or_default().trim().to_lowercase();
    let part = |p: &str| {
        p.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-'))
    };
    match mime.split_once('/') {
        Some((kind, sub)) if part(kind) && part(sub) => mime,
        _ => "application/octet-stream".into(),
    }
}

/// Base64 from a server, tolerant of whitespace and a data-URL prefix.
pub fn decode(data: &str) -> Result<Vec<u8>> {
    let data = match data.strip_prefix("data:") {
        Some(_) => data.split_once(',').map_or("", |(_, rest)| rest),
        None => data,
    };
    let cleaned: String = data.chars().filter(|c| !nx_base::compat::is_py_space(*c)).collect();
    let config = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical)
        .with_decode_allow_trailing_bits(true);
    GeneralPurpose::new(&base64::alphabet::STANDARD, config)
        .decode(cleaned)
        .map_err(|_| Error::value("not valid base64"))
}

pub fn sha256(raw: &[u8]) -> String {
    crate::payloads::body_sha(raw)
}

/// Store the bytes (once) and return their hash.
pub fn write_blob(raw: &[u8]) -> Result<String> {
    if raw.is_empty() {
        return Err(Error::value("artifact is empty"));
    }
    if raw.len() > MAX_ARTIFACT_BYTES {
        return Err(Error::value(format!("artifact exceeds {MAX_ARTIFACT_BYTES} bytes")));
    }
    let sha = sha256(raw);
    let path = blob_path(&sha)?;
    if !path.exists() {
        let parent = directory()?;
        std::fs::create_dir_all(&parent)?;
        let tmp = parent.join(format!(".{sha}.{}.tmp", std::process::id()));
        std::fs::File::create(&tmp)?.write_all(raw)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(sha)
}

pub fn read_blob(sha: &str) -> Result<Vec<u8>> {
    Ok(std::fs::read(blob_path(sha)?)?)
}

pub fn remove_blob(sha: &str) -> Result<()> {
    match std::fs::remove_file(blob_path(sha)?) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
