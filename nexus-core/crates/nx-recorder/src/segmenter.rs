//! Sample-offset speech segmentation over bounded PCM16 audio.
//!
//! This is an utterance planner, not a transcription-quality speech detector. Its energy VAD has a bounded
//! rolling noise floor: quiet or stationary speech can be missed, and steady noise can look like speech while
//! the floor adapts. Audio outside segments is never discarded. Forced boundaries create explicit overlap
//! context for inference; the overlap is not word alignment.

use std::collections::VecDeque;

use serde_json::{Value, json};

pub const SAMPLE_RATE: u64 = 16_000;
pub const BYTES_PER_SAMPLE: usize = 2;
pub const MIN_INFERENCE_SECONDS: f64 = 0.2;
pub const DEFAULT_FRAME_SECONDS: f64 = 0.02;
pub const DEFAULT_SILENCE_SECONDS: f64 = 0.65;
pub const DEFAULT_WINDOW_SECONDS: f64 = 10.0;
pub const DEFAULT_OVERLAP_SECONDS: f64 = 0.75;
pub const DEFAULT_PREVIEW_CADENCE_SECONDS: f64 = 0.75;
pub const DEFAULT_NOISE_WINDOW_SECONDS: f64 = 1.5;
pub const DEFAULT_CALIBRATION_SECONDS: f64 = 0.2;
pub const DEFAULT_MIN_RMS: f64 = 0.003;
pub const DEFAULT_NOISE_RATIO: f64 = 1.8;
pub const MAX_FEED_BYTES: usize = 64_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmenterError {
    pub code: String,
    pub message: String,
    pub details: Value,
}

impl SegmenterError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into(), details: json!({}) }
    }

    fn with(mut self, key: &str, value: Value) -> Self {
        self.details[key] = value;
        self
    }
}

impl std::fmt::Display for SegmenterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for SegmenterError {}
pub type Result<T> = std::result::Result<T, SegmenterError>;

