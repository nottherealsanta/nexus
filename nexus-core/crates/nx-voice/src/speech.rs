//! Text to speech: a warm ptts worker whose audio streams back to the client.
//!
//! The worker (`nexus_sidecar.voice.tts`) plays nothing: it writes framed PCM16 to Core, which streams a WAV to
//! whichever client asked. The model is read from the HF cache only, never downloaded here.
//!
//! Worker protocol: Core writes one JSON line `{"text": ..., "voice": ...}` or the line `stop`; the worker answers
//! with frames, each a JSON header line `{"rate": N, "bytes": M}` followed by M bytes of mono PCM16, then
//! `{"done": true}` or `{"error": "<code>"}` for the end of that request.

use std::{ffi::OsString, process::Stdio, sync::Arc, sync::Mutex, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, mpsc},
    task::AbortHandle,
};

use crate::{hf_cache, voices};

pub const MAX_TEXT_CHARS: usize = 20_000;
pub const MAX_AUDIO_SECONDS: usize = 180;
pub const IDLE_UNLOAD: Duration = Duration::from_secs(600);
const DEFAULT_REPO: &str = "gradium/phonon-40m-en";
const HEADER_LIMIT: u64 = 1 << 20;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpeechError {
    pub code: String,
    pub message: String,
}

impl SpeechError {
    pub fn new(code: impl Into<String>) -> Self {
        let code = code.into();
        let message = match code.as_str() {
            "speech_dependency_missing" => "Speech needs the voice extra: nexus voice init",
            "speech_model_not_cached" => "The speech model is not downloaded",
            "speech_model_unavailable" => "The speech model could not be loaded",
            "speech_voice_unavailable" => "The chosen voice could not be loaded (it is downloaded on first use)",
            "speech_unavailable" => "Speech could not be completed",
            "speech_busy" => "Speech is already playing",
            "speech_no_answer" => "There is no completed answer to speak",
            "speech_turn_active" => "Wait for the current turn to finish",
            "speech_text_too_long" => "The answer is too long to speak (20,000 character limit)",
            other => other,
        }
        .to_owned();
        Self { code, message }
    }
}

impl std::fmt::Display for SpeechError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpeechError {}

