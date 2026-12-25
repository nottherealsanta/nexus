//! Consent-gated downloads into the standard Hugging Face hub cache.
use crate::{
    hf_cache,
    model::VoiceError,
    store::{self, ModelPaths, ModelStore},
};
use serde_json::Value;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

fn err(message: impl Into<String>) -> VoiceError {
    VoiceError::new("download", message)
}
fn safe_relative(value: &str) -> bool {
    let p = Path::new(value);
    !p.as_os_str().is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)))
}
fn cache_repo(root: &Path, repo: &str) -> Result<PathBuf, VoiceError> {
    if repo.split('/').count() != 2 || repo.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
        return Err(err("invalid Hugging Face repository id"));
    }
    Ok(root.join(format!("models--{}", repo.replace('/', "--"))))
}
/// Fetch a pinned file allowlist via the HF HTTP API. The endpoint is injectable for local tests.
pub async fn download_snapshot(
    endpoint: &str,
    cache: &Path,
    repo: &str,
    revision: &str,
    files: &[String],
) -> Result<PathBuf, VoiceError> {
    let repo_root = cache_repo(cache, repo)?;
    let client = reqwest::Client::new();
    let api = format!("{}/api/models/{}/revision/{}", endpoint.trim_end_matches('/'), repo, revision);
    let response = client.get(api).send().await.map_err(|e| err(format!("Hugging Face API request failed: {e}")))?;
    if !response.status().is_success() {
        return Err(err(format!("Hugging Face API returned {}", response.status())));
    }
    let body = response.text().await.map_err(|e| err(format!("cannot read Hugging Face API response: {e}")))?;
    let metadata: Value =
        serde_json::from_str(&body).map_err(|e| err(format!("invalid Hugging Face API response: {e}")))?;
    let commit = metadata
        .get("sha")
        .and_then(Value::as_str)
        .ok_or_else(|| err("Hugging Face API response has no commit hash"))?;
    if !commit.bytes().all(|b| b.is_ascii_hexdigit()) || commit.len() != 40 {
        return Err(err("invalid Hugging Face commit hash"));
    }
    let siblings = metadata
        .get("siblings")
        .and_then(Value::as_array)
        .ok_or_else(|| err("Hugging Face API response has no file list"))?;
    let blobs = repo_root.join("blobs");
    let snapshot = repo_root.join("snapshots").join(commit);
    tokio::fs::create_dir_all(&blobs).await.map_err(|e| err(format!("cannot create cache: {e}")))?;
    tokio::fs::create_dir_all(&snapshot).await.map_err(|e| err(format!("cannot create snapshot: {e}")))?;
    let selected: Vec<String> = if files.is_empty() {
        siblings.iter().filter_map(|f| f.get("rfilename").and_then(Value::as_str).map(str::to_owned)).collect()
    } else {
        files.to_vec()
    };
    for file in &selected {
        if !safe_relative(file) {
            return Err(err("invalid voice manifest path"));
        }
        let info = siblings
            .iter()
            .find(|f| f.get("rfilename").and_then(Value::as_str) == Some(file))
            .ok_or_else(|| err(format!("Hugging Face snapshot is missing {file}")))?;
        let hash = info
            .pointer("/lfs/sha256")
            .and_then(Value::as_str)
            .or_else(|| info.get("blobId").and_then(Value::as_str))
            .ok_or_else(|| err(format!("Hugging Face metadata has no blob id for {file}")))?;
        if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err("invalid Hugging Face blob id"));
        }
        let blob = blobs.join(hash);
        let partial = blobs.join(format!("{hash}.incomplete"));
        if !blob.exists() {
            let current = tokio::fs::metadata(&partial).await.map(|m| m.len()).unwrap_or(0);
            let url = format!("{}/{}/resolve/{}/{}", endpoint.trim_end_matches('/'), repo, revision, file);
            let mut req = client.get(url);
            if current > 0 {
                req = req.header(reqwest::header::RANGE, format!("bytes={current}-"));
            }
            let mut response = req.send().await.map_err(|e| err(format!("Hugging Face file request failed: {e}")))?;
            if !response.status().is_success() {
                return Err(err(format!("Hugging Face file request returned {}", response.status())));
            }
            let append = current > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
            let mode = if append {
                tokio::fs::OpenOptions::new().create(true).append(true).open(&partial).await
            } else {
                tokio::fs::File::create(&partial).await
            };
            let mut output = mode.map_err(|e| err(format!("cannot open incomplete cache blob: {e}")))?;
            while let Some(chunk) =
                response.chunk().await.map_err(|e| err(format!("Hugging Face download failed: {e}")))?
            {
                tokio::io::AsyncWriteExt::write_all(&mut output, &chunk)
                    .await
                    .map_err(|e| err(format!("cannot write cache blob: {e}")))?;
            }
            tokio::io::AsyncWriteExt::flush(&mut output)
                .await
                .map_err(|e| err(format!("cannot flush cache blob: {e}")))?;
            tokio::fs::rename(&partial, &blob).await.map_err(|e| err(format!("cannot finalize cache blob: {e}")))?;
        }
        let target = snapshot.join(file);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| err(format!("cannot create snapshot path: {e}")))?;
        }
        if tokio::fs::symlink_metadata(&target).await.is_ok() {
            tokio::fs::remove_file(&target).await.map_err(|e| err(format!("cannot replace snapshot file: {e}")))?;
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&blob, &target).map_err(|e| err(format!("cannot link cached blob: {e}")))?;
        }
        #[cfg(not(unix))]
        {
            tokio::fs::copy(&blob, &target).await.map_err(|e| err(format!("cannot copy cached blob: {e}")))?;
        }
    }
    tokio::fs::create_dir_all(repo_root.join("refs"))
        .await
        .map_err(|e| err(format!("cannot create cache refs: {e}")))?;
    tokio::fs::write(repo_root.join("refs").join(revision), commit)
        .await
        .map_err(|e| err(format!("cannot write cache ref: {e}")))?;
    Ok(snapshot)
}
/// Download the selected pinned STT manifest, then verify every byte.
pub async fn download_stt(store: &ModelStore, repo: Option<&str>, endpoint: &str) -> Result<ModelPaths, VoiceError> {
    let selected = repo.or(store.repo.as_deref()).unwrap_or(store::MODEL_ID);
    let spec = store::repos()
        .into_iter()
        .find(|r| r.repo == selected)
        .ok_or_else(|| VoiceError::new("invalid_model", format!("no pinned voice manifest for {selected}")))?;
    download_snapshot(endpoint, &hf_cache::cache_dir(), &spec.repo, &spec.revision, &spec.files).await?;
    let owned = Arc::new(ModelStore::new(store.repo.clone()));
    let selected = selected.to_owned();
    tokio::task::spawn_blocking(move || owned.verified_paths(Some(&selected)))
        .await
        .map_err(|e| err(format!("voice verification task failed: {e}")))?
}
/// Download a TTS file allowlist. An empty list means all repository files.
pub async fn download_tts(
    endpoint: &str,
    repo: &str,
    revision: &str,
    files: Vec<String>,
    cache: &Path,
) -> Result<PathBuf, VoiceError> {
    download_snapshot(endpoint, cache, repo, revision, &files).await
}
/// Remove one repository cache folder and return bytes freed; unrelated cache entries are untouched.
pub async fn remove(repo: &str) -> Result<u64, VoiceError> {
    let root = hf_cache::cache_dir();
    let folder = cache_repo(&root, repo)?;
    if !folder.is_dir() || folder.parent() != Some(root.as_path()) {
        return Ok(0);
    }
    let freed = hf_cache::size(repo);
    let folder = folder.clone();
    tokio::task::spawn_blocking(move || std::fs::remove_dir_all(folder))
        .await
        .map_err(|e| err(format!("cache removal task failed: {e}")))?
        .map_err(|e| err(format!("cannot remove cached model: {e}")))?;
    Ok(freed)
}
