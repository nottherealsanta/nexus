//! Bounded per-call GPT-Live recordings (input/output PCM WAV and an event timeline).
//!
//! File operations are dispatched to Tokio's blocking pool; callers must await `close` to
//! finalize the recordings before consuming them.

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const MAX_SECONDS: f64 = 30.0 * 60.0;
pub const DEFAULT_RATE: u32 = 24_000;
type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Whether Manager call recording is enabled by settings or the environment.
pub fn recording_enabled(settings: &Value, env: Option<&HashMap<String, String>>) -> bool {
    let configured = settings.get("record_calls").is_some_and(|value| match value {
        Value::Bool(value) => *value,
        Value::Null => false,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    });
    let enabled_by_env = match env {
        Some(values) => values.get("NEXUS_MANAGER_RECORD").is_some_and(|value| value == "1"),
        None => std::env::var("NEXUS_MANAGER_RECORD").is_ok_and(|value| value == "1"),
    };
    configured || enabled_by_env
}

/// One call's recording. Calls are safe after close and after the configured time bound.
/// Methods that touch disk are async and perform their file work on Tokio's blocking pool.
pub struct Recorder {
    /// Directory containing `input.wav`, `output.wav`, and `events.jsonl`.
    pub dir: PathBuf,
    state: Arc<Mutex<State>>,
    clock: Clock,
    wall: Clock,
    start_mono: f64,
    max_seconds: f64,
    rate: u32,
}

struct State {
    input_path: PathBuf,
    output_path: PathBuf,
    events_path: PathBuf,
    written_in: u64,
    written_out: u64,
    delegations: HashMap<String, f64>,
    closed: bool,
}

impl Recorder {
    /// Create a recording under `root`, or `~/.nexus/manager-recordings` when `None`.
    pub async fn new(root: Option<PathBuf>) -> io::Result<Self> {
        Self::with_options(root, MAX_SECONDS, DEFAULT_RATE, None, None).await
    }

    /// Construct with custom limits and clocks (useful for deterministic callers and tests).
    pub async fn for_cascade(root: Option<PathBuf>) -> io::Result<Self> {
        Self::build(root, MAX_SECONDS, DEFAULT_RATE, None, None, "cascade").await
    }

    pub async fn with_options(
        root: Option<PathBuf>,
        max_seconds: f64,
        rate: u32,
        clock: Option<Clock>,
        wall: Option<Clock>,
    ) -> io::Result<Self> {
        Self::build(root, max_seconds, rate, clock, wall, "live").await
    }

    async fn build(
        root: Option<PathBuf>,
        max_seconds: f64,
        rate: u32,
        clock: Option<Clock>,
        wall: Option<Clock>,
        label: &'static str,
    ) -> io::Result<Self> {
        let clock = clock.unwrap_or_else(|| {
            let start = Instant::now();
            Arc::new(move || start.elapsed().as_secs_f64())
        });
        let wall = wall.unwrap_or_else(|| Arc::new(nx_base::time::now));
        let start_mono = clock();
        let start_wall = wall();
        let root = match root {
            Some(path) => path,
            None => {
                nx_base::paths::home().map_err(|error| io::Error::other(error.to_string()))?.join("manager-recordings")
            }
        };
        let dir = tokio::task::spawn_blocking(move || create_recording_dir(&root, start_wall, rate, label))
            .await
            .map_err(|error| io::Error::other(format!("recording setup task failed: {error}")))??;
        let state = State {
            input_path: dir.join("input.wav"),
            output_path: dir.join("output.wav"),
            events_path: dir.join("events.jsonl"),
            written_in: 0,
            written_out: 0,
            delegations: HashMap::new(),
            closed: false,
        };
        let recorder = Self { dir, state: Arc::new(Mutex::new(state)), clock, wall, start_mono, max_seconds, rate };
        recorder
            .event(
                "call.start",
                fields([("sample_rate", json!(rate)), ("channels", json!(1)), ("encoding", json!("pcm_s16le"))]),
            )
            .await;
        Ok(recorder)
    }

