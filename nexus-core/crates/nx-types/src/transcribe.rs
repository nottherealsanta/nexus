//! What the recorder needs from speech-to-text: the recorder lane of Python's `VoiceManager`.

use async_trait::async_trait;
use futures::future::BoxFuture;

/// Reads one bounded PCM16 WAV window. Invoked only when the worker is ready for this job, so queued
/// finals stay on disk instead of materialised audio. It may be dropped without being called.
pub type WindowLoader = Box<dyn FnOnce() -> BoxFuture<'static, Result<Vec<u8>, BoxError>> + Send>;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Preview,
    Final,
}

/// A recorder window transcription tagged with its scheduling generation.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowResult {
    pub text: String,
    pub duration_s: f64,
    pub elapsed_s: f64,
    pub generation: u64,
    pub kind: WindowKind,
}

#[derive(Debug)]
pub enum TranscribeError {
    /// A typed voice failure (`voice_failed`, `voice_timeout`, `recorder_backlog_full`, ...).
    Voice { code: String, message: String },
    /// The loader failed; its error is passed through.
    Load(BoxError),
    /// Anything else.
    Other(String),
}

impl TranscribeError {
    pub fn voice(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Voice { code: code.into(), message: message.into() }
    }
}

impl std::fmt::Display for TranscribeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Voice { message, .. } | Self::Other(message) => f.write_str(message),
            Self::Load(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for TranscribeError {}

#[async_trait]
pub trait WindowTranscriber: Send + Sync {
    /// Non-loading, offline probe: `None` when a window can be attempted, else a stable voice code
    /// (`voice_unavailable`, `voice_model_unsupported`, `voice_dependency_missing`,
    /// `voice_model_not_cached`, `voice_model_invalid`).
    async fn readiness(&self) -> Option<String>;

    /// The model download's `state`, when one is known.
    fn download_state(&self) -> Option<String>;

    fn downloading(&self) -> bool;

    /// Finals admitted (active and waiting), and the most that may be.
    fn recorder_final_backlog(&self) -> usize;
    fn max_recorder_finals(&self) -> usize;

    /// Transcribe one window. A preview replaces an older preview that has not started
    /// (`voice_superseded`); finals beyond the bound fail with `recorder_backlog_full`. Dropping the
    /// future cancels the job.
    async fn transcribe_window(
        &self,
        loader: WindowLoader,
        kind: WindowKind,
        generation: u64,
    ) -> Result<WindowResult, TranscribeError>;
}
