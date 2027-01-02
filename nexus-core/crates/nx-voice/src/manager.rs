//! Lazy STT model lifecycle, consented cache download and fair serialized inference.
//!
//! The selected engine (Cohere MLX or Photon) runs in one dedicated child process. The worker is loaded on the
//! first transcription only and closed after an idle hour.
//!
//! One scheduler admits every caller to the same worker. Interactive dictation and HTTP requests keep their
//! fail-fast busy semantics and priority; recorder work is admitted without counting against their pending limit,
//! with a replaceable preview slot and final windows that are only materialised when the worker reaches them.
//! Recorder finals have a bounded admitted backlog and reject new work with a retryable `recorder_backlog_full`.
//!
//! Dropping a caller's future cancels its job; an active engine is then dropped, which kills the worker.

use std::{
    collections::VecDeque,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures::future::BoxFuture;
use nx_types::{TranscribeError, WindowKind, WindowLoader, WindowResult, WindowTranscriber};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{sync::Notify, task::AbortHandle, task::JoinHandle};

use crate::{
    audio,
    engine::WorkerEngine,
    model::{TranscribeResult, VoiceError},
    store::{self, ModelPaths, ModelStore},
};

pub const IDLE_UNLOAD: Duration = Duration::from_secs(3600);
/// One active call plus two normal requests waiting for the worker.
pub const MAX_PENDING: usize = 3;
/// One replaceable preview per final, so finals cannot starve.
const PREVIEW_FINALS_PER_TURN: usize = 1;
pub const MAX_RECORDER_FINALS: usize = 8;
pub const RECORDER_BACKLOG_FULL: &str = "recorder_backlog_full";
/// Bounds recorder-only inference; interactive calls are untouched.
pub const RECORDER_EXECUTE_TIMEOUT: Duration = Duration::from_secs(60);
pub const VOICE_TIMEOUT: &str = "voice_timeout";
const DICTATION_CACHE: usize = 256;

#[async_trait]
pub trait Engine: Send + Sync {
    async fn load(&self) -> Result<(), VoiceError>;
    async fn transcribe(&self, wav: &[u8]) -> Result<String, VoiceError>;
    async fn close(&self);
}

#[async_trait]
impl Engine for WorkerEngine {
    async fn load(&self) -> Result<(), VoiceError> {
        WorkerEngine::load(self).await
    }
    async fn transcribe(&self, wav: &[u8]) -> Result<String, VoiceError> {
        WorkerEngine::transcribe(self, wav).await
    }
    async fn close(&self) {
        WorkerEngine::close(self).await;
    }
}

/// Whether the runtime packages for `repo` are installed. Blocking.
pub type Available = dyn Fn(&str) -> bool + Send + Sync;
pub type MakeEngine = dyn Fn(&str, ModelPaths) -> Arc<dyn Engine> + Send + Sync;
/// Starts the download for a repository. Returns the error text on failure.
pub type Download = dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync;
/// Recent dictation windows: (model, audio hash) and transcript.
type DictationCache = VecDeque<((String, Vec<u8>), String)>;

/// What the host supplies.
#[derive(Clone)]
pub struct Host {
    /// The configured STT model.
    pub repo: Arc<dyn Fn() -> String + Send + Sync>,
    /// Whether the runtime packages for a model are installed. Blocking.
    pub available: Arc<Available>,
    pub engine: Arc<MakeEngine>,
    pub download: Arc<Download>,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub idle_unload: Duration,
    pub max_recorder_finals: usize,
    pub recorder_timeout: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle_unload: IDLE_UNLOAD,
            max_recorder_finals: MAX_RECORDER_FINALS,
            recorder_timeout: Some(RECORDER_EXECUTE_TIMEOUT),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Interactive,
    InteractivePreview,
    RecorderPreview,
    RecorderFinal,
}

struct State {
    waiters: Vec<(u64, Kind)>,
    active: Option<(u64, Kind)>,
    sequence: u64,
    finals_since_preview: usize,
    pending: usize,
    idle: Option<AbortHandle>,
    download_state: &'static str,
    download_error: Option<String>,
    download_bytes: u64,
    download: Option<JoinHandle<()>>,
    last_error: Option<String>,
    closed: bool,
}

struct Inner {
    host: Host,
    limits: Limits,
    store: Arc<ModelStore>,
    state: Mutex<State>,
    changed: Notify,
    // Held for the whole of one inference. The engine is taken out while in use.
    engine: tokio::sync::Mutex<Option<Arc<dyn Engine>>>,
    loaded: AtomicBool,
    dictation: Mutex<DictationCache>,
}

#[derive(Clone)]
pub struct VoiceManager {
    inner: Arc<Inner>,
}

fn failure(code: &str, message: &str) -> VoiceError {
    VoiceError::new(code, message)
}

#[cfg(test)]
pub(crate) async fn test_manager_with_engine(engine: Arc<dyn Engine>) -> VoiceManager {
    let factory = Arc::clone(&engine);
    let host = Host {
        repo: Arc::new(|| store::MODEL_ID.to_owned()),
        available: Arc::new(|_| false),
        engine: Arc::new(move |_, _| Arc::clone(&factory)),
        download: Arc::new(|_| Box::pin(async { Ok(()) })),
    };
    let manager = VoiceManager::new(host, ModelStore::new(None), Limits::default());
    *manager.inner.engine.lock().await = Some(engine);
    manager.inner.loaded.store(true, Ordering::SeqCst);
    manager
}

fn closed() -> VoiceError {
    failure("voice_unavailable", "Voice input is unavailable")
}

fn parse(data: &[u8]) -> Result<audio::PcmInfo, VoiceError> {
    audio::parse_wav(data, audio::DEFAULT_MAX_SECONDS).map_err(|e| failure(e.code, e.message))
}

/// A short error text with file paths removed.
fn describe(error: &str) -> String {
    static PATH: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#"(?:[A-Za-z]:\\|~?/)[^\s'",;)]*"#).ok());
    let text = match PATH.as_ref() {
        Some(path) => path.replace_all(error, "[path]").into_owned(),
        None => "voice error".into(),
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= 160 { text } else { text.chars().take(159).chain(['…']).collect() }
}

/// Removes a job from the scheduler however its future ends.
struct Ticket<'a> {
    inner: &'a Arc<Inner>,
    id: u64,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        let mut state = self.inner.state();
        state.waiters.retain(|(id, _)| *id != self.id);
        if let Some((id, kind)) = state.active
            && id == self.id
        {
            state.active = None;
            if kind == Kind::RecorderFinal {
                state.finals_since_preview += 1;
            }
        }
        Inner::schedule_unload(self.inner, &mut state);
        drop(state);
        self.inner.changed.notify_waiters();
    }
}

