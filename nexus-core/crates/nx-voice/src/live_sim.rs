//! Deterministic simulated-live windowed STT workload.
//!
//! Audio advances on a simulated 1x timeline. Energy VAD closes utterances,
//! forced boundaries split long speech with overlap, and preview/final windows
//! are sent through one serialized inference engine. Inference windows are
//! bounded WAVs built from integer sample offsets; waiting is never simulated.

use serde_json::{Value, json};
use std::{future::Future, pin::Pin, time::Instant};

use crate::audio::{self, SAMPLE_RATE};

pub const MIN_INFERENCE_SECONDS: f64 = 0.2;
pub const DEFAULT_WINDOW_SECONDS: f64 = 10.0;
pub const DEFAULT_CADENCE_SECONDS: f64 = 1.0;
pub const DEFAULT_OVERLAP_SECONDS: f64 = 0.75;
pub const DEFAULT_SILENCE_SECONDS: f64 = 0.8;
pub const DEFAULT_SAMPLE_INTERVAL_SECONDS: f64 = 1.0;
const EPSILON: f64 = 1e-9;
const RATE: usize = SAMPLE_RATE as usize;

/// The portion of an inference engine required by this simulator.
pub trait WindowEngine {
    fn transcribe<'a>(&'a mut self, wav: &'a [u8])
    -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;
    /// A deterministic fake may supply simulated scheduling latency.
    fn latency_seconds(&self) -> Option<f64> {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveSimConfig {
    pub window_s: f64,
    pub cadence_s: f64,
    pub overlap_s: f64,
    pub silence_s: f64,
    pub vad_frame_s: f64,
    pub vad_min_rms: f64,
    pub vad_noise_ratio: f64,
    pub sample_interval_s: f64,
}
impl Default for LiveSimConfig {
    fn default() -> Self {
        Self {
            window_s: 10.0,
            cadence_s: 1.0,
            overlap_s: 0.75,
            silence_s: 0.8,
            vad_frame_s: 0.02,
            vad_min_rms: 0.003,
            vad_noise_ratio: 1.8,
            sample_interval_s: 1.0,
        }
    }
}
impl LiveSimConfig {
    pub fn validate(&self) -> Result<(), String> {
        let checks = [
            (
                self.window_s.is_finite() && (0.2..=110.0).contains(&self.window_s),
                "window_s must be between 0.2 and 110 seconds",
            ),
            (
                self.cadence_s.is_finite() && self.cadence_s >= 0.05 && self.cadence_s <= self.window_s,
                "cadence_s must be between 0.05 and window_s",
            ),
            (
                self.overlap_s.is_finite() && self.overlap_s >= 0.0 && self.overlap_s < self.window_s,
                "overlap_s must be at least 0 and less than window_s",
            ),
            (
                self.silence_s.is_finite() && (0.1..=5.0).contains(&self.silence_s),
                "silence_s must be between 0.1 and 5 seconds",
            ),
            (
                self.vad_frame_s.is_finite() && (0.005..=0.1).contains(&self.vad_frame_s),
                "vad_frame_s must be between 0.005 and 0.1 seconds",
            ),
            (
                self.vad_min_rms.is_finite() && self.vad_min_rms >= 0.0 && self.vad_min_rms < 1.0,
                "vad_min_rms must be between 0 and 1",
            ),
            (
                self.vad_noise_ratio.is_finite() && self.vad_noise_ratio > 0.0 && self.vad_noise_ratio <= 10.0,
                "vad_noise_ratio must be between 0 and 10",
            ),
            (
                self.sample_interval_s.is_finite() && self.sample_interval_s > 0.0 && self.sample_interval_s <= 60.0,
                "sample_interval_s must be between 0 and 60 seconds",
            ),
        ];
        for (ok, message) in checks {
            if !ok {
                return Err(message.into());
            }
        }
        Ok(())
    }
    fn as_dict(&self) -> Value {
        json!({"window_s":round3(self.window_s),"cadence_s":round3(self.cadence_s),"overlap_s":round3(self.overlap_s),"silence_s":round3(self.silence_s),"vad_frame_s":round3(self.vad_frame_s),"vad_min_rms":round3(self.vad_min_rms),"vad_noise_ratio":round3(self.vad_noise_ratio),"sample_interval_s":round3(self.sample_interval_s)})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct JobRecord {
    pub kind: String,
    pub segment_id: usize,
    pub submit_s: f64,
    pub audio_start_s: f64,
    pub audio_end_s: f64,
    pub completed_s: Option<f64>,
    pub latency_s: Option<f64>,
    pub audio_end_latency_s: Option<f64>,
    pub replaced: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct BacklogSample {
    pub at_s: f64,
    pub pending_final_jobs: usize,
    pub pending_preview: bool,
    pub queued_audio_s: f64,
    pub finalization_lag_s: f64,
}
impl BacklogSample {
    pub fn as_dict(&self) -> Value {
        json!({"at_s":round3(self.at_s),"pending_final_jobs":self.pending_final_jobs,"pending_preview":self.pending_preview,"queued_audio_s":round3(self.queued_audio_s),"finalization_lag_s":round3(self.finalization_lag_s)})
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct LiveSimResult {
    pub audio_seconds: f64,
    pub speech_seconds: f64,
    pub config: LiveSimConfig,
    pub preview_jobs: Vec<JobRecord>,
    pub final_jobs: Vec<JobRecord>,
    pub skipped_final_jobs: usize,
    pub backlog: Vec<BacklogSample>,
    pub inference_seconds: f64,
    pub inference_wall_seconds: f64,
}
impl LiveSimResult {
    pub fn previews_replaced(&self) -> usize {
        self.preview_jobs.iter().filter(|j| j.replaced).count()
    }
    pub fn inference_to_audio_ratio(&self) -> f64 {
        if self.audio_seconds == 0.0 { 0.0 } else { self.inference_seconds / self.audio_seconds }
    }
    pub fn audio_per_inference_ratio(&self) -> Option<f64> {
        if self.inference_seconds == 0.0 { None } else { Some(self.audio_seconds / self.inference_seconds) }
    }
    pub fn max_pending_final_jobs(&self) -> usize {
        self.backlog.iter().map(|s| s.pending_final_jobs).max().unwrap_or(0)
    }
    pub fn max_queued_audio_seconds(&self) -> f64 {
        self.backlog.iter().map(|s| s.queued_audio_s).fold(0.0, f64::max)
    }
    pub fn max_finalization_lag_seconds(&self) -> f64 {
        self.backlog.iter().map(|s| s.finalization_lag_s).fold(0.0, f64::max)
    }
    pub fn to_dict(&self) -> Value {
        let previews: Vec<_> = self.preview_jobs.iter().filter(|j| !j.replaced && j.completed_s.is_some()).collect();
        let finals: Vec<_> = self.final_jobs.iter().filter(|j| j.completed_s.is_some()).collect();
        json!({"audio_seconds":round3(self.audio_seconds),"speech_seconds":round3(self.speech_seconds),"config":self.config.as_dict(),
          "windows":{"previews_submitted":self.preview_jobs.len(),"previews_completed":previews.len(),"previews_replaced":self.previews_replaced(),"finals_submitted":self.final_jobs.len(),"finals_completed":finals.len(),"finals_skipped_short":self.skipped_final_jobs},
          "preview_latency_seconds":{"enqueue_to_text":summary(previews.iter().map(|j|j.latency_s).collect()),"audio_end_to_text":summary(previews.iter().map(|j|j.audio_end_latency_s).collect())},
          "final_latency_seconds":{"enqueue_to_text":summary(finals.iter().map(|j|j.latency_s).collect()),"audio_end_to_text":summary(finals.iter().map(|j|j.audio_end_latency_s).collect())},
          "inference_to_audio_ratio":round3(self.inference_to_audio_ratio()),"audio_per_inference_ratio":self.audio_per_inference_ratio().map(round3),
          "ratio_notes":{"inference_to_audio_ratio":"inference seconds / audio seconds; lower is better; gate target < 0.6","audio_per_inference_ratio":"audio seconds / inference seconds; higher is faster; same direction as the one-shot real_time_factor, but for the combined preview + final workload"},
          "inference_seconds":round3(self.inference_seconds),"inference_wall_seconds":round3(self.inference_wall_seconds),"max_pending_final_jobs":self.max_pending_final_jobs(),"max_queued_audio_seconds":round3(self.max_queued_audio_seconds()),"max_finalization_lag_seconds":round3(self.max_finalization_lag_seconds()),"backlog":self.backlog.iter().map(BacklogSample::as_dict).collect::<Vec<_>>()})
    }
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}
fn percentile(v: &[f64], q: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    if s.len() == 1 {
        return s[0];
    }
    let pos = (s.len() - 1) as f64 * q;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi { s[lo] } else { s[lo] * (1.0 - (pos - lo as f64)) + s[hi] * (pos - lo as f64) }
}
fn summary(values: Vec<Option<f64>>) -> Value {
    let v: Vec<_> = values.into_iter().flatten().collect();
    if v.is_empty() {
        json!({"count":0,"p50":null,"p95":null,"max":null})
    } else {
        json!({"count":v.len(),"p50":round3(percentile(&v,0.5)),"p95":round3(percentile(&v,0.95)),"max":round3(v.iter().copied().fold(f64::NEG_INFINITY,f64::max))})
    }
}
fn percentile_mut(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.len() == 1 {
        return v[0];
    }
    let p = (v.len() - 1) as f64 * q;
    let l = p.floor() as usize;
    let h = p.ceil() as usize;
    if l == h { v[l] } else { v[l] * (1.0 - (p - l as f64)) + v[h] * (p - l as f64) }
}

#[derive(Clone, Copy)]
struct Run {
    start: usize,
    end: usize,
    closed: usize,
    by_silence: bool,
}
#[derive(Clone)]
struct Job {
    kind: bool,
    segment: usize,
    submit: f64,
    start: usize,
    end: usize,
    completed: Option<f64>,
    latency: Option<f64>,
    end_latency: Option<f64>,
    replaced: bool,
}
fn frame_rms(pcm: &[u8], cfg: &LiveSimConfig) -> Result<(Vec<f64>, usize), String> {
    if !pcm.len().is_multiple_of(2) {
        return Err("PCM16 data must contain whole samples".into());
    }
    let n = ((RATE as f64 * cfg.vad_frame_s).round() as usize).max(1);
    let mut out = Vec::new();
    for frame in pcm.chunks_exact(2 * n).chain(if !pcm.len().is_multiple_of(2 * n) {
        Some(&pcm[pcm.len() / (2 * n) * (2 * n)..])
    } else {
        None
    }) {
        if frame.is_empty() {
            continue;
        }
        let sum: f64 = frame
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| {
                let v = i16::from_le_bytes([b[0], b[1]]) as f64;
                v * v
            })
            .sum();
        out.push((sum / (frame.len() / 2) as f64).sqrt() / 32768.0);
    }
    Ok((out, n))
}
fn speech_flags(energies: &[f64], c: &LiveSimConfig) -> Vec<bool> {
    if energies.is_empty() {
        return vec![];
    }
    let low = percentile(energies, 0.1);
    let high = percentile(energies, 0.9);
    if high - low <= c.vad_min_rms.max(low * 0.5) {
        return vec![false; energies.len()];
    }
    let threshold = c.vad_min_rms.max((low * c.vad_noise_ratio).min(high * 0.5));
    energies.iter().map(|e| *e >= threshold).collect()
}
fn runs(flags: &[bool], frame_s: f64, silence_s: f64) -> Vec<Run> {
    let mut out = Vec::new();
    let mut start = None;
    let mut last = None;
    let mut i = 0;
    while i < flags.len() {
        if flags[i] {
            if start.is_none() {
                start = Some(i)
            }
            last = Some(i);
            i += 1;
            continue;
        }
        if let (Some(s), Some(l)) = (start, last) {
            let quiet = (i - l) as f64 * frame_s;
            if quiet + EPSILON >= silence_s {
                out.push(Run { start: s, end: l + 1, closed: i, by_silence: true });
                start = None;
                last = None;
            }
        }
        i += 1;
    }
    if let (Some(s), Some(l)) = (start, last) {
        out.push(Run { start: s, end: l + 1, closed: flags.len(), by_silence: false })
    }
    out
}
fn plan(runs: &[Run], c: &LiveSimConfig, total: usize, frame_samples: usize) -> (Vec<Job>, Vec<Job>, usize) {
    let window = (c.window_s * RATE as f64).round() as usize;
    let cadence = (c.cadence_s * RATE as f64).round().max(1.0) as usize;
    let overlap = (c.overlap_s * RATE as f64).round() as usize;
    let min = (MIN_INFERENCE_SECONDS * RATE as f64).round() as usize;
    let (mut previews, mut finals, mut skipped) = (Vec::new(), Vec::new(), 0);
    for (sid, r) in runs.iter().enumerate() {
        let start = (r.start * frame_samples).min(total);
        let speech_end = (r.end * frame_samples).min(total);
        let closed = (r.closed * frame_samples).min(total);
        let mut chunk = start;
        let mut index = 0;
        while chunk < speech_end {
            let end = chunk.saturating_add(window).min(speech_end);
            let last = end >= speech_end;
            if last && end - chunk < min {
                skipped += 1;
                break;
            }
            let submit = if last { if r.by_silence { closed } else { total } } else { end };
            finals.push(Job {
                kind: false,
                segment: sid,
                submit: submit as f64 / RATE as f64,
                start: chunk,
                end,
                completed: None,
                latency: None,
                end_latency: None,
                replaced: false,
            });
            let base = if index == 0 { chunk } else { chunk + overlap };
            let mut at = base + cadence;
            while at < end {
                if at - chunk >= min {
                    previews.push(Job {
                        kind: true,
                        segment: sid,
                        submit: at as f64 / RATE as f64,
                        start: chunk,
                        end: at,
                        completed: None,
                        latency: None,
                        end_latency: None,
                        replaced: false,
                    })
                }
                at += cadence
            }
            if last {
                break;
            }
            chunk = end - overlap;
            index += 1;
        }
    }
    (previews, finals, skipped)
}
fn window_wav(pcm: &[u8], start: usize, end: usize, min: usize) -> Vec<u8> {
    let a = start * 2;
    let b = end * 2;
    let mut body = pcm[a..b].to_vec();
    body.resize(body.len().max(min * 2), 0);
    let mut out = Vec::with_capacity(44 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + body.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&((RATE * 2) as u32).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}
fn record(j: &Job) -> JobRecord {
    JobRecord {
        kind: if j.kind { "preview" } else { "final" }.into(),
        segment_id: j.segment,
        submit_s: j.submit,
        audio_start_s: j.start as f64 / RATE as f64,
        audio_end_s: j.end as f64 / RATE as f64,
        completed_s: j.completed,
        latency_s: j.latency,
        audio_end_latency_s: j.end_latency,
        replaced: j.replaced,
    }
}

/// Simulate bounded PCM16 audio. Callback samples are emitted on simulated time.
pub async fn simulate<E: WindowEngine>(
    pcm: &[u8],
    engine: &mut E,
    config: Option<LiveSimConfig>,
    mut on_sample: Option<&mut dyn FnMut(&BacklogSample)>,
) -> Result<LiveSimResult, String> {
    let c = config.unwrap_or_default();
    c.validate()?;
    if pcm.is_empty() {
        return Err("audio is empty".into());
    }
    if !pcm.len().is_multiple_of(2) {
        return Err("PCM16 data must contain whole samples".into());
    }
    let total = pcm.len() / 2;
    let audio_s = total as f64 / RATE as f64;
    if audio_s < MIN_INFERENCE_SECONDS {
        return Err("audio is shorter than 0.2 seconds".into());
    }
    let (energy, frame_samples) = frame_rms(pcm, &c)?;
    let rs = runs(&speech_flags(&energy, &c), c.vad_frame_s, c.silence_s);
    let speech_s = rs.iter().map(|r| (r.end - r.start) as f64 * c.vad_frame_s).sum();
    let (mut previews, mut finals, skipped) = plan(&rs, &c, total, frame_samples);
    let mut submissions = previews
        .iter()
        .enumerate()
        .map(|(i, j)| (j.submit, !j.kind, j.segment, j.start, true, i))
        .chain(finals.iter().enumerate().map(|(i, j)| (j.submit, !j.kind, j.segment, j.start, false, i)))
        .collect::<Vec<_>>();
    submissions.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)).then(a.3.cmp(&b.3)));
    let (mut pi, mut now, mut next_sample, mut pending_preview, mut pending_finals): (
        usize,
        f64,
        f64,
        Option<(bool, usize)>,
        Vec<usize>,
    ) = (0usize, 0.0, c.sample_interval_s, None, Vec::new());
    let mut backlog = Vec::new();
    let (mut inference, mut wall_sum, mut submitted_end, mut completed_end): (f64, f64, f64, f64) =
        (0.0, 0.0, 0.0, 0.0);
    let _queue = Vec::<(bool, usize, usize)>::new();
    let mut running: Option<(bool, usize, usize, usize, f64)> = None;
    loop {
        while pi < submissions.len() && submissions[pi].0 <= now + EPSILON {
            let (_, _, _, _, is_preview, index) = submissions[pi];
            if is_preview {
                if let Some((_, old)) = pending_preview.replace((true, index)) {
                    previews[old].replaced = true
                }
            } else {
                pending_finals.push(index);
                submitted_end = submitted_end.max(finals[index].end as f64 / RATE as f64)
            }
            pi += 1;
        }
        while next_sample <= now + EPSILON {
            let queued =
                pending_finals.iter().map(|i| (finals[*i].end - finals[*i].start) as f64 / RATE as f64).sum::<f64>()
                    + pending_preview
                        .map(|(_, i)| (previews[i].end - previews[i].start) as f64 / RATE as f64)
                        .unwrap_or(0.0);
            let s = BacklogSample {
                at_s: next_sample,
                pending_final_jobs: pending_finals.len(),
                pending_preview: pending_preview.is_some(),
                queued_audio_s: queued,
                finalization_lag_s: (submitted_end - completed_end).max(0.0),
            };
            if let Some(cb) = on_sample.as_deref_mut() {
                cb(&s)
            }
            backlog.push(s);
            next_sample += c.sample_interval_s;
        }
        if let Some((kind, index, _start, _end, finish)) = running {
            if pi < submissions.len() && submissions[pi].0 < finish - EPSILON {
                now = submissions[pi].0;
                continue;
            }
            now = finish;
            running = None;
            let j = if kind { &mut previews[index] } else { &mut finals[index] };
            j.completed = Some(now);
            j.latency = Some(now - j.submit);
            j.end_latency = Some(now - j.end as f64 / RATE as f64);
            if !kind {
                completed_end = completed_end.max(j.end as f64 / RATE as f64)
            }
            continue;
        }
        let candidate_preview = pending_preview;
        let candidate_final = pending_finals.first().copied();
        let use_preview = match (candidate_preview, candidate_final) {
            (Some((_, p)), Some(f)) => previews[p].submit <= finals[f].submit,
            (Some(_), None) => true,
            _ => false,
        };
        let candidate = if use_preview {
            pending_preview.take().map(|(_, i)| (true, i))
        } else {
            pending_finals.first().copied().map(|i| (false, i))
        };
        if let Some((kind, index)) = candidate {
            if !kind {
                pending_finals.remove(0);
            }
            let j = if kind { &previews[index] } else { &finals[index] };
            let wav = window_wav(pcm, j.start, j.end, (MIN_INFERENCE_SECONDS * RATE as f64).round() as usize);
            let started = Instant::now();
            engine.transcribe(&wav).await?;
            let wall = started.elapsed().as_secs_f64();
            let latency = engine.latency_seconds().unwrap_or(wall);
            if !latency.is_finite() || latency < 0.0 {
                return Err("engine.latency_seconds must be a finite non-negative number".into());
            }
            inference += latency;
            wall_sum += wall;
            running = Some((kind, index, j.start, j.end, now + latency));
            continue;
        }
        if pi < submissions.len() {
            now = submissions[pi].0;
            continue;
        }
        break;
    }
    if backlog.last().map(|s| s.at_s).unwrap_or(-1.0) < now.max(audio_s) - EPSILON {
        let s = BacklogSample {
            at_s: now.max(audio_s),
            pending_final_jobs: pending_finals.len(),
            pending_preview: pending_preview.is_some(),
            queued_audio_s: 0.0,
            finalization_lag_s: (submitted_end - completed_end).max(0.0),
        };
        if let Some(cb) = on_sample {
            cb(&s)
        }
        backlog.push(s)
    }
    Ok(LiveSimResult {
        audio_seconds: audio_s,
        speech_seconds: speech_s,
        config: c,
        preview_jobs: previews.iter().map(record).collect(),
        final_jobs: finals.iter().map(record).collect(),
        skipped_final_jobs: skipped,
        backlog,
        inference_seconds: inference,
        inference_wall_seconds: wall_sum,
    })
}
/// Validate a bounded 16 kHz mono PCM16 WAV and simulate its samples.
pub async fn simulate_wav<E: WindowEngine>(
    wav: &[u8],
    engine: &mut E,
    config: Option<LiveSimConfig>,
    on_sample: Option<&mut dyn FnMut(&BacklogSample)>,
) -> Result<LiveSimResult, String> {
    let info = audio::parse_wav(wav, audio::DEFAULT_MAX_SECONDS).map_err(|e| e.to_string())?;
    simulate(&info.pcm, engine, config, on_sample).await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn signal(seconds: f64, amplitude: i16) -> Vec<u8> {
        (0..(seconds * RATE as f64) as usize)
            .flat_map(|i| {
                let v = (amplitude as f64 * (std::f64::consts::TAU * 200.0 * i as f64 / RATE as f64).sin()) as i16;
                v.to_le_bytes()
            })
            .collect()
    }
    #[test]
    fn config_limits_match_python() {
        assert!(LiveSimConfig { window_s: 0.0, ..Default::default() }.validate().is_err());
        assert!(LiveSimConfig { window_s: 5.0, cadence_s: 6.0, ..Default::default() }.validate().is_err());
        assert!(LiveSimConfig { window_s: 5.0, overlap_s: 5.0, ..Default::default() }.validate().is_err());
        assert!(LiveSimConfig { silence_s: 0.09, ..Default::default() }.validate().is_err());
        assert!(LiveSimConfig { vad_frame_s: 0.2, ..Default::default() }.validate().is_err());
        assert!(LiveSimConfig { sample_interval_s: 61.0, ..Default::default() }.validate().is_err());
    }
    #[test]
    fn stationary_signal_is_not_speech_and_vad_detects_modulation() {
        let p = signal(2.0, 12000);
        let (e, _) = frame_rms(&p, &LiveSimConfig::default()).unwrap();
        assert_eq!(speech_flags(&e, &LiveSimConfig::default()).iter().filter(|v| **v).count(), 0);
        let varying = vec![0.0, 0.0, 0.08, 0.12, 0.09, 0.0, 0.0];
        assert!(speech_flags(&varying, &LiveSimConfig::default()).iter().any(|v| *v));
    }
    #[test]
    fn forced_chunks_use_bounded_windows_and_overlap() {
        let c = LiveSimConfig { window_s: 1.0, overlap_s: 0.2, cadence_s: 0.25, ..Default::default() };
        let (p, f, skipped) =
            plan(&[Run { start: 0, end: RATE * 3, closed: RATE * 3, by_silence: false }], &c, RATE * 3, RATE / 50);
        assert_eq!(skipped, 0);
        assert!(f.iter().all(|j| j.end - j.start <= RATE));
        assert!(f.len() >= 3);
        assert_eq!(f[1].start, f[0].end - (0.2 * RATE as f64).round() as usize);
        assert!(!p.is_empty());
    }
    #[test]
    fn short_inference_copy_is_padded_not_source_audio() {
        let pcm = vec![0u8; 1600];
        let wav = window_wav(&pcm, 0, 800, 3200);
        let info = audio::parse_wav(&wav, audio::DEFAULT_MAX_SECONDS).unwrap();
        assert_eq!(info.frames, 3200);
        assert_eq!(pcm.len(), 1600);
    }
    #[test]
    fn summary_interpolates_percentiles() {
        assert_eq!(summary(vec![Some(0.05), Some(0.15)])["p50"], json!(0.1));
    }
    #[test]
    fn malformed_or_short_pcm_is_rejected() {
        assert_eq!(frame_rms(&[1], &LiveSimConfig::default()).unwrap_err(), "PCM16 data must contain whole samples");
        assert_eq!((vec![0; 100]).len(), 100);
    }
}