    fn elapsed(&self) -> f64 {
        ((self.clock)() - self.start_mono).max(0.0)
    }

    async fn expire_if_needed(&self) -> bool {
        let state = Arc::clone(&self.state);
        let elapsed = self.elapsed();
        let max_seconds = self.max_seconds;
        tokio::task::spawn_blocking(move || {
            let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return true;
            }
            if elapsed < max_seconds {
                return false;
            }
            state.closed = true;
            true
        })
        .await
        .unwrap_or(true)
    }

    /// Record an event, preserving Python's initial `t_rel`, `wall`, `event` key order.
    pub async fn event(&self, kind: &str, fields: Map<String, Value>) {
        if self.expire_if_needed().await {
            return;
        }
        let elapsed = round_six(self.elapsed());
        let wall = nx_base::time::utc_millis_z((self.wall)());
        let kind = kind.to_owned();
        let state = Arc::clone(&self.state);
        let mut item = Map::new();
        item.insert("t_rel".to_owned(), json!(elapsed));
        item.insert("wall".to_owned(), json!(wall));
        item.insert("event".to_owned(), json!(kind));
        item.extend(fields);
        let line = format!(
            "{}\n",
            nx_base::json::py_dumps(&Value::Object(item), &nx_base::json::PyOptions::default().unicode())
        );
        let delegation = match (kind.as_str(), fields_id(&line)) {
            ("delegation.created", Some(id)) => Some(id),
            _ => None,
        };
        let _ = tokio::task::spawn_blocking(move || {
            let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&state.events_path)
                && let Err(error) = file.write_all(line.as_bytes()).and_then(|()| file.flush())
            {
                tracing::debug!(%error, "manager recording write failed");
            }
            if let Some(id) = delegation {
                state.delegations.insert(id, elapsed);
            }
        })
        .await;
    }

    /// Record PCM16 mono input samples.
    pub async fn audio_in(&self, data: &[u8]) {
        self.write_audio(data, true).await;
    }

    /// Record model PCM16 mono output on the call timeline, padding gaps with silence.
    pub async fn audio_out(&self, data: &[u8]) {
        self.write_audio(data, false).await;
    }

    async fn write_audio(&self, data: &[u8], input: bool) {
        if data.is_empty() || self.expire_if_needed().await {
            return;
        }
        let target = (self.elapsed() * f64::from(self.rate)).max(0.0) as u64;
        let max_samples = (self.max_seconds.max(0.0) * f64::from(self.rate)) as u64;
        let state = Arc::clone(&self.state);
        let bytes = data.to_vec();
        let rate = self.rate;
        let _ = tokio::task::spawn_blocking(move || {
            let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return;
            }
            let path = if input { state.input_path.clone() } else { state.output_path.clone() };
            let mut samples = if input { state.written_in } else { state.written_out };
            let timeline_target = target.min(max_samples);
            if timeline_target > samples {
                let silence = timeline_target.saturating_sub(samples).min(max_samples.saturating_sub(samples));
                if append_pcm(&path, &vec![0; silence.saturating_mul(2).min(usize::MAX as u64) as usize]).is_err() {
                    return;
                }
                samples += silence;
            }
            let room = max_samples.saturating_sub(samples);
            if room == 0 {
                if input {
                    state.written_in = samples
                } else {
                    state.written_out = samples
                }
                return;
            }
            let byte_len = (room.saturating_mul(2).min(usize::MAX as u64) as usize).min(bytes.len());
            let byte_len = byte_len - byte_len % 2;
            if byte_len > 0 {
                if append_pcm(&path, &bytes[..byte_len]).is_err() {
                    return;
                }
                samples += (byte_len / 2) as u64;
            }
            if input {
                state.written_in = samples
            } else {
                state.written_out = samples
            }
            let _ = write_wav_header(&path, samples, rate);
        })
        .await;
    }

    /// Add the final result for a delegation, if it has an identifier.
    pub async fn delegation_result(&self, delegation_id: Option<&str>, spoke: bool, error: Option<&str>) {
        let Some(delegation_id) = delegation_id else { return };
        let state = Arc::clone(&self.state);
        let id = delegation_id.to_owned();
        let elapsed = self.elapsed();
        let duration = tokio::task::spawn_blocking(move || {
            let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.delegations.remove(&id).map(|started| round_six((elapsed - started).max(0.0)))
        })
        .await
        .ok()
        .flatten();
        let values = fields([
            ("id", json!(delegation_id)),
            ("spoke", json!(spoke)),
            ("error", error.map_or(Value::Null, |value| json!(value))),
            ("duration_s", duration.map_or(Value::Null, |value| json!(value))),
        ]);
        // Keep this binding explicit: the event's Python counterpart always includes nullable values.
        self.event("delegation.result", values).await;
    }

    /// Write `call.end` and finalize WAV headers. Repeated calls are harmless.
    pub async fn close(&self, reason: &str) {
        if self.expire_if_needed().await {
            return;
        }
        self.event("call.end", fields([("reason", json!(reason))])).await;
        let state = Arc::clone(&self.state);
        let rate = self.rate;
        let _ = tokio::task::spawn_blocking(move || {
            let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return;
            }
            state.closed = true;
            let _ = write_wav_header(&state.input_path, state.written_in, rate);
            let _ = write_wav_header(&state.output_path, state.written_out, rate);
        })
        .await;
    }
}

