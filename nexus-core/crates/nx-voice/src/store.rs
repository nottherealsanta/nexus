//! Pinned STT snapshot manifests and integrity checks.
use crate::{hf_cache, model::VoiceError};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Component, Path, PathBuf},
    sync::{Mutex, PoisonError},
};

pub const MODEL_ID: &str = "moondream/parakeet-redux";
pub const REVISION: &str = "2bf128600aac4b16946f7ed8372e56117fe5e23b";
pub const COHERE_MODEL_ID: &str = "mlx-community/cohere-transcribe-2.0-nano-8bit";
pub const COHERE_REVISION: &str = "a672c2ff33b580749bd81473b4526a1a0b021e9f";
pub const MLX_AUDIO_COMMIT: &str = "1e3eb780dc1f35913170c174988257a244d13246";
pub const BARK_MODEL_ID: &str = "ConwayResearch/Underdog-Bark-3.0-Clean";
pub const PHOTON_VERSION: &str = "2.6.1";
pub const KESTREL_VERSION: &str = "0.9.1";
pub const MLX_AUDIO_VERSION: &str = "0.6.12";
pub const MLX_VERSION: &str = "0.32.5";
pub const SMART_TURN_REPO: &str = "pipecat-ai/smart-turn-v3";
pub const SMART_TURN_REVISION: &str = "f766f81d3cfdf7737ac64aad813d91bbfd56bf93";
pub const SMART_TURN_FILE: &str = "smart-turn-v3.2-gpu.onnx";
pub const SILERO_VAD_REPO: &str = "onnx-community/silero-vad";
pub const SILERO_VAD_REVISION: &str = "e71cae966052b992a7eca6b17738916ce0eca4ec";
pub const SILERO_VAD_FILE: &str = "onnx/model.onnx";
pub const BACKCHANNEL_REPO: &str = "pipecat-ai/backchannel-detector";
pub const BACKCHANNEL_REVISION: &str = "4896f4774cdf1a9c5b581b0cd4a0c4000e8bb854";
pub const BACKCHANNEL_FILE: &str = "backchannel-fp32.onnx";
pub const SMART_TURN_MANIFEST: &[(&str, u64, &str)] =
    &[(SMART_TURN_FILE, 32_411_198, "ab8dc64b88713f90b571c15b714bd1330e6c883cad8763dacf65c9376dc539be")];
pub const SILERO_VAD_MANIFEST: &[(&str, u64, &str)] =
    &[(SILERO_VAD_FILE, 2_243_022, "a4a068cd6cf1ea8355b84327595838ca748ec29a25bc91fc82e6c299ccdc5808")];
pub const BACKCHANNEL_MANIFEST: &[(&str, u64, &str)] =
    &[(BACKCHANNEL_FILE, 3_869_783, "3e5d47740e5f75211cc78c5df701be9afe7b76c4115144212a18598766909240")];
