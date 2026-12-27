//! Cascade's turn and backchannel models: the pinned snapshots, downloaded when missing, and their sidecar
//! workers, started when the call prepares so that opening it does not wait (`load_turn_models`,
//! `load_backchannel_model`).
use std::path::PathBuf;
use std::process::Command;

use async_trait::async_trait;

use super::backchannel::{BackchannelDecision, BackchannelModel};
use super::cascade::{CASCADE_MAX_PAUSE_MS, CascadeBackchannel, CascadeDetector, CascadeTurnEvent};
use super::turn::TurnDetector;
use crate::model::VoiceError;
use crate::store::{self, TurnModelPaths};
use crate::{download::download_snapshot, hf_cache};

async fn verified<T: Send + 'static>(
    check: impl FnOnce() -> Result<T, VoiceError> + Send + 'static,
) -> Result<T, VoiceError> {
    tokio::task::spawn_blocking(check).await.map_err(|error| VoiceError::new("verification", error.to_string()))?
}

/// A cached snapshot that fails its check is an error, never downloaded over.
async fn ensure<T: Send + 'static>(
    endpoint: &str,
    pins: &[(&str, &str, &str)],
    check: fn() -> Result<T, VoiceError>,
) -> Result<T, VoiceError> {
    match verified(check).await {
        Err(error) if error.code == "not_cached" => {}
        found => return found,
    }
    for (repo, revision, file) in pins {
        let files = [(*file).to_owned()];
        if hf_cache::find(repo, revision, &files).is_none() {
            download_snapshot(endpoint, &hf_cache::cache_dir(), repo, revision, &files).await?;
        }
    }
    verified(check).await
}

pub async fn ensure_turn_models(endpoint: &str) -> Result<TurnModelPaths, VoiceError> {
    let pins = [
        (store::SMART_TURN_REPO, store::SMART_TURN_REVISION, store::SMART_TURN_FILE),
        (store::SILERO_VAD_REPO, store::SILERO_VAD_REVISION, store::SILERO_VAD_FILE),
    ];
    ensure(endpoint, &pins, store::verified_turn_models).await
}

pub async fn ensure_backchannel_model(endpoint: &str) -> Result<PathBuf, VoiceError> {
    let pins = [(store::BACKCHANNEL_REPO, store::BACKCHANNEL_REVISION, store::BACKCHANNEL_FILE)];
    ensure(endpoint, &pins, store::verified_backchannel_model).await
}

/// Where the sidecar and its models come from.
#[derive(Clone, Debug)]
pub struct Sidecar {
    pub interpreter: PathBuf,
    pub endpoint: String,
}

impl Sidecar {
    fn command(&self, module: &str) -> Command {
        let mut command = Command::new(&self.interpreter);
        command.args(["-m", &format!("nexus_sidecar.voice.{module}")]);
        command
    }
}

pub struct SidecarDetector {
    sidecar: Sidecar,
    worker: Option<TurnDetector>,
}

impl SidecarDetector {
    pub fn new(sidecar: Sidecar) -> Self {
        Self { sidecar, worker: None }
    }
}

#[async_trait]
impl CascadeDetector for SidecarDetector {
    async fn load(&mut self) -> Result<(), String> {
        let paths = ensure_turn_models(&self.sidecar.endpoint).await.map_err(|error| error.message)?;
        let mut command = self.sidecar.command("turn");
        command.arg("--vad-model").arg(paths.vad).arg("--smart-turn-model").arg(paths.smart_turn);
        command.args(["--max-pause-ms", &CASCADE_MAX_PAUSE_MS.to_string()]);
        self.worker = Some(TurnDetector::spawn(command).await.map_err(|error| error.0)?);
        Ok(())
    }

    async fn feed(&mut self, samples: &[f32]) -> Result<Vec<CascadeTurnEvent>, String> {
        match &mut self.worker {
            Some(worker) => CascadeDetector::feed(worker, samples).await,
            None => Ok(Vec::new()),
        }
    }

    fn in_speech(&self) -> bool {
        self.worker.as_ref().is_some_and(TurnDetector::in_speech)
    }

    fn speech_prob(&self) -> f32 {
        self.worker.as_ref().map_or(0.0, TurnDetector::speech_prob)
    }
}

pub struct SidecarBackchannel {
    sidecar: Sidecar,
    worker: Option<BackchannelModel>,
}

impl SidecarBackchannel {
    pub fn new(sidecar: Sidecar) -> Self {
        Self { sidecar, worker: None }
    }
}

#[async_trait]
impl CascadeBackchannel for SidecarBackchannel {
    async fn load(&mut self) -> Result<(), String> {
        let path = ensure_backchannel_model(&self.sidecar.endpoint).await.map_err(|error| error.message)?;
        let mut command = self.sidecar.command("backchannel");
        command.arg("--model").arg(path);
        self.worker = Some(BackchannelModel::spawn(command).await.map_err(|error| error.0)?);
        Ok(())
    }

    async fn feed(&mut self, samples: &[f32], bot_state: [f32; 8]) -> Result<Option<BackchannelDecision>, String> {
        match &mut self.worker {
            Some(worker) => CascadeBackchannel::feed(worker, samples, bot_state).await,
            None => Ok(None),
        }
    }

    async fn reset(&mut self) -> Result<(), String> {
        match &mut self.worker {
            Some(worker) => CascadeBackchannel::reset(worker).await,
            None => Ok(()),
        }
    }
}