fn unavailable<E>(_: E) -> SpeechError {
    SpeechError::new("speech_unavailable")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Turn {
    pub status: String,
    pub start_seq: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AnswerPart {
    Text(String),
    ToolCall,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnswerMessage {
    pub role: String,
    pub parts: Vec<AnswerPart>,
}

/// The two store reads [`final_answer`] needs: ordered turns, and messages after a sequence.
pub trait AnswerStore {
    type Error;
    fn turns_for_session(&self, session_id: &str) -> Result<Vec<Turn>, Self::Error>;
    fn messages_after_seq(&self, session_id: &str, seq: i64) -> Result<Vec<AnswerMessage>, Self::Error>;
}

/// The final text of the latest completed turn, and nothing else.
pub fn final_answer<S: AnswerStore>(store: &S, session_id: &str) -> Result<String, SpeechError> {
    let none = || SpeechError::new("speech_no_answer");
    let turns = store.turns_for_session(session_id).map_err(unavailable)?;
    if turns.iter().any(|t| t.status == "running") {
        return Err(SpeechError::new("speech_turn_active"));
    }
    let done = turns.iter().rev().find(|t| t.status == "completed").ok_or_else(none)?;
    let messages = store.messages_after_seq(session_id, done.start_seq.unwrap_or(0)).map_err(unavailable)?;
    let answer = messages.iter().rev().find(|m| m.role == "assistant").ok_or_else(none)?;
    if answer.parts.contains(&AnswerPart::ToolCall) {
        return Err(none());
    }
    let text: String = answer
        .parts
        .iter()
        .filter_map(|p| match p {
            AnswerPart::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    if text.trim().is_empty() {
        return Err(none());
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(SpeechError::new("speech_text_too_long"));
    }
    Ok(text)
}

/// A streaming WAV header: the sizes are unknown, so both are 0xFFFFFFFF.
pub fn wav_header(rate: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&rate.saturating_mul(2).to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    h
}

// stdin and stdout are locked separately, so `stop` can be written while a frame is being read.
#[derive(Clone)]
struct Pipes {
    stdin: Arc<AsyncMutex<ChildStdin>>,
    stdout: Arc<AsyncMutex<BufReader<ChildStdout>>>,
    id: u64,
}

struct Worker {
    child: Child,
    pipes: Pipes,
    repo: String,
}

#[derive(Default)]
struct State {
    worker: Option<Worker>,
    next_id: u64,
    busy: bool,
    wake_held: bool,
    warming: bool,
    idle: Option<AbortHandle>,
}

impl State {
    fn cancel_idle(&mut self) {
        if let Some(idle) = self.idle.take() {
            idle.abort();
        }
    }

    fn unload(&mut self) {
        self.cancel_idle();
        if let Some(mut worker) = self.worker.take() {
            // Fails only when the child has already exited.
            let _ = worker.child.start_kill();
        }
    }
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn schedule_idle(shared: &Arc<Mutex<State>>, state: &mut State) {
    if state.wake_held || state.worker.is_none() {
        return;
    }
    state.cancel_idle();
    let shared = Arc::clone(shared);
    let task = tokio::spawn(async move {
        tokio::time::sleep(IDLE_UNLOAD).await;
        let mut state = lock(&shared);
        state.idle = None;
        state.unload();
    });
    state.idle = Some(task.abort_handle());
}

/// Releases `busy` when a request ends; unloads the worker unless the request ended cleanly.
struct Request {
    state: Arc<Mutex<State>>,
    clean: bool,
    _gate: OwnedMutexGuard<()>,
}

impl Drop for Request {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.busy = false;
        if self.clean {
            schedule_idle(&self.state, &mut state);
        } else {
            state.unload();
        }
    }
}

/// The receiving end of the streamed WAV chunks; `next` returns `None` at the end. Dropping it stops synthesis.
pub struct SpeechFrames {
    receiver: mpsc::Receiver<Vec<u8>>,
}

impl SpeechFrames {
    pub async fn next(&mut self) -> Option<Vec<u8>> {
        self.receiver.recv().await
    }
}

pub struct SpeechService {
    model_repo: String,
    voice: String,
    model_dir: Option<std::path::PathBuf>,
    command: Vec<OsString>,
    gate: Arc<AsyncMutex<()>>,
    state: Arc<Mutex<State>>,
}

impl SpeechService {
    /// `command` starts the worker, for example `[<sidecar python>, "-m", "nexus_sidecar.voice.tts"]`.
    pub fn new(command: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        Self {
            model_repo: DEFAULT_REPO.into(),
            voice: voices::DEFAULT_VOICE.into(),
            model_dir: None,
            command: command.into_iter().map(Into::into).collect(),
            gate: Arc::default(),
            state: Arc::default(),
        }
    }

    pub fn with_defaults(mut self, model_repo: impl Into<String>, voice: impl Into<String>) -> Self {
        self.model_repo = model_repo.into();
        self.voice = voice.into();
        self
    }

    pub fn with_model_dir(mut self, model_dir: impl Into<std::path::PathBuf>) -> Self {
        self.model_dir = Some(model_dir.into());
        self
    }

    pub fn busy(&self) -> bool {
        lock(&self.state).busy
    }

    pub fn loaded(&self) -> bool {
        lock(&self.state).worker.is_some()
    }

    fn start(&self, repo: &str) -> Result<(Child, ChildStdin, ChildStdout), SpeechError> {
        let (program, args) =
            self.command.split_first().ok_or_else(|| SpeechError::new("speech_dependency_missing"))?;
        let mut command = Command::new(program);
        command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        command
            .env("HF_HUB_OFFLINE", "1")
            .env("HF_HUB_DISABLE_TELEMETRY", "1")
            .env("NEXUS_SIDECAR_PARENT_PID", std::process::id().to_string())
            .env("NEXUS_TTS_REPO", repo);
        match self.model_dir.clone().or_else(|| hf_cache::snapshot(repo, "main")) {
            Some(dir) => command.env("NEXUS_TTS_MODEL_DIR", dir),
            None => command.env_remove("NEXUS_TTS_MODEL_DIR"),
        };
        // A missing interpreter means the voice extra was never installed.
        let mut child = command.spawn().map_err(|_| SpeechError::new("speech_dependency_missing"))?;
        let stdin = child.stdin.take().ok_or_else(|| SpeechError::new("speech_unavailable"))?;
        let stdout = child.stdout.take().ok_or_else(|| SpeechError::new("speech_unavailable"))?;
        Ok((child, stdin, stdout))
    }

    /// The running worker for `repo`, starting or replacing it as needed. Called with the gate held.
    fn worker(&self, repo: &str) -> Result<Pipes, SpeechError> {
        let mut state = lock(&self.state);
        state.cancel_idle();
        if state.worker.as_mut().is_some_and(|w| w.repo != repo || !matches!(w.child.try_wait(), Ok(None))) {
            state.unload();
        }
        if state.worker.is_none() {
            let (child, stdin, stdout) = self.start(repo)?;
            state.next_id += 1;
            let pipes = Pipes {
                stdin: Arc::new(AsyncMutex::new(stdin)),
                stdout: Arc::new(AsyncMutex::new(BufReader::new(stdout))),
                id: state.next_id,
            };
            state.worker = Some(Worker { child, pipes, repo: repo.into() });
        }
        state.worker.as_ref().map(|w| w.pipes.clone()).ok_or_else(|| SpeechError::new("speech_unavailable"))
    }

    pub fn unload(&self) {
        lock(&self.state).unload();
    }

    /// Keep the worker and model loaded while a wake listener holds a lease.
    pub fn set_wake_hold(&self, held: bool) {
        let mut state = lock(&self.state);
        if held {
            state.wake_held = true;
            state.cancel_idle();
        } else if state.wake_held {
            state.wake_held = false;
            if !state.busy && !state.warming {
                schedule_idle(&self.state, &mut state);
            }
        }
    }

    /// Ask the worker to stop the current synthesis. Returns false when nothing is playing.
    pub async fn stop(&self) -> bool {
        let pipes = {
            let state = lock(&self.state);
            if !state.busy {
                return false;
            }
            state.worker.as_ref().map(|w| w.pipes.clone())
        };
        let Some(pipes) = pipes else { return false };
        // A dead worker is reported by the reading side.
        let _ = send(&pipes, "stop").await;
        true
    }

    /// Start the worker and load the model with a discarded tiny synth.
    pub async fn warm(&self, repo: Option<&str>, voice: Option<&str>) -> Result<(), SpeechError> {
        {
            let mut state = lock(&self.state);
            state.cancel_idle();
            if state.busy || state.warming {
                return Ok(());
            }
            state.warming = true;
        }
        struct Warming<'a>(&'a Arc<Mutex<State>>, bool);
        impl Drop for Warming<'_> {
            fn drop(&mut self) {
                let mut state = lock(self.0);
                state.warming = false;
                if !self.1 {
                    state.unload();
                } else if !state.busy {
                    schedule_idle(self.0, &mut state);
                }
            }
        }
        let mut warming = Warming(&self.state, false);
        let _gate = self.gate.lock().await;
        let pipes = self.worker(repo.unwrap_or(&self.model_repo))?;
        send(&pipes, &request(".", voice.unwrap_or(&self.voice))).await?;
        while read_frame(&pipes).await?.is_some() {}
        warming.1 = true;
        Ok(())
    }

    /// Returns a streaming WAV. The first frame is read before returning, so failures are reported early.
    pub async fn speak(
        &self,
        text: &str,
        repo: Option<&str>,
        voice: Option<&str>,
    ) -> Result<SpeechFrames, SpeechError> {
        if lock(&self.state).busy {
            return Err(SpeechError::new("speech_busy"));
        }
        let gate = Arc::clone(&self.gate).lock_owned().await;
        {
            let mut state = lock(&self.state);
            if state.busy {
                return Err(SpeechError::new("speech_busy"));
            }
            state.busy = true;
        }
        let mut guard = Request { state: Arc::clone(&self.state), clean: false, _gate: gate };
        let pipes = self.worker(repo.unwrap_or(&self.model_repo))?;
        send(&pipes, &request(text, voice.unwrap_or(&self.voice))).await?;
        let first = read_frame(&pipes).await?;
        let (tx, receiver) = mpsc::channel(8);
        let Some((rate, payload)) = first else {
            guard.clean = true;
            return Ok(SpeechFrames { receiver });
        };
        tokio::spawn(async move {
            let mut open = tx.send(wav_header(rate)).await.is_ok() && tx.send(payload).await.is_ok();
            // Owned by the task: the request stays busy until the last frame is read.
            let mut guard = guard;
            let mut stopped = false;
            loop {
                if !open && !stopped {
                    stopped = true;
                    let _ = send(&pipes, "stop").await;
                }
                // Keep reading after a disconnect, so the next request does not see this one's frames.
                match read_frame(&pipes).await {
                    Ok(Some((_, bytes))) => open = open && tx.send(bytes).await.is_ok(),
                    Ok(None) => break,
                    Err(error) => {
                        tracing::debug!(code = %error.code, "speech worker failed while streaming");
                        return;
                    }
                }
            }
            // Only the worker this request used may be kept.
            let current = lock(&guard.state).worker.as_ref().is_some_and(|w| w.pipes.id == pipes.id);
            guard.clean = current;
        });
        Ok(SpeechFrames { receiver })
    }
}

fn request(text: &str, voice: &str) -> String {
    nx_base::json::py_dumps(&json!({"text": text, "voice": voice}), &nx_base::json::PyOptions::default().unicode())
}

async fn send(pipes: &Pipes, line: &str) -> Result<(), SpeechError> {
    let mut stdin = pipes.stdin.lock().await;
    stdin.write_all(format!("{line}\n").as_bytes()).await.map_err(unavailable)?;
    stdin.flush().await.map_err(unavailable)
}

async fn read_frame(pipes: &Pipes) -> Result<Option<(u32, Vec<u8>)>, SpeechError> {
    let mut stdout = pipes.stdout.lock().await;
    let mut line = Vec::new();
    let read = (&mut *stdout).take(HEADER_LIMIT).read_until(b'\n', &mut line).await.map_err(unavailable)?;
    if read == 0 {
        return Err(SpeechError::new("speech_unavailable"));
    }
    let head: Value = serde_json::from_slice(&line).map_err(unavailable)?;
    if let Some(code) = head.get("error").and_then(Value::as_str) {
        return Err(SpeechError::new(code));
    }
    if head.get("done").and_then(Value::as_bool) == Some(true) {
        return Ok(None);
    }
    let rate = head.get("rate").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
    let length = head
        .get("bytes")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n <= MAX_AUDIO_SECONDS * 48_000 * 2);
    let (Some(rate), Some(length)) = (rate, length) else {
        return Err(SpeechError::new("speech_unavailable"));
    };
    let mut bytes = vec![0; length];
    stdout.read_exact(&mut bytes).await.map_err(unavailable)?;
    Ok(Some((rate, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(script: &str) -> SpeechService {
        SpeechService::new(["/bin/sh", "-c", script])
    }

    #[test]
    fn final_answer_rejects_a_tool_call() {
        struct Store;
        impl AnswerStore for Store {
            type Error = ();
            fn turns_for_session(&self, _: &str) -> Result<Vec<Turn>, ()> {
                Ok(vec![Turn { status: "completed".into(), start_seq: None }])
            }
            fn messages_after_seq(&self, _: &str, _: i64) -> Result<Vec<AnswerMessage>, ()> {
                let parts = vec![AnswerPart::Text("hi".into()), AnswerPart::ToolCall];
                Ok(vec![AnswerMessage { role: "assistant".into(), parts }])
            }
        }
        assert_eq!(final_answer(&Store, "s").map_err(|e| e.code), Err("speech_no_answer".to_owned()));
    }

    #[tokio::test]
    async fn streams_a_wav_and_reports_worker_errors() {
        let service = fake(r#"read line; printf '{"rate":24000,"bytes":4}\nabcd{"done":true}\n'; read line"#);
        let mut frames = service.speak("hi", None, None).await.expect("speech");
        assert_eq!(frames.next().await, Some(wav_header(24_000)));
        assert_eq!(frames.next().await, Some(b"abcd".to_vec()));
        assert_eq!(frames.next().await, None);

        let service = fake(r#"read line; printf '{"error":"speech_model_not_cached"}\n'"#);
        let error = service.speak("hi", None, None).await.map(|_| ()).map_err(|e| e.code);
        assert_eq!(error, Err("speech_model_not_cached".to_owned()));
        assert!(!service.busy() && !service.loaded());
    }

    #[tokio::test]
    async fn stop_reaches_a_worker_that_is_being_read_and_a_second_speak_is_busy() {
        let service =
            fake(r#"read line; printf '{"rate":8000,"bytes":2}\nab'; read line; printf '{"done":true}\n'; read line"#);
        let mut frames = service.speak("hi", None, None).await.expect("speech");
        let second = service.speak("again", None, None).await.map(|_| ()).map_err(|e| e.code);
        assert_eq!(second, Err("speech_busy".to_owned()));
        assert!(service.stop().await);
        while frames.next().await.is_some() {}
        assert!(!service.stop().await || !service.busy());
    }

    #[tokio::test]
    async fn a_missing_worker_answers_with_the_dependency_missing_error() {
        let service = SpeechService::new(["/nonexistent/voice-python", "-m", "nexus_sidecar.voice.tts"]);
        let error = service.speak("hi", None, None).await.map(|_| ()).map_err(|error| error.code);
        assert_eq!(error, Err("speech_dependency_missing".to_owned()));
        assert!(!service.busy());
        assert!(!service.loaded());
    }
}
