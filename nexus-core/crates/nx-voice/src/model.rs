//! Shared voice lifecycle and transcription values.

/// Stable lifecycle states used by the voice status API.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VoiceStateName {
    Disabled,
    Unsupported,
    #[default]
    Absent,
    Downloading,
    Loading,
    Ready,
    Error,
}

impl VoiceStateName {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Unsupported => "unsupported",
            Self::Absent => "absent",
            Self::Downloading => "downloading",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Error => "error",
        }
    }
}

/// Immutable view of model lifecycle and download progress.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceState {
    pub state: VoiceStateName,
    pub progress: f64,
    pub cached: bool,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub device: String,
    pub revision: String,
    pub message: String,
    /// UTC timestamp in the same RFC3339 representation as the Python API.
    /// Python's `datetime.min` default is preserved verbatim.
    pub since: String,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            state: VoiceStateName::Absent,
            progress: 0.0,
            cached: false,
            bytes_done: 0,
            bytes_total: 0,
            device: String::new(),
            revision: String::new(),
            message: String::new(),
            since: "0001-01-01T00:00:00+00:00".to_owned(),
        }
    }
}

/// Result of a successful speech-to-text request.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscribeResult {
    pub text: String,
    pub duration_s: f64,
    pub elapsed_s: f64,
    pub language: String,
}

/// Safe, typed voice failure suitable for crossing the host boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VoiceError {
    pub code: String,
    pub message: String,
}

impl VoiceError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

impl std::fmt::Display for VoiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for VoiceError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_defaults_match_python_metadata() {
        let state = VoiceState::default();
        assert_eq!(state.state.as_str(), "absent");
        assert_eq!(state.since, "0001-01-01T00:00:00+00:00");
        assert_eq!(VoiceStateName::Ready.as_str(), "ready");
    }
}