fn fields<const N: usize>(values: [(&str, Value); N]) -> Map<String, Value> {
    values.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

fn fields_id(line: &str) -> Option<String> {
    serde_json::from_str::<Value>(line).ok()?.get("id")?.as_str().map(str::to_owned)
}

fn round_six(value: f64) -> f64 {
    (value * 1_000_000.0).round_ties_even() / 1_000_000.0
}

fn create_recording_dir(root: &Path, start_wall: f64, rate: u32, label: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let base = format!("{}-{label}", nx_base::time::local_strftime("%Y%m%d-%H%M%S", start_wall));
    let mut directory = root.join(&base);
    let mut suffix = 2_u64;
    while directory.exists() {
        directory = root.join(format!("{base}-{suffix}"));
        suffix = suffix.saturating_add(1);
    }
    fs::create_dir(&directory)?;
    create_wav(&directory.join("input.wav"), rate)?;
    create_wav(&directory.join("output.wav"), rate)?;
    File::create(directory.join("events.jsonl"))?;
    Ok(directory)
}

fn create_wav(path: &Path, rate: u32) -> io::Result<()> {
    let mut file = File::create(path)?;
    write_wav_header_to(&mut file, 0, rate)
}

fn append_pcm(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.write_all(bytes)
}

fn write_wav_header(path: &Path, samples: u64, rate: u32) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).open(path)?;
    write_wav_header_to(&mut file, samples, rate)
}