pub const MANIFEST: &[(&str, u64, &str)] = &[
    ("model.safetensors", 177_774_490, "78ec25733ee0d0c1586d1346fc86db9d0c2e436e3a8ab1d32a82d1bb8f848d21"),
    ("config.json", 12_988, "503c653b2e3bb788adbcb04f5abdee532d958686564081baeed133ff10143f6e"),
    ("ternary.json", 57_970, "1221c6d3ce901ffe09c089da758a8db8b76189f80cff41c5afc244fc61e2051d"),
    ("tokenizer.json", 1_159_960, "bd321b096832a3f270bd3b2a88823957920f1a5c5ada71114a26ea729d0cbe91"),
];
pub const COHERE_MANIFEST: &[(&str, u64, &str)] = &[
    ("config.json", 2422, "1d19bb6e8606415cc7471971fc8dd9fb06793167c2205a926584f1e98a73bc59"),
    ("generation_config.json", 250, "66f1c7bee7c16a0ec29b660a9c178693aa3aebc527b5b49491eae5485f947bf4"),
    ("model.safetensors", 564_756_357, "f2f6c7d47702ff49b4b17d94f1876d92e136d6abfd74cc2364ddf0769764790f"),
    ("model.safetensors.index.json", 121_012, "dec1badb7abe7cf7402daba85a426daafcfda7ca8c437b697013c9235f35dc74"),
    ("processor_config.json", 1187, "c6b8badb39b4621af0348edf9c2fca088ff178d8b6e664933c5023ced493b773"),
    ("special_tokens_map.json", 4086, "d385b32b139031cd70ae6d5010b6ad47803e4e5e672418a8e2a10353eddb09bf"),
    ("tokenizer.json", 1_816_684, "e1d0e811976d86979b8d4320d26b52c626b45588b1d9bb39846613bdb054fee5"),
    ("tokenizer_config.json", 4238, "9acb489676f6933e83f121cb0974d1f055b283dca5b7bf7c99cc647c7942abc3"),
    ("chat_template.jinja", 1921, "54a355aeca36937a3152140f93316847497717c68bdcbd534ec0db154812746c"),
    (
        "alignment_tokenizer/tokenizer.json",
        1_639_617,
        "f8cc0473d6eddf38289a2084c3a12bbf211911ff95819fe5f3ee43c113bb1587",
    ),
    (
        "alignment_tokenizer/tokenizer_config.json",
        269,
        "0c661b8af99274bf302673793b8e85ae90050d330a8be42cf121f61c64c75f68",
    ),
];
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepoSnapshot {
    pub repo: String,
    pub revision: String,
    pub files: Vec<String>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelPaths {
    pub model_dir: PathBuf,
}
pub type Manifest = BTreeMap<String, (u64, String)>;
pub fn repos() -> Vec<RepoSnapshot> {
    vec![spec(MODEL_ID, REVISION, MANIFEST), spec(COHERE_MODEL_ID, COHERE_REVISION, COHERE_MANIFEST)]
}
fn spec(repo: &str, rev: &str, entries: &[(&str, u64, &str)]) -> RepoSnapshot {
    RepoSnapshot { repo: repo.into(), revision: rev.into(), files: entries.iter().map(|x| x.0.into()).collect() }
}
pub fn manifest_for(repo: &str) -> Result<Manifest, VoiceError> {
    let entries = match repo {
        MODEL_ID => MANIFEST,
        COHERE_MODEL_ID => COHERE_MANIFEST,
        SMART_TURN_REPO => SMART_TURN_MANIFEST,
        SILERO_VAD_REPO => SILERO_VAD_MANIFEST,
        BACKCHANNEL_REPO => BACKCHANNEL_MANIFEST,
        _ => return Err(VoiceError::new("invalid_model", format!("no pinned voice manifest for {repo}"))),
    };
    Ok(entries.iter().map(|(n, s, h)| (n.to_string(), (*s, h.to_string()))).collect())
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnModelPaths {
    pub vad: PathBuf,
    pub smart_turn: PathBuf,
}
fn verified_model_file(repo: &str, revision: &str, entries: &[(&str, u64, &str)]) -> Result<PathBuf, VoiceError> {
    let manifest: Vec<(String, u64, String)> = entries.iter().map(|(n, s, h)| ((*n).into(), *s, (*h).into())).collect();
    let directory = hf_cache::find_verified(repo, revision, &manifest)
        .map_err(|message| VoiceError::new("verification", message))?
        .ok_or_else(|| VoiceError::new("not_cached", format!("voice model {repo} is not fully cached")))?;
    Ok(directory.join(entries.first().map(|entry| entry.0).unwrap_or_default()))
}
pub fn verified_turn_models() -> Result<TurnModelPaths, VoiceError> {
    Ok(TurnModelPaths {
        vad: verified_model_file(SILERO_VAD_REPO, SILERO_VAD_REVISION, SILERO_VAD_MANIFEST)?,
        smart_turn: verified_model_file(SMART_TURN_REPO, SMART_TURN_REVISION, SMART_TURN_MANIFEST)?,
    })
}
pub fn verified_backchannel_model() -> Result<PathBuf, VoiceError> {
    verified_model_file(BACKCHANNEL_REPO, BACKCHANNEL_REVISION, BACKCHANNEL_MANIFEST)
}
pub fn expected_sizes() -> BTreeMap<String, u64> {
    repos()
        .into_iter()
        .map(|r| {
            let n = manifest_for(&r.repo).map(|m| m.values().map(|x| x.0).sum()).unwrap_or(0);
            (r.repo, n)
        })
        .collect()
}
pub fn expected_size() -> u64 {
    expected_sizes().get(MODEL_ID).copied().unwrap_or(0)
}
/// This machine's name as Python's `platform.machine()` reports it.
fn host_machine() -> String {
    match std::env::consts::ARCH {
        "aarch64" if cfg!(target_os = "macos") => "arm64".into(),
        other => other.into(),
    }
}
pub fn default_stt_model(system: Option<&str>, machine: Option<&str>) -> &'static str {
    let sys = system
        .map(str::to_owned)
        .or_else(|| std::env::consts::OS.eq("macos").then(|| "Darwin".into()))
        .unwrap_or_default();
    let mach = machine.map(str::to_ascii_lowercase).unwrap_or_else(host_machine);
    if sys == "Darwin" && mach == "arm64" { COHERE_MODEL_ID } else { MODEL_ID }
}
pub fn unsupported_reason(repo: &str, system: Option<&str>, machine: Option<&str>) -> Option<String> {
    if repo == MODEL_ID {
        return None;
    }
    if repo == COHERE_MODEL_ID {
        let sys = system
            .map(str::to_owned)
            .unwrap_or_else(|| if cfg!(target_os = "macos") { "Darwin".into() } else { String::new() });
        let mach = machine.map(str::to_ascii_lowercase).unwrap_or_else(host_machine);
        return (!(sys=="Darwin"&&mach=="arm64")).then(||format!("{COHERE_MODEL_ID} needs macOS on Apple silicon; use [voice] stt_model = \"{MODEL_ID}\" on this platform"));
    }
    if repo == BARK_MODEL_ID {
        return Some(format!(
            "Underdog Bark is no longer supported. Set [voice] stt_model = \"{COHERE_MODEL_ID}\" on Apple silicon or \"{MODEL_ID}\" elsewhere in config.toml and download the new model. Cached Bark files are left in place."
        ));
    }
    Some(format!("Only the pinned {COHERE_MODEL_ID} and {MODEL_ID} STT models are supported"))
}
pub fn verify_snapshot(repo: &str, directory: &Path, manifest: Option<&Manifest>) -> Result<PathBuf, VoiceError> {
    let expected = match manifest {
        Some(m) => m.clone(),
        None => manifest_for(repo)?,
    };
    if !directory.is_dir() {
        return Err(VoiceError::new("verification", "voice snapshot is missing"));
    }
    for (name, (size, digest)) in expected {
        let rel = Path::new(&name);
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(VoiceError::new("verification", "invalid voice manifest path"));
        }
        let path = directory.join(rel);
        let metadata = std::fs::metadata(&path)
            .map_err(|_| VoiceError::new("verification", format!("voice snapshot is missing {name}")))?;
        if !metadata.is_file() || metadata.len() != size {
            return Err(VoiceError::new("verification", format!("voice snapshot size mismatch for {name}")));
        }
        // In pieces: a model is half a gigabyte.
        let mut hash = Sha256::new();
        std::fs::File::open(&path)
            .and_then(|mut file| std::io::copy(&mut file, &mut hash))
            .map_err(|_| VoiceError::new("verification", format!("cannot read voice snapshot file {name}")))?;
        if format!("{:x}", hash.finalize()) != digest {
            return Err(VoiceError::new("verification", format!("voice snapshot hash mismatch for {name}")));
        }
    }
    Ok(directory.to_path_buf())
}
/// Size, modification and change time, and inode of each pinned file.
type Signatures = Vec<(u64, i64, i64, i64, i64, u64)>;

