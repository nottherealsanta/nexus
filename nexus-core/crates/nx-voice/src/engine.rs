//! Isolated, offline STT worker client.
//!
//! The worker owns model loading and native inference libraries; this process only
//! validates the snapshot and exchanges bounded JSON/binary frames.
use crate::{audio, model::VoiceError};
use serde_json::{Value, json};
use std::{ffi::OsString, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    time::timeout,
};

pub const MODEL_ID: &str = "moondream/parakeet-redux";
pub const COHERE_MODEL_ID: &str = "mlx-community/cohere-transcribe-2.0-nano-8bit";
pub const MAX_AUDIO_BYTES: usize = 4 * 1024 * 1024;
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(180);
pub const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const PROXY_ENV: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "MOONDREAM_API_KEY",
    "MOONDREAM_API_BASE_URL",
];

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub model_id: String,
    pub model_dir: PathBuf,
    pub device: String,
    pub required_files: Vec<String>,
    pub worker_command: Vec<OsString>,
    pub load_timeout: Duration,
    pub transcribe_timeout: Duration,
}
impl EngineConfig {
    pub fn photon(model_dir: impl Into<PathBuf>) -> Self {
        Self {
            model_id: MODEL_ID.into(),
            model_dir: model_dir.into(),
            device: "auto".into(),
            required_files: ["model.safetensors", "config.json", "ternary.json", "tokenizer.json"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            worker_command: default_command(),
            load_timeout: LOAD_TIMEOUT,
            transcribe_timeout: TRANSCRIBE_TIMEOUT,
        }
    }
    pub fn cohere(model_dir: impl Into<PathBuf>) -> Self {
        Self {
            model_id: COHERE_MODEL_ID.into(),
            model_dir: model_dir.into(),
            device: "auto".into(),
            required_files: ["config.json", "model.safetensors"].into_iter().map(str::to_owned).collect(),
            worker_command: default_command(),
            load_timeout: LOAD_TIMEOUT,
            transcribe_timeout: TRANSCRIBE_TIMEOUT,
        }
    }
    pub fn with_command(mut self, command: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.worker_command = command.into_iter().map(Into::into).collect();
        self
    }
}
fn default_command() -> Vec<OsString> {
    ["python3", "-m", "nexus_sidecar.voice.stt"].into_iter().map(OsString::from).collect()
}

struct Running {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    device: String,
}
struct State {
    running: Option<Running>,
    closed: bool,
}
/// A serialized client for a single STT worker. A dropped client kills its child.
pub struct WorkerEngine {
    config: EngineConfig,
    state: Mutex<State>,
}
impl WorkerEngine {
    pub fn new(config: EngineConfig) -> Self {
        Self { config, state: Mutex::new(State { running: None, closed: false }) }
    }
    pub async fn load(&self) -> Result<(), VoiceError> {
        let mut state = self.state.lock().await;
        if state.closed {
            return Err(err("voice engine is closed"));
        }
        if state.running.is_some() {
            return Ok(());
        }
        self.validate_model()?;
        let mut command = self.command();
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let mut child = command.spawn().map_err(|e| err(format!("cannot start voice worker: {e}")))?;
        let stdin = child.stdin.take().ok_or_else(|| err("voice worker stdin is unavailable"))?;
        let stdout = child.stdout.take().ok_or_else(|| err("voice worker stdout is unavailable"))?;
        let mut running = Running { child, stdin, stdout: BufReader::new(stdout), device: self.config.device.clone() };
        let message = match timeout(self.config.load_timeout, read_json(&mut running.stdout)).await {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err(err("the voice worker did not respond in time")),
        };
        if message.get("error").is_some() {
            return Err(worker_error(&message));
        }
        if message.get("ready") != Some(&Value::Bool(true)) {
            return Err(err("voice worker did not report ready"));
        }
        running.device = message
            .get("device")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.device)
            .to_owned();
        state.running = Some(running);
        Ok(())
    }
    pub async fn device(&self) -> String {
        self.state.lock().await.running.as_ref().map(|r| r.device.clone()).unwrap_or_else(|| self.config.device.clone())
    }
    pub async fn transcribe(&self, wav: &[u8]) -> Result<String, VoiceError> {
        let mut state = self.state.lock().await;
        if state.closed {
            return Err(err("voice engine is closed"));
        }
        if state.running.is_none() {
            return Err(err("voice engine is not ready"));
        }
        audio::parse_wav(wav, audio::DEFAULT_MAX_SECONDS).map_err(|e| VoiceError::new(e.code, e.message))?;
        if wav.len() > MAX_AUDIO_BYTES {
            return Err(err("invalid audio length"));
        }
        // Taken out for the request: a cancelled or failed request drops it, which kills the worker.
        let mut running = state.running.take().ok_or_else(|| err("voice worker is not running"))?;
        if running.child.try_wait().map_err(|e| err(format!("voice worker status failed: {e}")))?.is_some() {
            return Err(err("voice worker is not running"));
        }
        let head = json!({"bytes": wav.len()});
        running
            .stdin
            .write_all(format!("{head}\n").as_bytes())
            .await
            .map_err(|e| err(format!("voice worker stopped: {e}")))?;
        running.stdin.write_all(wav).await.map_err(|e| err(format!("voice worker stopped: {e}")))?;
        running.stdin.flush().await.map_err(|e| err(format!("voice worker stopped: {e}")))?;
        let response = match timeout(self.config.transcribe_timeout, read_json(&mut running.stdout)).await {
            Ok(result) => result?,
            Err(_) => return Err(err("the voice worker did not respond in time")),
        };
        if response.get("error").is_some() {
            return Err(worker_error(&response));
        }
        let text = response
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| err("STT worker returned an invalid transcript"))?;
        let text = text.trim().to_owned();
        state.running = Some(running);
        Ok(text)
    }
    pub async fn close(&self) {
        let mut state = self.state.lock().await;
        state.closed = true;
        if let Some(mut running) = state.running.take() {
            let _ = running.stdin.shutdown().await;
            if timeout(STOP_TIMEOUT, running.child.wait()).await.is_err() {
                let _ = running.child.kill().await;
                let _ = running.child.wait().await;
            }
        }
    }
    fn validate_model(&self) -> Result<(), VoiceError> {
        if !self.config.model_dir.is_dir() {
            return Err(err("verified STT model directory is missing"));
        }
        let missing: Vec<_> =
            self.config.required_files.iter().filter(|n| !self.config.model_dir.join(n).is_file()).cloned().collect();
        if !missing.is_empty() {
            return Err(err(format!("verified STT model files are incomplete: {}", missing.join(", "))));
        }
        Ok(())
    }
    fn command(&self) -> Command {
        let mut it = self.config.worker_command.iter();
        let mut cmd = Command::new(it.next().map(OsString::from).unwrap_or_else(|| "python3".into()));
        cmd.args(it);
        cmd.envs(std::env::vars_os().filter(|(k, _)| !PROXY_ENV.iter().any(|name| k == name)));
        cmd.env("HF_HUB_OFFLINE", "1")
            .env("TRANSFORMERS_OFFLINE", "1")
            .env("HF_HUB_DISABLE_TELEMETRY", "1")
            .env("DO_NOT_TRACK", "1")
            .env("OMP_WAIT_POLICY", "passive")
            .env("PYTHONUNBUFFERED", "1")
            .env("NEXUS_SIDECAR_PARENT_PID", std::process::id().to_string())
            .env("NEXUS_VOICE_MODEL_DIR", &self.config.model_dir)
            .env("NEXUS_VOICE_MODEL_ID", &self.config.model_id)
            .env("NEXUS_VOICE_DEVICE", &self.config.device);
        cmd
    }
}
async fn read_json(reader: &mut BufReader<ChildStdout>) -> Result<Value, VoiceError> {
    let mut line = Vec::new();
    let n = (&mut *reader)
        .take(1 << 20)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| err(format!("voice worker read failed: {e}")))?;
    if n == 0 {
        return Err(err("voice worker stopped"));
    }
    serde_json::from_slice(&line).map_err(|_| err("voice worker returned invalid data"))
}
fn worker_error(v: &Value) -> VoiceError {
    let code = v.get("error").and_then(Value::as_str).unwrap_or("voice_worker_failed");
    let message = v.get("message").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(code);
    VoiceError::new(code, message)
}
fn err(message: impl Into<String>) -> VoiceError {
    VoiceError::new("voice_worker_failed", message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn worker_protocol_and_load_validation() {
        let dir = tempfile::tempdir().expect("tempdir");
        for f in ["model.safetensors", "config.json", "ternary.json", "tokenizer.json"] {
            std::fs::write(dir.path().join(f), b"x").expect("fixture");
        }
        let script = dir.path().join("fake.py");
        std::fs::write(
            &script,
            "echo '{\"ready\":true,\"device\":\"cpu\"}'\nread line; echo '{\"text\":\" hello \"}'; cat >/dev/null\n",
        )
        .expect("script");
        let e = WorkerEngine::new(
            EngineConfig::photon(dir.path()).with_command(["/bin/sh".into(), script.into_os_string()]),
        );
        assert!(e.load().await.is_ok());
        assert_eq!(e.device().await, "cpu");
        assert_eq!(
            e.transcribe(&audio::silence(0.1).expect("wav")).await.err().map(|e| e.message),
            Some("audio is shorter than 0.2 seconds".to_owned())
        );
        assert_eq!(e.transcribe(&audio::silence(1.0).expect("wav")).await, Ok("hello".to_owned()));
        e.close().await;
    }
}