/// Counts an interactive caller against `MAX_PENDING`.
struct Pending<'a>(&'a Arc<Inner>);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.pending = state.pending.saturating_sub(1);
        Inner::schedule_unload(self.0, &mut state);
    }
}

enum Audio {
    None,
    Bytes(Vec<u8>),
    Loader(WindowLoader),
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn select(state: &State) -> Option<u64> {
        let first = |wanted: &[Kind]| state.waiters.iter().find(|(_, k)| wanted.contains(k)).map(|(id, _)| *id);
        if let Some(id) = first(&[Kind::Interactive, Kind::InteractivePreview]) {
            return Some(id);
        }
        let preview = first(&[Kind::RecorderPreview]);
        let last = first(&[Kind::RecorderFinal]);
        if preview.is_some() && (last.is_none() || state.finals_since_preview >= PREVIEW_FINALS_PER_TURN) {
            return preview;
        }
        last.or(preview)
    }

    fn cancel_idle(state: &mut State) {
        if let Some(idle) = state.idle.take() {
            idle.abort();
        }
    }

    fn schedule_unload(inner: &Arc<Inner>, state: &mut State) {
        let busy = state.pending > 0 || state.active.is_some() || !state.waiters.is_empty();
        if busy || state.closed || !inner.loaded.load(Ordering::SeqCst) {
            return;
        }
        Self::cancel_idle(state);
        if inner.limits.idle_unload.is_zero() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(inner);
        let delay = inner.limits.idle_unload;
        let task = runtime.spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(inner) = weak.upgrade() else { return };
            let mut engine = inner.engine.lock().await;
            let idle = {
                let state = inner.state();
                state.pending == 0 && state.active.is_none() && state.waiters.is_empty()
            };
            if idle {
                inner.close_engine(&mut engine).await;
            }
        });
        state.idle = Some(task.abort_handle());
    }

    async fn close_engine(&self, slot: &mut Option<Arc<dyn Engine>>) {
        self.loaded.store(false, Ordering::SeqCst);
        if let Some(engine) = slot.take() {
            engine.close().await;
        }
    }

    fn remember_error(&self, error: Option<String>) {
        self.state().last_error = error;
    }

    async fn verified_paths(&self, repo: &str) -> Result<ModelPaths, VoiceError> {
        let (store, repo) = (Arc::clone(&self.store), repo.to_owned());
        tokio::task::spawn_blocking(move || store.verified_paths(Some(&repo)))
            .await
            .map_err(|_| failure("voice_model_invalid", "The cached STT model failed verification"))?
    }

    async fn available(&self, repo: &str) -> bool {
        let (available, repo) = (Arc::clone(&self.host.available), repo.to_owned());
        tokio::task::spawn_blocking(move || available(&repo)).await.unwrap_or(false)
    }

    fn cached(&self, repo: &str) -> bool {
        store::repos()
            .iter()
            .find(|r| r.repo == repo)
            .is_some_and(|r| crate::hf_cache::find(&r.repo, &r.revision, &r.files).is_some())
    }

    async fn load_engine(&self, repo: &str) -> Result<Arc<dyn Engine>, VoiceError> {
        if !self.available(repo).await {
            return Err(failure("voice_dependency_missing", "STT needs the voice extra: nexus voice init"));
        }
        let not_cached = || failure("voice_model_not_cached", "The STT model is not downloaded");
        let paths = match self.verified_paths(repo).await {
            Ok(paths) => paths,
            Err(_) if !self.cached(repo) => return Err(not_cached()),
            Err(error) => {
                self.remember_error(Some(describe(&error.message)));
                return Err(failure("voice_model_invalid", "The cached STT model failed verification"));
            }
        };
        let engine = (self.host.engine)(repo, paths);
        if let Err(error) = engine.load().await {
            engine.close().await;
            return Err(match error.code.as_str() {
                "dependency_missing" | "voice_dependency_missing" => {
                    let detail = describe(&error.message);
                    self.remember_error(Some(detail.clone()));
                    failure("voice_dependency_missing", &format!("STT runtime failed: {detail}. Run: nexus voice init"))
                }
                "model_not_cached" | "voice_model_not_cached" => not_cached(),
                _ => {
                    self.remember_error(Some(describe(&error.message)));
                    failure("voice_load_failed", "The STT model could not be loaded")
                }
            });
        }
        self.remember_error(None);
        Ok(engine)
    }

    async fn dictation(&self, engine: &dyn Engine, repo: &str, wav: &[u8], pcm: &[u8]) -> Result<String, VoiceError> {
        let short = pcm.len() <= 60 * audio::SAMPLE_RATE as usize * 2;
        let windows = audio::dictation_windows(pcm).map_err(|m| failure("voice_bad_audio", m))?;
        let mut texts = Vec::new();
        for window in windows {
            let key = (repo.to_owned(), Sha256::digest(&window).to_vec());
            let known = {
                let mut cache = self.dictation.lock().unwrap_or_else(PoisonError::into_inner);
                cache.iter().position(|(k, _)| *k == key).and_then(|i| cache.remove(i)).map(|entry| {
                    let text = entry.1.clone();
                    cache.push_back(entry);
                    text
                })
            };
            let text = match known {
                Some(text) => text,
                None => {
                    let owned;
                    let audio = if short {
                        wav
                    } else {
                        owned = audio::pcm_wav(&window).map_err(|m| failure("voice_bad_audio", m))?;
                        &owned
                    };
                    let text = engine.transcribe(audio).await?;
                    let mut cache = self.dictation.lock().unwrap_or_else(PoisonError::into_inner);
                    cache.push_back((key, text.clone()));
                    if cache.len() > DICTATION_CACHE {
                        cache.pop_front();
                    }
                    text
                }
            };
            let text = text.trim();
            if !text.is_empty() {
                texts.push(text.to_owned());
            }
        }
        Ok(texts.join(" "))
    }

    async fn execute(&self, kind: Kind, source: Audio) -> Result<(Option<String>, f64), TranscribeError> {
        let typed = |e: VoiceError| TranscribeError::voice(e.code, e.message);
        let wav = match source {
            Audio::None => None,
            Audio::Bytes(bytes) => Some(bytes),
            Audio::Loader(load) => Some(load().await.map_err(TranscribeError::Load)?),
        };
        let info = wav.as_deref().map(parse).transpose().map_err(typed)?;
        let mut slot = self.engine.lock().await;
        {
            let mut state = self.state();
            if state.closed {
                return Err(typed(closed()));
            }
            Self::cancel_idle(&mut state);
        }
        let repo = (self.host.repo)();
        if let Some(reason) = store::unsupported_reason(&repo, None, None) {
            return Err(TranscribeError::voice("voice_model_unsupported", reason));
        }
        // Taken out while in use, so a cancelled request drops (and so kills) the worker.
        let taken = slot.take();
        self.loaded.store(false, Ordering::SeqCst);
        let engine = match taken {
            Some(engine) => engine,
            None => self.load_engine(&repo).await.map_err(typed)?,
        };
        let (Some(wav), Some(info)) = (wav, info) else {
            *slot = Some(engine);
            self.loaded.store(true, Ordering::SeqCst);
            return Ok((None, 0.0));
        };
        let recorder = matches!(kind, Kind::RecorderPreview | Kind::RecorderFinal);
        let result = match self.limits.recorder_timeout.filter(|_| recorder) {
            Some(limit) => match tokio::time::timeout(limit, engine.transcribe(&wav)).await {
                Ok(result) => result,
                Err(_) => {
                    self.remember_error(Some("Recorder transcription timed out".into()));
                    engine.close().await;
                    return Err(TranscribeError::voice(VOICE_TIMEOUT, "Recorder transcription timed out"));
                }
            },
            None if recorder => engine.transcribe(&wav).await,
            None => self.dictation(engine.as_ref(), &repo, &wav, &info.pcm).await,
        };
        match result {
            Ok(text) => {
                self.remember_error(None);
                *slot = Some(engine);
                self.loaded.store(true, Ordering::SeqCst);
                Ok((Some(text), info.duration_s))
            }
            Err(error) => {
                self.remember_error(Some(describe(&error.message)));
                engine.close().await;
                Err(TranscribeError::voice("voice_failed", "Voice transcription failed"))
            }
        }
    }
}

