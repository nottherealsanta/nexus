//! The daemon's one speech-to-text worker (`voice/manager.py` wiring in `server.py`): the configured model,
//! its sidecar worker process and the consented download. Dictation, the Manager and recordings share it.

use std::path::PathBuf;
use std::sync::Arc;

use nx_voice::engine::{EngineConfig, WorkerEngine};
use nx_voice::manager::{Host, Limits, VoiceManager};
use nx_voice::speech::SpeechService;
use nx_voice::store::{COHERE_MODEL_ID, MODEL_ID, ModelStore};

const PHOTON_MODULES: &str = "moondream kestrel kestrel_native kestrel_kernels torch numpy huggingface_hub";
const COHERE_MODULES: &str = "mlx_audio mlx numpy huggingface_hub";

pub fn configured_repo() -> String {
    let read = nx_config::ConfigFile::user().and_then(|file| file.read());
    read.ok()
        .and_then(|data| data["values"]["voice"]["stt_model"].as_str().map(str::to_owned))
        .unwrap_or_else(|| MODEL_ID.to_owned())
}

/// The text-to-speech model download, kept between status reads.
#[derive(Clone, Default)]
pub struct TtsJob {
    pub running: bool,
    pub error: Option<String>,
}

/// The one text-to-speech worker.
pub fn speech() -> SpeechService {
    SpeechService::new([interpreter().into_os_string(), "-m".into(), "nexus_sidecar.voice.tts".into()])
}

/// Where models are downloaded from.
pub fn endpoint() -> String {
    std::env::var("HF_ENDPOINT").unwrap_or_else(|_| "https://huggingface.co".into())
}

pub fn interpreter() -> PathBuf {
    nx_base::sidecar::sidecar_python().unwrap_or_else(|_| PathBuf::from("python3"))
}

/// Whether the engine's runtime packages are installed in the sidecar environment. Blocking.
fn available(repo: &str) -> bool {
    let modules = match repo {
        MODEL_ID => PHOTON_MODULES,
        COHERE_MODEL_ID => COHERE_MODULES,
        _ => return false,
    };
    let query = format!(
        "import importlib.util, sys; sys.exit(0 if all(importlib.util.find_spec(m) for m in '{modules}'.split()) else 1)"
    );
    std::process::Command::new(interpreter()).args(["-c", &query]).output().is_ok_and(|out| out.status.success())
}

pub fn manager() -> VoiceManager {
    let host = Host {
        repo: Arc::new(configured_repo),
        available: Arc::new(available),
        engine: Arc::new(|repo, paths| {
            let config = if repo == COHERE_MODEL_ID {
                EngineConfig::cohere(paths.model_dir)
            } else {
                EngineConfig::photon(paths.model_dir)
            };
            let command = [interpreter().into_os_string(), "-m".into(), "nexus_sidecar.voice.stt".into()];
            Arc::new(WorkerEngine::new(config.with_command(command)))
        }),
        download: Arc::new(|repo| {
            Box::pin(async move {
                let store = ModelStore::new(None);
                nx_voice::download::download_stt(&store, Some(&repo), &endpoint())
                    .await
                    .map(drop)
                    .map_err(|error| error.message)
            })
        }),
    };
    VoiceManager::new(host, ModelStore::new(None), Limits::default())
}