/// Convert seconds to an integer number of 16 kHz samples (at least one), ties-to-even like Python `round`.
pub fn samples_for(seconds: f64) -> Result<u64> {
    if !seconds.is_finite() {
        return Err(SegmenterError::new("bad_seconds", "seconds must be a finite number"));
    }
    let samples = (seconds * SAMPLE_RATE as f64).round_ties_even();
    if !samples.is_finite() || samples > u64::MAX as f64 || samples < i64::MIN as f64 {
        return Err(SegmenterError::new("bad_seconds", "seconds is outside the sample range"));
    }
    Ok((samples as i64).max(1) as u64)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SegmenterConfig {
    pub frame_s: f64,
    pub silence_s: f64,
    pub window_s: f64,
    pub overlap_s: f64,
    pub preview_cadence_s: f64,
    pub noise_window_s: f64,
    pub calibration_s: f64,
    pub min_rms: f64,
    pub noise_ratio: f64,
}
impl Default for SegmenterConfig {
    fn default() -> Self {
        Self {
            frame_s: DEFAULT_FRAME_SECONDS,
            silence_s: DEFAULT_SILENCE_SECONDS,
            window_s: DEFAULT_WINDOW_SECONDS,
            overlap_s: DEFAULT_OVERLAP_SECONDS,
            preview_cadence_s: DEFAULT_PREVIEW_CADENCE_SECONDS,
            noise_window_s: DEFAULT_NOISE_WINDOW_SECONDS,
            calibration_s: DEFAULT_CALIBRATION_SECONDS,
            min_rms: DEFAULT_MIN_RMS,
            noise_ratio: DEFAULT_NOISE_RATIO,
        }
    }
}
impl SegmenterConfig {
    pub fn validate(&self) -> std::result::Result<(), String> {
        for (name, value) in [
            ("frame_s", self.frame_s),
            ("silence_s", self.silence_s),
            ("window_s", self.window_s),
            ("overlap_s", self.overlap_s),
            ("preview_cadence_s", self.preview_cadence_s),
            ("noise_window_s", self.noise_window_s),
            ("calibration_s", self.calibration_s),
            ("min_rms", self.min_rms),
            ("noise_ratio", self.noise_ratio),
        ] {
            if !value.is_finite() {
                return Err(format!("{name} must be a finite number"));
            }
        }
        if !(0.005..=0.1).contains(&self.frame_s) {
            return Err("frame_s must be between 0.005 and 0.1 seconds".into());
        }
        if !(0.1..=5.0).contains(&self.silence_s) {
            return Err("silence_s must be between 0.1 and 5 seconds".into());
        }
        if !(MIN_INFERENCE_SECONDS..=110.0).contains(&self.window_s) {
            return Err("window_s must be between 0.2 and 110 seconds".into());
        }
        if !(0.0..self.window_s).contains(&self.overlap_s) && self.overlap_s != 0.0 {
            return Err("overlap_s must be at least 0 and less than window_s".into());
        }
        if !(0.05..=self.window_s).contains(&self.preview_cadence_s) {
            return Err("preview_cadence_s must be between 0.05 and window_s seconds".into());
        }
        if !(0.2..=10.0).contains(&self.noise_window_s) {
            return Err("noise_window_s must be between 0.2 and 10 seconds".into());
        }
        if !(0.0..=self.noise_window_s).contains(&self.calibration_s) {
            return Err("calibration_s must be between 0 and noise_window_s seconds".into());
        }
        if !(0.0..1.0).contains(&self.min_rms) {
            return Err("min_rms must be between 0 and 1".into());
        }
        if !(0.0 < self.noise_ratio && self.noise_ratio <= 10.0) {
            return Err("noise_ratio must be between 0 and 10".into());
        }
        Ok(())
    }
    fn samples(&self, value: f64) -> u64 {
        samples_for(value).unwrap_or(1)
    }
    pub fn frame_samples(&self) -> u64 {
        self.samples(self.frame_s)
    }
    pub fn silence_samples(&self) -> u64 {
        self.samples(self.silence_s)
    }
    pub fn window_samples(&self) -> u64 {
        self.samples(self.window_s)
    }
    pub fn overlap_samples(&self) -> u64 {
        (self.overlap_s * SAMPLE_RATE as f64).round_ties_even().max(0.0) as u64
    }
    pub fn preview_cadence_samples(&self) -> u64 {
        self.samples(self.preview_cadence_s)
    }
    pub fn noise_window_frames(&self) -> usize {
        ((self.noise_window_s / self.frame_s).round_ties_even() as usize).max(1)
    }
    pub fn calibration_frames(&self) -> usize {
        (self.calibration_s / self.frame_s).round_ties_even().max(0.0) as usize
    }
    pub fn min_inference_samples(&self) -> u64 {
        samples_for(MIN_INFERENCE_SECONDS).unwrap_or(3_200)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub segment_id: u64,
    pub generation: u64,
    pub start: u64,
    pub end: u64,
    pub window_start: u64,
    pub window_end: u64,
    pub close_reason: String,
}
impl Segment {
    pub fn samples(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
    pub fn too_short(&self) -> bool {
        self.samples() < 3_200
    }
    pub fn inference_bounds(&self, minimum_samples: Option<u64>) -> (u64, u64) {
        let minimum = minimum_samples.unwrap_or(3_200);
        (self.window_start, self.window_end.max(self.window_start.saturating_add(minimum)))
    }
    pub fn document(&self) -> Value {
        json!({"segment_id":self.segment_id,"generation":self.generation,"start":self.start,
        "end":self.end,"window_start":self.window_start,"window_end":self.window_end,"close_reason":self.close_reason,"too_short":self.too_short()})
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewWindow {
    pub segment_id: u64,
    pub generation: u64,
    pub start: u64,
    pub end: u64,
    pub window_start: u64,
    pub window_end: u64,
}
impl PreviewWindow {
    pub fn samples(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
    pub fn document(&self) -> Value {
        json!({"segment_id":self.segment_id,"generation":self.generation,"start":self.start,"end":self.end,"window_start":self.window_start,"window_end":self.window_end})
    }
}

pub fn frame_rms(frame: &[u8]) -> std::result::Result<f64, String> {
    if !frame.len().is_multiple_of(2) {
        return Err("PCM16 frame must contain whole samples".into());
    }
    if frame.is_empty() {
        return Ok(0.0);
    }
    let mut squares = 0.0;
    for pair in frame.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes(*pair) as f64;
        squares += sample * sample;
    }
    Ok((squares / (frame.len() / 2) as f64).sqrt() / 32768.0)
}

#[derive(Debug)]
pub struct EnergyVad {
    config: SegmenterConfig,
    recent: VecDeque<f64>,
    seen_frames: usize,
    floor: f64,
}
impl EnergyVad {
    pub fn new(config: SegmenterConfig) -> Self {
        Self { recent: VecDeque::with_capacity(config.noise_window_frames()), config, seen_frames: 0, floor: 0.0 }
    }
    pub fn noise_floor(&self) -> f64 {
        self.floor
    }
    pub fn calibrated(&self) -> bool {
        self.seen_frames > self.config.calibration_frames()
    }
    pub fn seen_frames(&self) -> usize {
        self.seen_frames
    }
    pub fn observe(&mut self, rms: f64) {
        self.recent.push_back(rms);
        if self.recent.len() > self.config.noise_window_frames() {
            self.recent.pop_front();
        }
        self.seen_frames += 1;
        let mut ordered: Vec<_> = self.recent.iter().copied().collect();
        ordered.sort_by(f64::total_cmp);
        let index = (((ordered.len() - 1) as f64 * 0.2) as usize).min(ordered.len() - 1);
        self.floor = ordered[index];
    }
    pub fn speech_at(&self, rms: f64, floor: Option<f64>) -> bool {
        rms >= self.config.min_rms.max(floor.unwrap_or(self.floor) * self.config.noise_ratio)
    }
}

pub struct PcmSegmenter {
    pub config: SegmenterConfig,
    pub generation: u64,
    vad: EnergyVad,
    calibration: Vec<(u64, u64, f64)>,
    calibrated: bool,
    fed_end: Option<u64>,
    pending: Vec<u8>,
    finished: bool,
    next_segment_id: u64,
    active_start: Option<u64>,
    active_window_start: u64,
    last_speech_end: u64,
    silence_samples: u64,
    last_preview_end: u64,
}
impl PcmSegmenter {
    pub fn new(config: Option<SegmenterConfig>, generation: u64, first_segment_id: u64) -> Result<Self> {
        let config = config.unwrap_or_default();
        config.validate().map_err(|e| SegmenterError::new("invalid_config", e))?;
        Ok(Self {
            vad: EnergyVad::new(config.clone()),
            calibration: Vec::new(),
            calibrated: config.calibration_frames() == 0,
            config,
            generation,
            fed_end: None,
            pending: Vec::new(),
            finished: false,
            next_segment_id: first_segment_id,
            active_start: None,
            active_window_start: 0,
            last_speech_end: 0,
            silence_samples: 0,
            last_preview_end: 0,
        })
    }
    pub fn finished(&self) -> bool {
        self.finished
    }
    pub fn fed_samples(&self) -> u64 {
        self.fed_end.unwrap_or(0)
    }
    pub fn active_start(&self) -> Option<u64> {
        self.active_start
    }
    pub fn active_window_start(&self) -> Option<u64> {
        self.active_start.map(|_| self.active_window_start)
    }
    pub fn last_speech_end(&self) -> Option<u64> {
        self.active_start.map(|_| self.last_speech_end)
    }
    pub fn next_segment_id(&self) -> u64 {
        self.next_segment_id
    }

    pub fn feed(&mut self, pcm: &[u8], start_sample: Option<u64>) -> Result<Vec<Segment>> {
        if self.finished {
            return Err(SegmenterError::new("segmenter_finished", "cannot feed audio after finish"));
        }
        if pcm.len() > MAX_FEED_BYTES {
            return Err(SegmenterError::new(
                "feed_too_large",
                format!("feed accepts at most {MAX_FEED_BYTES} bytes; split larger windows or use segment_pcm"),
            )
            .with("bytes", json!(pcm.len()))
            .with("max_bytes", json!(MAX_FEED_BYTES)));
        }
        let start = start_sample.unwrap_or_else(|| self.fed_end.unwrap_or(0));
        if self.fed_end.is_some_and(|expected| start != expected) {
            return Err(SegmenterError::new(
                "noncontiguous_audio",
                "audio chunks must be contiguous; never invent silence for a gap",
            )
            .with("expected", json!(self.fed_end))
            .with("received", json!(start)));
        }
        let total = (pcm.len() / 2) as u64;
        let end =
            start.checked_add(total).ok_or_else(|| SegmenterError::new("invalid_offset", "sample offset overflow"))?;
        let pending_samples = (self.pending.len() / 2) as u64;
        let base = start
            .checked_sub(pending_samples)
            .ok_or_else(|| SegmenterError::new("invalid_offset", "start_sample precedes pending PCM"))?;
        let mut combined = std::mem::take(&mut self.pending);
        combined.extend_from_slice(pcm);
        let frame_bytes = self.config.frame_samples() as usize * 2;
        let complete = combined.len() / frame_bytes * frame_bytes;
        let mut closed = Vec::new();
        for offset in (0..complete).step_by(frame_bytes) {
            let fs = base + (offset / 2) as u64;
            closed.extend(self.process_frame(&combined[offset..offset + frame_bytes], fs)?);
        }
        self.pending.extend_from_slice(&combined[complete..]);
        self.fed_end = Some(end);
        Ok(closed)
    }
    pub fn preview(&mut self, available_end: Option<u64>) -> Result<Option<PreviewWindow>> {
        if self.finished || self.active_start.is_none() {
            return Ok(None);
        }
        let limit = available_end.map_or(self.fed_end.unwrap_or(0), |e| e.min(self.fed_end.unwrap_or(0)));
        let end = limit.min(self.last_speech_end);
        let start = self.active_window_start;
        if end <= start
            || end - start < self.config.min_inference_samples()
            || end - start < self.config.preview_cadence_samples()
            || end.saturating_sub(self.last_preview_end) < self.config.preview_cadence_samples()
        {
            return Ok(None);
        }
        self.last_preview_end = end;
        Ok(Some(PreviewWindow {
            segment_id: self.next_segment_id,
            generation: self.generation,
            start: start.max(self.active_start.unwrap_or(start)),
            end,
            window_start: start,
            window_end: end,
        }))
    }
    pub fn finish(&mut self, end_sample: Option<u64>) -> Result<Vec<Segment>> {
        if self.finished {
            return Ok(Vec::new());
        }
        if let Some(received) = end_sample {
            let expected = self.fed_samples();
            if received != expected {
                return Err(SegmenterError::new(
                    "finish_offset_mismatch",
                    "finish end_sample must equal the fed sample count",
                )
                .with("expected", json!(expected))
                .with("received", json!(received)));
            }
        }
        let mut closed = Vec::new();
        if !self.pending.is_empty() {
            if !self.pending.len().is_multiple_of(2) {
                return Err(SegmenterError::new("partial_sample", "PCM16 audio ended with half a sample"));
            }
            let start = self.fed_samples() - (self.pending.len() / 2) as u64;
            let pending = std::mem::take(&mut self.pending);
            closed.extend(self.process_frame(&pending, start)?);
        }
        closed.extend(self.release_calibration()?);
        if self.active_start.is_some()
            && let Some(s) = self.close(self.last_speech_end, "stop")
        {
            closed.push(s);
        }
        self.finished = true;
        Ok(closed)
    }
    fn process_frame(&mut self, frame: &[u8], start: u64) -> Result<Vec<Segment>> {
        let end = start + (frame.len() / 2) as u64;
        let rms = frame_rms(frame).map_err(|e| SegmenterError::new("invalid_audio", e))?;
        if !self.calibrated && self.vad.seen_frames() < self.config.calibration_frames() {
            self.vad.observe(rms);
            self.calibration.push((start, end, rms));
            return Ok(Vec::new());
        }
        let mut closed = self.release_calibration()?;
        self.vad.observe(rms);
        closed.extend(self.process_flag(self.vad.speech_at(rms, None), start, end));
        Ok(closed)
    }
    fn release_calibration(&mut self) -> Result<Vec<Segment>> {
        if self.calibrated {
            return Ok(Vec::new());
        }
        self.calibrated = true;
        if self.calibration.is_empty() {
            return Ok(Vec::new());
        }
        let floor = self.vad.noise_floor();
        let stored = std::mem::take(&mut self.calibration);
        let mut closed = Vec::new();
        for (start, end, rms) in stored {
            let speech = self.vad.speech_at(rms, Some(floor));
            closed.extend(self.process_flag(speech, start, end));
        }
        Ok(closed)
    }
    fn process_flag(&mut self, speech: bool, start: u64, end: u64) -> Vec<Segment> {
        let mut closed = Vec::new();
        if speech {
            if self.active_start.is_none() {
                self.active_start = Some(start);
                self.active_window_start = start;
                self.last_preview_end = start;
            }
            self.last_speech_end = end;
            self.silence_samples = 0;
            while self.active_start.is_some()
                && end.saturating_sub(self.active_start.unwrap_or(end)) >= self.config.window_samples()
            {
                let boundary = self.active_start.unwrap_or(end) + self.config.window_samples();
                if let Some(s) = self.close(boundary, "forced") {
                    closed.push(s);
                }
                self.active_start = Some(boundary);
                self.active_window_start = boundary.saturating_sub(self.config.overlap_samples());
                self.last_preview_end = boundary;
                self.last_speech_end = self.last_speech_end.max(boundary);
                self.silence_samples = 0;
            }
        } else if self.active_start.is_some() {
            self.silence_samples = self.silence_samples.saturating_add(end - start);
            if self.silence_samples >= self.config.silence_samples()
                && let Some(s) = self.close(self.last_speech_end, "silence")
            {
                closed.push(s);
            }
        }
        closed
    }
    fn close(&mut self, content_end: u64, reason: &str) -> Option<Segment> {
        let start = self.active_start?;
        let end = content_end.max(start).min(self.last_speech_end);
        let segment = Segment {
            segment_id: self.next_segment_id,
            generation: self.generation,
            start,
            end,
            window_start: self.active_window_start.min(start),
            window_end: end,
            close_reason: reason.into(),
        };
        self.next_segment_id = self.next_segment_id.saturating_add(1);
        self.active_start = None;
        self.active_window_start = 0;
        self.last_preview_end = 0;
        Some(segment)
    }
}

pub fn segment_pcm(
    pcm: &[u8],
    config: Option<SegmenterConfig>,
    generation: u64,
    start_sample: u64,
    first_segment_id: u64,
) -> Result<Vec<Segment>> {
    let mut segmenter = PcmSegmenter::new(config, generation, first_segment_id)?;
    let mut closed = Vec::new();
    for (index, piece) in pcm.chunks(MAX_FEED_BYTES).enumerate() {
        closed.extend(segmenter.feed(piece, Some(start_sample + (index * MAX_FEED_BYTES / 2) as u64))?);
    }
    closed.extend(segmenter.finish(None)?);
    Ok(closed)
}

#[cfg(test)]
#[path = "segmenter_tests.rs"]
mod tests;