impl VoiceManager {
    pub fn new(host: Host, store: ModelStore, limits: Limits) -> Self {
        let state = State {
            waiters: Vec::new(),
            active: None,
            sequence: 0,
            finals_since_preview: PREVIEW_FINALS_PER_TURN,
            pending: 0,
            idle: None,
            download_state: "absent",
            download_error: None,
            download_bytes: 0,
            download: None,
            last_error: None,
            closed: false,
        };
        let limits = Limits { max_recorder_finals: limits.max_recorder_finals.max(1), ..limits };
        Self {
            inner: Arc::new(Inner {
                host,
                limits,
                store: Arc::new(store),
                state: Mutex::new(state),
                changed: Notify::new(),
                engine: tokio::sync::Mutex::new(None),
                loaded: AtomicBool::new(false),
                dictation: Mutex::default(),
            }),
        }
    }

    pub fn loaded(&self) -> bool {
        self.inner.loaded.load(Ordering::SeqCst)
    }

    fn scheduler_busy(&self) -> bool {
        let state = self.inner.state();
        state.active.is_some() || !state.waiters.is_empty()
    }

    /// The model download status, in the status API's key order.
    pub fn download_status(&self) -> Value {
        let repo = (self.inner.host.repo)();
        let total = store::expected_sizes().get(&repo).copied().unwrap_or(0);
        let state = self.inner.state();
        json!({"state": state.download_state, "bytes_done": state.download_bytes, "bytes_total": total,
               "error": state.download_error})
    }

