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
    // The shape `huggingface_hub` sends for the Python Core.
    let client = reqwest::Client::builder()
        .user_agent("unknown/None; hf_hub/2.3.0; python/3.13")
        .build()
        .map_err(|e| err(format!("Hugging Face API request failed: {e}")))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn write_response(stream: &mut tokio::net::TcpStream, status: &str, body: &[u8], extra: &str) {
        let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n", body.len());
        stream.write_all(head.as_bytes()).await.expect("head");
        stream.write_all(body).await.expect("body");
        let _ = stream.shutdown().await;
    }

    #[tokio::test]
    async fn downloads_resumes_and_links_pinned_snapshot_from_local_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let commit = "a".repeat(40);
        let config_hash = "b".repeat(64);
        let weights_hash = "c".repeat(64);
        let metadata = serde_json::json!({
            "sha": commit,
            "siblings": [
                {"rfilename": "config.json", "blobId": config_hash},
                {"rfilename": "weights.bin", "lfs": {"sha256": weights_hash}},
            ]
        })
        .to_string();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut request = Vec::new();
                let mut buffer = [0u8; 2048];
                loop {
                    let read = stream.read(&mut buffer).await.expect("read");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request);
                let path = text.lines().next().and_then(|line| line.split_whitespace().nth(1)).unwrap_or("");
                let range = text.to_ascii_lowercase().contains("range: bytes=3-");
                match path {
                    "/api/models/org/model/revision/main" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            metadata.as_bytes(),
                            "Content-Type: application/json\r\n",
                        )
                        .await;
                    }
                    "/org/model/resolve/main/config.json" if range => {
                        write_response(&mut stream, "206 Partial Content", b"lo", "Content-Range: bytes 3-4/5\r\n")
                            .await;
                    }
                    "/org/model/resolve/main/config.json" => {
                        write_response(&mut stream, "200 OK", b"hello", "").await;
                    }
                    "/org/model/resolve/main/weights.bin" => {
                        write_response(&mut stream, "200 OK", b"weights", "").await;
                    }
                    other => panic!("unexpected path {other}"),
                }
            }
        });

        let cache = tempfile::tempdir().expect("cache");
        let root = cache.path();
        let repo_root = cache_repo(root, "org/model").expect("repo");
        std::fs::create_dir_all(repo_root.join("blobs")).expect("blobs");
        std::fs::write(repo_root.join("blobs").join(format!("{config_hash}.incomplete")), b"hel").expect("partial");
        let endpoint = format!("http://127.0.0.1:{port}");
        let snapshot = download_snapshot(
            &endpoint,
            root,
            "org/model",
            "main",
            &["config.json".to_owned(), "weights.bin".to_owned()],
        )
        .await
        .expect("download");
        tokio::time::timeout(std::time::Duration::from_secs(5), server).await.expect("server").expect("server task");
        assert_eq!(std::fs::read_to_string(snapshot.join("config.json")).expect("config"), "hello");
        assert_eq!(std::fs::read(snapshot.join("weights.bin")).expect("weights"), b"weights");
        assert_eq!(std::fs::read_to_string(repo_root.join("blobs").join(&config_hash)).expect("blob"), "hello");
        assert_eq!(std::fs::read(repo_root.join("blobs").join(&weights_hash)).expect("blob"), b"weights");
        assert!(!repo_root.join("blobs").join(format!("{config_hash}.incomplete")).exists());
        assert_eq!(std::fs::read_to_string(repo_root.join("refs").join("main")).expect("ref"), commit);
        assert!(repo_root.join("snapshots").join(&commit).is_dir());
    }
}

#[cfg(test)]
mod user_agent_tests {
    use super::*;

    #[tokio::test]
    async fn model_download_names_itself() {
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
        let cache = std::env::temp_dir().join("nx-voice-ua");
        assert!(download_snapshot(&url, &cache, "a/b", "main", &[]).await.is_err());
        assert!(server.join().unwrap().contains("user-agent: unknown/None; hf_hub/2.3.0; python/3.13\r\n"));
    }
}