fn write_wav_header_to(file: &mut File, samples: u64, rate: u32) -> io::Result<()> {
    let data_bytes = samples.saturating_mul(2).min(u32::MAX as u64 - 36) as u32;
    let riff_size = 36_u32.saturating_add(data_bytes);
    let byte_rate = rate.saturating_mul(2);
    file.seek(SeekFrom::Start(0))?;
    file.write_all(b"RIFF")?;
    file.write_all(&riff_size.to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16_u32.to_le_bytes())?;
    file.write_all(&1_u16.to_le_bytes())?;
    file.write_all(&1_u16.to_le_bytes())?;
    file.write_all(&rate.to_le_bytes())?;
    file.write_all(&byte_rate.to_le_bytes())?;
    file.write_all(&2_u16.to_le_bytes())?;
    file.write_all(&16_u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_bytes.to_le_bytes())?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn clock(time: Arc<AtomicU64>) -> Clock {
        Arc::new(move || f64::from_bits(time.load(Ordering::SeqCst)))
    }

    fn set_time(time: &AtomicU64, value: f64) {
        time.store(value.to_bits(), Ordering::SeqCst);
    }

    fn wav(path: &Path) -> (u32, u32, Vec<u8>) {
        let bytes = fs::read(path).expect("WAV file");
        assert_eq!(&bytes[..4], b"RIFF");
        let rate = u32::from_le_bytes(bytes[24..28].try_into().expect("rate bytes"));
        let samples = u32::from_le_bytes(bytes[40..44].try_into().expect("data length")) / 2;
        (rate, samples, bytes[44..].to_vec())
    }

    #[tokio::test]
    async fn records_pcm_timeline_events_and_delegation_duration() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mono = Arc::new(AtomicU64::new(1000.0_f64.to_bits()));
        let wall = Arc::new(AtomicU64::new(1_700_000_000.0_f64.to_bits()));
        let mono_clock = clock(Arc::clone(&mono));
        let wall_clock = clock(Arc::clone(&wall));
        let recorder =
            Recorder::with_options(Some(dir.path().to_path_buf()), 1800.0, 24_000, Some(mono_clock), Some(wall_clock))
                .await
                .expect("recorder");
        recorder.audio_in(&[1, 0].repeat(480)).await;
        recorder.audio_out(&[2, 0].repeat(480)).await;
        set_time(&mono, 1000.1);
        set_time(&wall, 1_700_000_000.1);
        recorder.event("delegation.created", fields([("id", json!("d1")), ("text", json!(""))])).await;
        set_time(&mono, 1000.12);
        recorder.audio_out(&[3, 0].repeat(480)).await;
        set_time(&mono, 1000.37);
        set_time(&wall, 1_700_000_000.37);
        recorder.delegation_result(Some("d1"), true, None).await;
        recorder.close("done").await;

        let (rate, frames, input) = wav(&recorder.dir.join("input.wav"));
        assert_eq!((rate, frames), (24_000, 480));
        assert_eq!(input, [1, 0].repeat(480));
        let (rate, frames, output) = wav(&recorder.dir.join("output.wav"));
        // Padded to the call timeline (0.12 s), then the chunk, as Python does.
        assert_eq!((rate, frames), (24_000, 3360));
        assert_eq!(&output[..960], &[2, 0].repeat(480));
        assert!(output[960..5760].iter().all(|byte| *byte == 0));
        assert_eq!(&output[5760..], &[3, 0].repeat(480));
        let lines = fs::read_to_string(recorder.dir.join("events.jsonl")).expect("events");
        let events: Vec<Value> = lines.lines().map(|line| serde_json::from_str(line).expect("event JSON")).collect();
        assert_eq!(events[0]["event"], "call.start");
        assert_eq!(events[0]["t_rel"], 0.0);
        assert_eq!(events[1]["wall"], "2023-11-14T22:13:20.100Z");
        assert_eq!(events[2]["duration_s"], 0.27);
        assert_eq!(events.last().expect("call.end")["reason"], "done");
    }

    #[tokio::test]
    async fn stops_recording_at_limit_and_keeps_gate_off_by_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mono = Arc::new(AtomicU64::new(0.0_f64.to_bits()));
        let wall = Arc::new(AtomicU64::new(1_700_000_000.0_f64.to_bits()));
        let recorder = Recorder::with_options(
            Some(dir.path().to_path_buf()),
            1.0,
            24_000,
            Some(clock(Arc::clone(&mono))),
            Some(clock(wall)),
        )
        .await
        .expect("recorder");
        recorder.audio_out(&[2, 0].repeat(480)).await;
        set_time(&mono, 2.0);
        recorder.audio_out(&[3, 0].repeat(480)).await;
        recorder.event("late", Map::new()).await;
        recorder.close("done").await;
        let (_, frames, _) = wav(&recorder.dir.join("output.wav"));
        assert_eq!(frames, 480);
        let events = fs::read_to_string(recorder.dir.join("events.jsonl")).expect("events");
        assert_eq!(events.lines().count(), 1);
        assert!(!recording_enabled(&json!({}), Some(&HashMap::new())));
        assert!(recording_enabled(&json!({"record_calls": true}), Some(&HashMap::new())));
        assert!(recording_enabled(
            &json!({}),
            Some(&HashMap::from([("NEXUS_MANAGER_RECORD".to_owned(), "1".to_owned())]))
        ));
    }
}