    pub fn error(&self) -> Option<String> {
        let state = self.inner.state();
        state.download_error.clone().or_else(|| state.last_error.clone())
    }

    /// Admit a job, wait for its turn and run it. Returns the text and the audio's duration.
    async fn submit(&self, kind: Kind, source: Audio) -> Result<(Option<String>, f64), TranscribeError> {
        let inner = &self.inner;
        let id = {
            let mut state = inner.state();
            if state.closed {
                return Err(TranscribeError::voice("voice_unavailable", "Voice input is unavailable"));
            }
            if kind == Kind::RecorderFinal && finals(&state) >= inner.limits.max_recorder_finals {
                return Err(TranscribeError::voice(
                    RECORDER_BACKLOG_FULL,
                    "Recorder final backlog is full; retry after a final completes",
                ));
            }
            if kind == Kind::RecorderPreview {
                // The replaced preview sees it is no longer queued.
                state.waiters.retain(|(_, k)| *k != Kind::RecorderPreview);
            }
            state.sequence += 1;
            let id = state.sequence;
            state.waiters.push((id, kind));
            id
        };
        inner.changed.notify_waiters();
        let _ticket = Ticket { inner, id };
        loop {
            let changed = inner.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = inner.state();
                if !state.waiters.iter().any(|(waiting, _)| *waiting == id) {
                    return Err(TranscribeError::voice(
                        "voice_superseded",
                        "A newer recorder preview replaced this one",
                    ));
                }
                if state.closed {
                    return Err(TranscribeError::voice("voice_unavailable", "Voice input is unavailable"));
                }
                if state.active.is_none() && Inner::select(&state) == Some(id) {
                    state.waiters.retain(|(waiting, _)| *waiting != id);
                    state.active = Some((id, kind));
                    if kind == Kind::RecorderPreview {
                        state.finals_since_preview = 0;
                    }
                    break;
                }
            }
            changed.await;
        }
        inner.execute(kind, source).await
    }

    fn admit(&self) -> Result<Pending<'_>, ()> {
        let mut state = self.inner.state();
        if state.pending >= MAX_PENDING {
            return Err(());
        }
        state.pending += 1;
        Ok(Pending(&self.inner))
    }

    fn downloading_now(&self) -> bool {
        self.inner.state().download_state == "downloading"
    }

    /// Load the cached model before microphone capture begins.
    pub async fn prepare(&self) -> Result<(), VoiceError> {
        if self.inner.state().closed {
            return Err(closed());
        }
        let busy = || failure("voice_busy", "Voice is busy");
        if self.downloading_now() {
            return Err(busy());
        }
        let _pending = self.admit().map_err(|()| busy())?;
        self.submit(Kind::Interactive, Audio::None).await.map(drop).map_err(interactive_error)
    }

    /// Validate and transcribe a WAV; partial previews never wait behind work.
    pub async fn transcribe(&self, wav: Vec<u8>, partial: bool) -> Result<TranscribeResult, VoiceError> {
        parse(&wav)?;
        if self.inner.state().closed {
            return Err(closed());
        }
        if self.downloading_now() {
            return Err(failure("voice_busy", "The voice model is downloading"));
        }
        if partial && self.scheduler_busy() {
            return Err(failure("voice_busy", "Voice inference is already in progress"));
        }
        let _pending = self.admit().map_err(|()| failure("voice_busy", "Voice is busy; try again shortly"))?;
        let started = Instant::now();
        let kind = if partial { Kind::InteractivePreview } else { Kind::Interactive };
        let (text, duration_s) = self.submit(kind, Audio::Bytes(wav)).await.map_err(interactive_error)?;
        Ok(TranscribeResult {
            text: text.unwrap_or_default(),
            duration_s,
            elapsed_s: started.elapsed().as_secs_f64(),
            language: String::new(),
        })
    }

    /// Start the explicit, consented download and return its initial state.
    pub fn start_download(&self, publish: Arc<dyn Fn(Value) + Send + Sync>) -> Result<Value, VoiceError> {
        if self.inner.state().closed {
            return Err(closed());
        }
        let repo = (self.inner.host.repo)();
        if let Some(reason) = store::unsupported_reason(&repo, None, None) {
            return Err(VoiceError::new("voice_model_unsupported", reason));
        }
        let expected = store::expected_sizes().get(&repo).copied().unwrap_or(0);
        {
            let mut state = self.inner.state();
            if state.active.is_some() || !state.waiters.is_empty() || state.download_state == "downloading" {
                return Err(failure("voice_busy", "Voice is busy"));
            }
            state.download_state = "downloading";
            state.download_error = None;
            state.download_bytes = 0;
        }
        let initial = self.download_status();
        publish(event(&initial));
        let manager = self.clone();
        let task = tokio::spawn(async move {
            let size = {
                let inner = Arc::clone(&manager.inner);
                let repo = repo.clone();
                move || {
                    let (inner, repo) = (Arc::clone(&inner), repo.clone());
                    tokio::task::spawn_blocking(move || inner.store.cache_sizes().get(&repo).copied().unwrap_or(0))
                }
            };
            let baseline = size().await.unwrap_or(0);
            let mut work = (manager.inner.host.download)(repo);
            let result = loop {
                tokio::select! {
                    result = &mut work => break result,
                    () = tokio::time::sleep(Duration::from_millis(500)) => {
                        let done = size().await.unwrap_or(0).saturating_sub(baseline).min(expected);
                        let changed = std::mem::replace(&mut manager.inner.state().download_bytes, done) != done;
                        if changed {
                            publish(event(&manager.download_status()));
                        }
                    }
                }
            };
            {
                let mut state = manager.inner.state();
                match result {
                    Ok(()) => {
                        state.download_state = "ready";
                        state.download_bytes = expected;
                        state.last_error = None;
                    }
                    Err(error) => {
                        state.download_state = "error";
                        state.download_error = Some(describe(&error));
                    }
                }
            }
            publish(event(&manager.download_status()));
        });
        self.inner.state().download = Some(task);
        Ok(initial)
    }

    /// Drop the loaded model now (before its files are removed); the manager stays usable.
    pub async fn unload(&self) {
        Inner::cancel_idle(&mut self.inner.state());
        let mut engine = self.inner.engine.lock().await;
        self.inner.close_engine(&mut engine).await;
    }

    pub async fn close(&self) {
        let download = {
            let mut state = self.inner.state();
            state.closed = true;
            Inner::cancel_idle(&mut state);
            state.download.take()
        };
        self.inner.changed.notify_waiters();
        if let Some(download) = download {
            // A failed download is already recorded in the status.
            let _ = download.await;
        }
        let mut engine = self.inner.engine.lock().await;
        self.inner.close_engine(&mut engine).await;
    }
}