pub struct ModelStore {
    pub repo: Option<String>,
    /// Snapshots that passed verification; one is hashed again only when a file changed.
    verified: Mutex<HashMap<PathBuf, Signatures>>,
}
impl ModelStore {
    pub fn new(repo: Option<String>) -> Self {
        Self { repo, verified: Mutex::default() }
    }
    pub fn cache_sizes(&self) -> BTreeMap<String, u64> {
        repos()
            .into_iter()
            .map(|r| {
                let n = hf_cache::size(&r.repo);
                (r.repo, n)
            })
            .collect()
    }
    pub fn verified_paths(&self, repo: Option<&str>) -> Result<ModelPaths, VoiceError> {
        let selected = repo.or(self.repo.as_deref()).unwrap_or(MODEL_ID);
        let spec = repos()
            .into_iter()
            .find(|r| r.repo == selected)
            .ok_or_else(|| VoiceError::new("invalid_model", format!("no pinned voice manifest for {selected}")))?;
        let path = hf_cache::find(&spec.repo, &spec.revision, &spec.files)
            .ok_or_else(|| VoiceError::new("not_cached", "voice model is not fully cached"))?;
        let signatures = signatures(&path, &spec.files)?;
        let known = |store: &Self| store.verified.lock().unwrap_or_else(PoisonError::into_inner).get(&path).cloned();
        if known(self).as_ref() != Some(&signatures) {
            if let Err(error) = verify_snapshot(selected, &path, None) {
                tracing::warn!("voice model {selected} failed verification: {}", error.message);
                return Err(error);
            }
            self.verified.lock().unwrap_or_else(PoisonError::into_inner).insert(path.clone(), signatures);
        }
        Ok(ModelPaths { model_dir: path })
    }
}

fn signatures(directory: &Path, files: &[String]) -> Result<Signatures, VoiceError> {
    use std::os::unix::fs::MetadataExt as _;
    let signature = |name: &String| {
        let m = std::fs::metadata(directory.join(name))
            .map_err(|_| VoiceError::new("verification", format!("voice snapshot is missing {name}")))?;
        Ok((m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(), m.ino()))
    };
    files.iter().map(signature).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pinned values against the real files, for each model this machine has downloaded.
    #[test]
    fn cached_models_match_their_pinned_manifests() {
        for spec in repos() {
            if hf_cache::find(&spec.repo, &spec.revision, &spec.files).is_none() {
                eprintln!("{} is not downloaded; not checked", spec.repo);
                continue;
            }
            let store = ModelStore::new(Some(spec.repo.clone()));
            assert_eq!(store.verified_paths(None).map(drop).map_err(|e| e.message), Ok(()), "{}", spec.repo);
            assert_eq!(store.verified.lock().unwrap().len(), 1);
            // A remembered snapshot is not read again.
            let again = std::time::Instant::now();
            store.verified_paths(None).unwrap();
            assert!(again.elapsed().as_millis() < 100, "{} was hashed again", spec.repo);
        }
    }

    #[test]
    fn manifest_and_rejection() {
        assert_eq!(manifest_for(MODEL_ID).map(|m| m.len()), Ok(4));
        assert!(manifest_for("x/y").is_err());
        assert!(unsupported_reason(BARK_MODEL_ID, None, None).unwrap().contains("left in place"));
    }
}