fn finals(state: &State) -> usize {
    state.waiters.iter().chain(state.active.iter()).filter(|(_, k)| *k == Kind::RecorderFinal).count()
}

fn event(status: &Value) -> Value {
    let mut event = json!({"model": "stt"});
    if let (Some(event), Some(status)) = (event.as_object_mut(), status.as_object()) {
        event.extend(status.clone());
    }
    event
}

fn interactive_error(error: TranscribeError) -> VoiceError {
    match error {
        TranscribeError::Voice { code, message } => VoiceError::new(code, message),
        other => VoiceError::new("voice_failed", other.to_string()),
    }
}

#[async_trait]
impl WindowTranscriber for VoiceManager {
    async fn readiness(&self) -> Option<String> {
        let repo = (self.inner.host.repo)();
        let code = if self.inner.state().closed {
            "voice_unavailable"
        } else if store::unsupported_reason(&repo, None, None).is_some() {
            "voice_model_unsupported"
        } else if self.loaded() {
            return None;
        } else if !self.inner.available(&repo).await {
            "voice_dependency_missing"
        } else {
            match self.inner.verified_paths(&repo).await {
                Ok(_) => return None,
                Err(_) if !self.inner.cached(&repo) => "voice_model_not_cached",
                Err(_) => "voice_model_invalid",
            }
        };
        Some(code.into())
    }

    fn download_state(&self) -> Option<String> {
        Some(self.inner.state().download_state.into())
    }

    fn downloading(&self) -> bool {
        self.downloading_now()
    }

    fn recorder_final_backlog(&self) -> usize {
        finals(&self.inner.state())
    }

    fn max_recorder_finals(&self) -> usize {
        self.inner.limits.max_recorder_finals
    }

    async fn transcribe_window(
        &self,
        loader: WindowLoader,
        kind: WindowKind,
        generation: u64,
    ) -> Result<WindowResult, TranscribeError> {
        if self.inner.state().closed {
            return Err(TranscribeError::voice("voice_unavailable", "Voice input is unavailable"));
        }
        if self.downloading_now() {
            return Err(TranscribeError::voice("voice_busy", "The voice model is downloading"));
        }
        let job = match kind {
            WindowKind::Preview => Kind::RecorderPreview,
            WindowKind::Final => Kind::RecorderFinal,
        };
        let started = Instant::now();
        let (text, duration_s) = self.submit(job, Audio::Loader(loader)).await?;
        Ok(WindowResult {
            text: text.unwrap_or_default(),
            duration_s,
            elapsed_s: started.elapsed().as_secs_f64(),
            generation,
            kind,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        gate: Arc<tokio::sync::Semaphore>,
        fail: bool,
    }

    #[async_trait]
    impl Engine for Fake {
        async fn load(&self) -> Result<(), VoiceError> {
            Ok(())
        }
        async fn transcribe(&self, _: &[u8]) -> Result<String, VoiceError> {
            self.gate.acquire().await.map_err(|_| closed())?.forget();
            if self.fail { Err(failure("x", "boom at /secret/path")) } else { Ok(" hi ".into()) }
        }
        async fn close(&self) {}
    }

    struct Tracked {
        gate: Arc<tokio::sync::Semaphore>,
        closes: Arc<std::sync::atomic::AtomicUsize>,
        fail: bool,
    }

    #[async_trait]
    impl Engine for Tracked {
        async fn load(&self) -> Result<(), VoiceError> {
            Ok(())
        }
        async fn transcribe(&self, _: &[u8]) -> Result<String, VoiceError> {
            self.gate.acquire().await.map_err(|_| closed())?.forget();
            if self.fail { Err(failure("x", "boom")) } else { Ok("hi".into()) }
        }
        async fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A manager whose runtime is absent, so no model files or workers are needed.
    fn empty_manager(limits: Limits) -> VoiceManager {
        let host = Host {
            repo: Arc::new(|| store::MODEL_ID.to_owned()),
            available: Arc::new(|_| false),
            engine: Arc::new(|_, _| Arc::new(Fake { gate: Arc::new(tokio::sync::Semaphore::new(0)), fail: false })),
            download: Arc::new(|_| Box::pin(async { Ok(()) })),
        };
        VoiceManager::new(host, ModelStore::new(None), limits)
    }

    fn manager() -> VoiceManager {
        empty_manager(Limits::default())
    }

    async fn tracked(
        limits: Limits,
        permits: usize,
        fail: bool,
    ) -> (VoiceManager, Arc<tokio::sync::Semaphore>, Arc<std::sync::atomic::AtomicUsize>) {
        let manager = empty_manager(limits);
        let gate = Arc::new(tokio::sync::Semaphore::new(permits));
        let closes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        *manager.inner.engine.lock().await =
            Some(Arc::new(Tracked { gate: Arc::clone(&gate), closes: Arc::clone(&closes), fail }));
        manager.inner.loaded.store(true, Ordering::SeqCst);
        (manager, gate, closes)
    }

    /// Put an already loaded engine in place.
    async fn loaded(fail: bool, permits: usize) -> (VoiceManager, Arc<tokio::sync::Semaphore>) {
        let manager = manager();
        let gate = Arc::new(tokio::sync::Semaphore::new(permits));
        *manager.inner.engine.lock().await = Some(Arc::new(Fake { gate: Arc::clone(&gate), fail }));
        manager.inner.loaded.store(true, Ordering::SeqCst);
        (manager, gate)
    }

    fn wav() -> Vec<u8> {
        audio::silence(1.0).unwrap_or_default()
    }

    #[tokio::test]
    async fn missing_runtime_and_closed_manager() {
        let manager = manager();
        let error = manager.transcribe(wav(), false).await.map_err(|e| e.code);
        assert_eq!(error.map(drop), Err("voice_dependency_missing".into()));
        assert_eq!(manager.readiness().await.as_deref(), Some("voice_dependency_missing"));
        manager.close().await;
        assert_eq!(manager.prepare().await.map_err(|e| e.code), Err("voice_unavailable".into()));
    }

    #[tokio::test]
    async fn transcribes_and_reports_failures() {
        let (manager, _) = loaded(false, 1).await;
        assert_eq!(manager.transcribe(wav(), false).await.map(|r| r.text), Ok("hi".into()));
        let (manager, _) = loaded(true, 1).await;
        let error = manager.transcribe(wav(), false).await.map_err(|e| e.code);
        assert_eq!(error.map(drop), Err("voice_failed".into()));
        assert_eq!(manager.error().as_deref(), Some("boom at [path]"));
        assert!(!manager.loaded());
    }

    fn window(manager: &VoiceManager, kind: WindowKind) -> JoinHandle<Result<WindowResult, TranscribeError>> {
        let manager = manager.clone();
        tokio::spawn(
            async move { manager.transcribe_window(Box::new(|| Box::pin(async { Ok(wav()) })), kind, 1).await },
        )
    }

    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn previews_are_replaced_and_finals_are_bounded() {
        let (manager, gate) = loaded(false, 0).await;
        let first = window(&manager, WindowKind::Final);
        settle().await;
        let old = window(&manager, WindowKind::Preview);
        settle().await;
        let new = window(&manager, WindowKind::Preview);
        let finals: Vec<_> = (1..MAX_RECORDER_FINALS).map(|_| window(&manager, WindowKind::Final)).collect();
        settle().await;
        assert!(matches!(old.await, Ok(Err(TranscribeError::Voice { code, .. })) if code == "voice_superseded"));
        let extra = window(&manager, WindowKind::Final).await;
        assert!(matches!(extra, Ok(Err(TranscribeError::Voice { code, .. })) if code == RECORDER_BACKLOG_FULL));
        gate.add_permits(100);
        for job in finals.into_iter().chain([first, new]) {
            assert!(matches!(job.await, Ok(Ok(_))));
        }
        assert_eq!(manager.recorder_final_backlog(), 0);
    }

    #[tokio::test]
    async fn cancelling_an_active_job_drops_the_worker() {
        let (manager, _) = loaded(false, 0).await;
        let job = window(&manager, WindowKind::Final);
        settle().await;
        job.abort();
        let _ = job.await;
        assert!(!manager.loaded() && !manager.scheduler_busy());
    }

    #[tokio::test]
    async fn idle_engine_is_unloaded_after_the_configured_delay() {
        let (manager, _gate, closes) =
            tracked(Limits { idle_unload: Duration::from_millis(30), ..Limits::default() }, 1, false).await;
        assert_eq!(manager.transcribe(wav(), false).await.expect("transcribe").text, "hi");
        let deadline = Instant::now() + Duration::from_secs(2);
        while manager.loaded() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!manager.loaded());
        assert_eq!(closes.load(Ordering::SeqCst), 1);
        manager.close().await;
        assert_eq!(closes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn recorder_timeout_bounds_only_recorder_work_and_can_be_disabled() {
        let limits = Limits { recorder_timeout: Some(Duration::from_millis(40)), ..Limits::default() };
        let (manager, _gate, closes) = tracked(limits, 0, false).await;
        let job = window(&manager, WindowKind::Final);
        let result = tokio::time::timeout(Duration::from_secs(1), job).await.expect("bounded").expect("join");
        assert!(matches!(result, Err(TranscribeError::Voice { code, .. }) if code == VOICE_TIMEOUT));
        assert_eq!(closes.load(Ordering::SeqCst), 1);
        assert!(!manager.loaded());
        assert_eq!(manager.error().as_deref(), Some("Recorder transcription timed out"));

        let (manager, gate, _closes) = tracked(limits, 0, false).await;
        let interactive = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.transcribe(wav(), false).await })
        };
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert!(!interactive.is_finished(), "interactive calls are not bounded by the recorder timeout");
        gate.add_permits(1);
        assert_eq!(interactive.await.expect("join").expect("interactive").text, "hi");

        let (manager, gate, _closes) = tracked(Limits { recorder_timeout: None, ..Limits::default() }, 0, false).await;
        let unlimited = window(&manager, WindowKind::Final);
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert!(!unlimited.is_finished(), "a disabled recorder timeout waits for the engine");
        gate.add_permits(1);
        assert!(unlimited.await.expect("join").is_ok());
    }

    #[tokio::test]
    async fn interactive_requests_are_serialized_and_bounded() {
        let (manager, gate) = loaded(false, 0).await;
        let mut jobs = Vec::new();
        for _ in 0..MAX_PENDING {
            let manager = manager.clone();
            jobs.push(tokio::spawn(async move { manager.transcribe(wav(), false).await }));
        }
        settle().await;
        let busy = manager.transcribe(wav(), false).await.map(drop).map_err(|error| error.code);
        assert_eq!(busy, Err("voice_busy".into()));
        let preview = manager.transcribe(wav(), true).await.map(drop).map_err(|error| error.code);
        assert_eq!(preview, Err("voice_busy".into()));
        gate.add_permits(100);
        for job in jobs {
            assert_eq!(job.await.expect("join").expect("transcribe").text, "hi");
        }
        manager.close().await;
    }
}
