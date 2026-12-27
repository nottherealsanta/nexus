//! Durable chunk storage for standalone recordings (plan 54, B1).
//!
//! Layout under `$NEXUS10_HOME/recordings/<opaque-id>/` (root and directories 0700, files 0600):
//!
//! ```text
//! meta.json          state and a checkpoint hint; written tmp + fsync + rename + directory fsync
//! chunks.log         append-only JSONL {seq,start,samples,sha256} index, fsynced after each line
//! chunks/NNNNNNNN.pcm  raw mono 16 kHz PCM16, one file per chunk
//! chunks/quarantine/  orphan or unusable chunk files kept for inspection, never silently deleted
//! exports/audio.wav  materialised streamed WAV (source chunks stay authoritative)
//! transcript/        durable transcript log directory (C3b), created only on request
//! ```
//!
//! Commit order for a chunk: write a private `.tmp-*` file, fsync it, rename it into `chunks/`, fsync that
//! directory, append the index line, fsync `chunks.log`, then advance the in-memory checkpoint and
//! acknowledge. `meta.json` is checkpointed periodically and on seal; it is a hint. Recovery derives the
//! durable range from the index and chunk files. A chunk file renamed before its index line was durable is
//! adopted when it is the next contiguous chunk; other orphans are quarantined. A partial final index line is
//! truncated. A hash, size or offset mismatch stops the contiguous prefix at that chunk and is reported as a
//! hole; corrupt data is never replaced with silence or dropped silently.
//!
//! A verified in-process checkpoint is reused only while file identities (device, inode, size, mtime, ctime)
//! still match. Seal, export and reconcile always start with a full re-read/hash.

use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};

use crate::error::{ErrorKind, RecorderError, Result};
use crate::fsx::{self, is_hex};

pub const SAMPLE_RATE: u64 = 16_000;
pub const CHANNELS: u16 = 1;
pub const BITS_PER_SAMPLE: u16 = 16;
pub const BYTES_PER_SAMPLE: u64 = 2;
pub const BYTES_PER_SECOND: u64 = SAMPLE_RATE * BYTES_PER_SAMPLE;
pub const DEFAULT_CHUNK_SAMPLES: u64 = SAMPLE_RATE;
/// Two seconds; mirrors the HTTP chunk body limit.
pub const MAX_CHUNK_BYTES: usize = 64_000;
pub const MAX_CHUNK_SAMPLES: u64 = MAX_CHUNK_BYTES as u64 / BYTES_PER_SAMPLE;
pub const MAX_WINDOW_SECONDS: u64 = 120;
pub const MAX_WINDOW_SAMPLES: u64 = MAX_WINDOW_SECONDS * SAMPLE_RATE;
pub const MAX_ENUM_PAGE: usize = 200;
/// Keeps the 8-digit chunk filename bounded.
pub const MAX_SEQUENCE: u64 = 99_999_999;
pub const META_VERSION: u64 = 1;
/// Periodic meta.json hint; the index is authoritative.
pub const META_CHECKPOINT_CHUNKS: u64 = 10;
const MAX_META_BYTES: usize = 2 * 1024 * 1024;
const MAX_INDEX_BYTES: usize = 32 * 1024 * 1024;

pub fn format_value() -> Value {
    json!({"rate": SAMPLE_RATE, "channels": CHANNELS, "bits": BITS_PER_SAMPLE})
}

/// The Core state home's recorder directory.
pub fn recordings_root() -> Result<PathBuf> {
    nx_base::paths::home()
        .map(|home| home.join("recordings"))
        .map_err(|e| RecorderError::base("recorder_error", e.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chunk {
    seq: u64,
    start: u64,
    samples: u64,
    sha256: String,
}

/// dev, inode, size, mtime_ns, ctime_ns
type FileIdentity = (u64, u64, u64, i128, i128);

#[derive(Clone, Debug, Default)]
struct Checkpoint {
    durable_offset: u64,
    durable_bytes: u64,
    chunks: u64,
    next_sequence: u64,
    holes: Vec<(u64, u64)>,
    problems: Vec<Value>,
    records: Vec<Chunk>,
    valid: Vec<Chunk>,
    prefix: Vec<Chunk>,
    identities: BTreeMap<u64, FileIdentity>,
    verified: bool,
    quarantined: Vec<u64>,
}

/// The durable checkpoint returned after a chunk commit (or an identical retry).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkReceipt {
    pub id: String,
    pub sequence: u64,
    pub start: u64,
    pub samples: u64,
    pub sha256: String,
    pub durable_offset: u64,
    pub durable_bytes: u64,
    pub chunks: u64,
    pub next_sequence: u64,
    pub duplicate: bool,
}

impl ChunkReceipt {
    pub fn document(&self) -> Value {
        json!({
            "id": self.id,
            "sequence": self.sequence,
            "start": self.start,
            "samples": self.samples,
            "sha256": self.sha256,
            "durable_offset": self.durable_offset,
            "durable_bytes": self.durable_bytes,
            "chunks": self.chunks,
            "next_sequence": self.next_sequence,
            "duplicate": self.duplicate,
        })
    }
}

/// A recording's state with the durable checkpoint derived from the chunk index.
#[derive(Clone, Debug)]
pub struct RecorderState {
    pub id: String,
    pub created_at: String,
    pub owner: Value,
    pub generation: u64,
    pub format: Value,
    pub capture_state: String,
    pub final_sample_count: Option<u64>,
    pub sealed: bool,
    pub title: Option<String>,
    pub revision: u64,
    pub durable_offset: u64,
    pub durable_bytes: u64,
    pub chunks: u64,
    pub next_sequence: u64,
    pub holes: Vec<(u64, u64)>,
    pub problems: Vec<Value>,
}

fn holes_value(holes: &[(u64, u64)]) -> Value {
    holes.iter().map(|(start, end)| json!({"start": start, "end": end})).collect()
}

impl RecorderState {
    pub fn document(&self) -> Value {
        json!({
            "id": self.id,
            "created_at": self.created_at,
            "owner": self.owner,
            "generation": self.generation,
            "format": self.format,
            "capture_state": self.capture_state,
            "final_sample_count": self.final_sample_count,
            "sealed": self.sealed,
            "title": self.title,
            "revision": self.revision,
            "durable_offset": self.durable_offset,
            "durable_bytes": self.durable_bytes,
            "chunks": self.chunks,
            "next_sequence": self.next_sequence,
            "holes": holes_value(&self.holes),
            "problems": self.problems,
        })
    }
}

fn chunk_path(rec_dir: &Path, sequence: u64) -> PathBuf {
    rec_dir.join("chunks").join(format!("{sequence:08}.pcm"))
}

pub fn validate_recording_id(recording_id: &str) -> Result<&str> {
    if is_hex(recording_id, 32) {
        Ok(recording_id)
    } else {
        Err(RecorderError::invalid("bad_recording_id", "recording id must be 32 lowercase hexadecimal characters"))
    }
}

fn validate_range(start: u64, end: u64, max_samples: u64) -> Result<()> {
    if end <= start {
        return Err(RecorderError::invalid("bad_range", "sample range must be two integers with 0 <= start < end"));
    }
    if end - start > max_samples {
        return Err(RecorderError::invalid(
            "range_too_long",
            format!("sample range must be at most {max_samples} samples"),
        ));
    }
    Ok(())
}

pub(crate) fn canonical_line(value: &Value) -> Vec<u8> {
    let mut text = py_dumps(value, &PyOptions::compact().sorted().unicode());
    text.push('\n');
    text.into_bytes()
}

fn wav_header(samples: u64) -> Result<Vec<u8>> {
    let data = samples
        .checked_mul(BYTES_PER_SAMPLE)
        .filter(|bytes| *bytes <= u64::from(u32::MAX) - 36)
        .ok_or_else(|| RecorderError::invalid("recording_too_large", "recording is too large for a WAV file"))?
        as u32;
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE as u32).to_le_bytes());
    out.extend_from_slice(&(BYTES_PER_SECOND as u32).to_le_bytes());
    out.extend_from_slice(&(BYTES_PER_SAMPLE as u16).to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    Ok(out)
}

fn holes(valid: &[Chunk], last: Option<u64>) -> Vec<(u64, u64)> {
    let mut intervals: Vec<(u64, u64)> = valid.iter().map(|c| (c.start, c.start.saturating_add(c.samples))).collect();
    if let Some(last) = last {
        intervals.retain(|(start, _)| *start < last);
        for interval in &mut intervals {
            interval.1 = interval.1.min(last);
        }
    }
    intervals.sort_unstable();
    let mut out = Vec::new();
    let mut cursor = 0;
    for (start, end) in intervals {
        if end <= start {
            continue;
        }
        if start > cursor {
            out.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if let Some(last) = last
        && cursor < last
    {
        out.push((cursor, last));
    }
    out
}

impl Checkpoint {
    /// Recompute everything derived from `records`/`valid`.
    fn build(mut self, last: Option<u64>) -> Self {
        let by_seq: HashMap<u64, &Chunk> = self.valid.iter().map(|c| (c.seq, c)).collect();
        let mut prefix = Vec::new();
        let mut expected = 0;
        while let Some(chunk) = by_seq.get(&(prefix.len() as u64)) {
            if chunk.start != expected {
                break;
            }
            expected += chunk.samples;
            prefix.push((*chunk).clone());
        }
        self.durable_offset = expected;
        self.durable_bytes = expected * BYTES_PER_SAMPLE;
        self.chunks = prefix.len() as u64;
        self.next_sequence = self.chunks;
        self.holes = holes(&self.valid, last);
        self.prefix = prefix;
        self
    }
}

fn identity(info: &fs::Metadata) -> FileIdentity {
    let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
    (info.dev(), info.ino(), info.size(), ns(info.mtime(), info.mtime_nsec()), ns(info.ctime(), info.ctime_nsec()))
}

/// The problem with one chunk, or the identity of an intact, correctly sized regular file.
fn chunk_probe(rec_dir: &Path, chunk: &Chunk, verify_hash: bool) -> Result<Result<FileIdentity, String>> {
    let path = chunk_path(rec_dir, chunk.seq);
    let Some(info) = fsx::lstat(&path)? else {
        return Ok(Err("missing chunk file".to_owned()));
    };
    if !info.is_file() {
        return Ok(Err("not a regular file".to_owned()));
    }
    if info.size() != chunk.samples * BYTES_PER_SAMPLE {
        return Ok(Err(format!("size {} does not match {} samples", info.size(), chunk.samples)));
    }
    if verify_hash {
        match fsx::file_sha256(&path) {
            Ok(actual) if actual != chunk.sha256 => return Ok(Err("sha256 mismatch".to_owned())),
            Ok(_) => {}
            Err(e) if e.kind == ErrorKind::Io => return Err(e),
            Err(e) => return Ok(Err(e.message)),
        }
    }
    Ok(Ok(identity(&info)))
}

fn bad_index(message: &str) -> RecorderError {
    RecorderError::corrupt("bad_index", message)
}

fn chunk_record(value: &Value) -> Result<Chunk> {
    let Some(map) = value.as_object() else {
        return Err(bad_index("index line is not an object"));
    };
    let int = |key| map.get(key).and_then(Value::as_u64);
    let seq = int("seq").filter(|s| *s <= MAX_SEQUENCE).ok_or_else(|| bad_index("index sequence is invalid"))?;
    // Bounded so that offset arithmetic cannot overflow.
    let start = int("start").filter(|s| *s < 1 << 60).ok_or_else(|| bad_index("index start is invalid"))?;
    let samples = int("samples")
        .filter(|s| *s > 0 && *s <= MAX_CHUNK_SAMPLES)
        .ok_or_else(|| bad_index("index sample count is invalid"))?;
    let sha256 = map
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|s| is_hex(s, 64))
        .ok_or_else(|| bad_index("index sha256 is invalid"))?;
    Ok(Chunk { seq, start, samples, sha256: sha256.to_owned() })
}

fn read_index(rec_dir: &Path, repair: bool) -> Result<Vec<Chunk>> {
    let path = rec_dir.join("chunks.log");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut file = fsx::open_private(&path, OpenOptions::new().read(true).write(repair), false)?;
    let mut raw = fsx::read_limited(&mut file, MAX_INDEX_BYTES)?
        .ok_or_else(|| RecorderError::corrupt("index_too_large", "recorder chunk index is too large"))?;
    if !raw.is_empty() && !raw.ends_with(b"\n") {
        let cut = raw.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if repair {
            file.set_len(cut as u64)?;
            fsx::fsync_file(&file, &path)?;
        }
        raw.truncate(cut);
    }
    let mut records = Vec::new();
    for line in raw.split_inclusive(|b| *b == b'\n') {
        if line.trim_ascii().is_empty() {
            return Err(bad_index("empty line in recorder chunk index"));
        }
        let value: Value =
            serde_json::from_slice(line).map_err(|_| bad_index("invalid JSON in recorder chunk index"))?;
        records.push(chunk_record(&value)?);
    }
    Ok(records)
}

fn cleanup_temps(directory: &Path) -> Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".tmp-") || (name.starts_with(".meta.json.") && name.ends_with(".tmp")) {
            fsx::unlink_quietly(&entry.path());
        }
    }
    Ok(())
}

type Meta = Map<String, Value>;

fn bad_meta(message: &str) -> RecorderError {
    RecorderError::corrupt("bad_meta", message)
}

fn meta_u64(meta: &Meta, key: &str, default: u64) -> u64 {
    meta.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn meta_str(meta: &Meta, key: &str, default: &str) -> String {
    meta.get(key).and_then(Value::as_str).unwrap_or(default).to_owned()
}

fn meta_flag(meta: &Meta, key: &str) -> bool {
    meta.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn final_count(meta: &Meta) -> Option<u64> {
    meta.get("final_sample_count").and_then(Value::as_u64)
}

fn bump_revision(meta: &mut Meta) {
    let next = meta_u64(meta, "revision", 1).saturating_add(1);
    meta.insert("revision".into(), next.into());
}

fn state(meta: &Meta, cp: &Checkpoint) -> RecorderState {
    let owner = meta.get("owner").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    RecorderState {
        id: meta_str(meta, "id", ""),
        created_at: meta_str(meta, "created_at", ""),
        owner,
        generation: meta_u64(meta, "generation", 1),
        format: meta.get("format").cloned().unwrap_or_else(format_value),
        capture_state: meta_str(meta, "capture_state", "interrupted"),
        final_sample_count: final_count(meta),
        sealed: meta_flag(meta, "sealed"),
        title: meta.get("title").and_then(Value::as_str).map(str::to_owned),
        revision: meta_u64(meta, "revision", 1),
        durable_offset: cp.durable_offset,
        durable_bytes: cp.durable_bytes,
        chunks: cp.chunks,
        next_sequence: cp.next_sequence,
        holes: cp.holes.clone(),
        problems: cp.problems.clone(),
    }
}

/// Parameters of [`RecorderStore::create`]. `idempotency_sha256` and `recovery_sha256` are capability hashes
/// written in the same atomic `meta.json` as the identity, so a crash before the service writes its own
/// sidecar still leaves a replayable create.
#[derive(Clone, Debug, Default)]
pub struct CreateRecording {
    pub owner_stream_id: Option<String>,
    pub owner_client_id: Option<String>,
    pub recording_id: Option<String>,
    pub title: Option<String>,
    pub now: Option<f64>,
    pub idempotency_sha256: Option<String>,
    pub recovery_sha256: Option<String>,
}

/// Chunk storage, recovery and WAV export for standalone recordings.
///
/// One instance is the process's writer; every method blocks (call it from a blocking thread).
pub struct RecorderStore {
    pub root: PathBuf,
    checkpoints: Mutex<HashMap<String, Checkpoint>>,
}

type Checkpoints<'a> = MutexGuard<'a, HashMap<String, Checkpoint>>;

impl RecorderStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), checkpoints: Mutex::default() }
    }

    pub fn open_default() -> Result<Self> {
        Ok(Self::new(recordings_root()?))
    }

    fn lock(&self) -> Checkpoints<'_> {
        self.checkpoints.lock().unwrap_or_else(|e| e.into_inner())
    }

    // -- paths and metadata -----------------------------------------------------------------------------------

    fn root_ready(&self) -> Result<PathBuf> {
        fsx::durable_mkdir(&self.root)?;
        fsx::private_directory(&self.root, false)
    }

    fn rec_dir_maybe(&self, recording_id: &str) -> Result<Option<PathBuf>> {
        let rid = validate_recording_id(recording_id)?;
        let path = self.root_ready()?.join(rid);
        match fsx::lstat(&path)? {
            None => Ok(None),
            Some(_) => fsx::private_directory(&path, false).map(Some),
        }
    }

    fn rec_dir(&self, recording_id: &str) -> Result<PathBuf> {
        self.rec_dir_maybe(recording_id)?.ok_or_else(|| {
            RecorderError::not_found("recording_not_found", format!("no such recording: {recording_id}"))
        })
    }

    fn read_meta(&self, rec_dir: &Path, recording_id: &str) -> Result<Meta> {
        let raw = match fsx::read_private(&rec_dir.join("meta.json"), MAX_META_BYTES) {
            Ok(raw) => raw,
            Err(e) if e.kind == ErrorKind::Io && !rec_dir.join("meta.json").exists() => {
                return Err(RecorderError::corrupt(
                    "missing_meta",
                    "recording has no metadata (incomplete creation or manual loss)",
                ));
            }
            Err(e) => return Err(e),
        };
        let value: Value = serde_json::from_slice(&raw)
            .map_err(|_| RecorderError::corrupt("bad_json", "invalid JSON in meta.json"))?;
        let Value::Object(meta) = value else {
            return Err(RecorderError::corrupt("bad_json", "meta.json must contain a JSON object"));
        };
        if meta.get("id").and_then(Value::as_str) != Some(recording_id) {
            return Err(bad_meta("recording metadata id does not match its directory"));
        }
        if meta.get("version").and_then(Value::as_u64) != Some(META_VERSION) {
            return Err(bad_meta("unsupported recording metadata version"));
        }
        if meta.get("format") != Some(&format_value()) {
            return Err(bad_meta("unsupported recording format"));
        }
        if meta.get("sealed").is_some_and(|v| !v.is_boolean()) {
            return Err(bad_meta("recording sealed flag is invalid"));
        }
        if meta.get("final_sample_count").is_some_and(|v| !v.is_null() && v.as_u64().is_none()) {
            return Err(bad_meta("recording final sample count is invalid"));
        }
        if meta_flag(&meta, "sealed") && final_count(&meta).is_none() {
            return Err(bad_meta("sealed recording has no final sample count"));
        }
        Ok(meta)
    }

    fn write_meta(&self, rec_dir: &Path, meta: &Meta) -> Result<()> {
        let payload = canonical_line(&Value::Object(meta.clone()));
        let temporary = rec_dir.join(format!(".meta.json.{}.{}.tmp", std::process::id(), nx_base::ids::token_hex(4)));
        let result = fsx::write_new(&temporary, &payload)
            .and_then(|()| fsx::rename(&temporary, &rec_dir.join("meta.json")))
            .and_then(|()| fsx::fsync_dir(rec_dir));
        fsx::unlink_quietly(&temporary);
        result
    }

    fn checkpoint_meta(&self, rec_dir: &Path, mut meta: Meta, cp: &Checkpoint) -> Result<Meta> {
        meta.insert("durable_offset".into(), cp.durable_offset.into());
        meta.insert("durable_bytes".into(), cp.durable_bytes.into());
        meta.insert("chunks".into(), cp.chunks.into());
        meta.insert("next_sequence".into(), cp.next_sequence.into());
        meta.insert("holes".into(), holes_value(&cp.holes));
        meta.insert("problems".into(), cp.problems.clone().into());
        self.write_meta(rec_dir, &meta)?;
        Ok(meta)
    }

    fn append_index(&self, rec_dir: &Path, chunk: &Chunk) -> Result<()> {
        let path = rec_dir.join("chunks.log");
        let existed = path.exists();
        let mut file = fsx::open_private(&path, OpenOptions::new().append(true).create(true), true)?;
        let line = canonical_line(
            &json!({"seq": chunk.seq, "start": chunk.start, "samples": chunk.samples, "sha256": chunk.sha256}),
        );
        fsx::fault("append", &path)?;
        file.write_all(&line)?;
        fsx::fsync_file(&file, &path)?;
        if !existed {
            fsx::fsync_dir(rec_dir)?;
        }
        Ok(())
    }

    // -- recovery ---------------------------------------------------------------------------------------------

    fn quarantine(&self, rec_dir: &Path, path: &Path, sequence: u64) -> Result<()> {
        let directory = fsx::private_directory(&rec_dir.join("chunks").join("quarantine"), true)?;
        let target = directory.join(format!("{sequence:08}-{}.pcm", nx_base::ids::token_hex(4)));
        fsx::rename(path, &target)?;
        fsx::fsync_dir(&directory)?;
        fsx::fsync_dir(&rec_dir.join("chunks"))
    }

    fn scan(&self, rec_dir: &Path, meta: &Meta, adopt: bool, verify: bool, repair: bool) -> Result<Checkpoint> {
        let records = read_index(rec_dir, repair)?;
        let mut previous: Option<(u64, u64)> = None;
        for chunk in &records {
            if previous.is_some_and(|(seq, _)| chunk.seq <= seq) {
                return Err(bad_index("duplicate or out-of-order sequence in recorder chunk index"));
            }
            if previous.is_some_and(|(_, end)| chunk.start < end) {
                return Err(bad_index("overlapping or out-of-order chunks in recorder chunk index"));
            }
            previous = Some((chunk.seq, chunk.start + chunk.samples));
        }
        let mut cp = Checkpoint { records, verified: verify, ..Checkpoint::default() };
        for chunk in &cp.records {
            match chunk_probe(rec_dir, chunk, verify)? {
                Ok(identity) => {
                    cp.valid.push(chunk.clone());
                    cp.identities.insert(chunk.seq, identity);
                }
                Err(reason) => {
                    cp.problems.push(json!({"seq": chunk.seq, "start": chunk.start, "reason": reason}));
                }
            }
        }
        let last = final_count(meta);
        cp = cp.build(last);
        if adopt {
            let chunks_dir = fsx::private_directory(&rec_dir.join("chunks"), false)?;
            cleanup_temps(&chunks_dir)?;
            cleanup_temps(rec_dir)?;
            let mut existing: HashSet<u64> = cp.records.iter().map(|c| c.seq).collect();
            let mut orphans = Vec::new();
            for entry in fs::read_dir(&chunks_dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".pcm")) else { continue };
                if stem.len() != 8 || !stem.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(sequence) = stem.parse::<u64>() else { continue };
                if !existing.contains(&sequence) {
                    orphans.push((sequence, entry.path()));
                }
            }
            orphans.sort();
            for (sequence, path) in orphans {
                // Only the next contiguous tail can be adopted by appending to the index in order.
                let contiguous = !existing.contains(&sequence) && !cp.records.iter().any(|c| c.seq > sequence);
                let orphan = contiguous
                    .then(|| -> Result<(u64, String, FileIdentity)> {
                        let info = fs::symlink_metadata(&path)?;
                        let size = info.size();
                        if !info.is_file() || size == 0 || size % 2 != 0 || size > MAX_CHUNK_BYTES as u64 {
                            return Err(RecorderError::corrupt("bad_orphan", "orphan chunk size is invalid"));
                        }
                        Ok((size, fsx::file_sha256(&path)?, identity(&info)))
                    })
                    .and_then(Result::ok);
                match orphan {
                    Some((size, sha256, file_identity)) if sequence == cp.next_sequence => {
                        let chunk =
                            Chunk { seq: sequence, start: cp.durable_offset, samples: size / BYTES_PER_SAMPLE, sha256 };
                        // The file was renamed before its index line in the crashed commit. Re-establish the
                        // chunks directory barrier before making the adoption durable.
                        fsx::fsync_dir(&chunks_dir)?;
                        self.append_index(rec_dir, &chunk)?;
                        cp.records.push(chunk.clone());
                        cp.valid.push(chunk);
                        cp.identities.insert(sequence, file_identity);
                        existing.insert(sequence);
                        cp = cp.build(last);
                    }
                    _ => {
                        self.quarantine(rec_dir, &path, sequence)?;
                        cp.quarantined.push(sequence);
                    }
                }
            }
        }
        if last.is_some_and(|last| last < cp.durable_offset) {
            return Err(bad_meta("final sample count is before the durable audio"));
        }
        Ok(cp)
    }

    /// Cheap identity check for every file the checkpoint accepted. It cannot catch a writer that restores
    /// every identity field; seal, export and reconcile therefore always re-read and hash the files.
    fn cache_intact(rec_dir: &Path, cp: &Checkpoint) -> bool {
        cp.identities.iter().all(|(sequence, expected)| {
            fs::symlink_metadata(chunk_path(rec_dir, *sequence))
                .is_ok_and(|info| info.is_file() && identity(&info) == *expected)
        })
    }

    /// Make sure the cached checkpoint is current enough for the request.
    fn refresh(
        &self,
        checkpoints: &mut Checkpoints<'_>,
        rec_dir: &Path,
        recording_id: &str,
        meta: &Meta,
        mutate: bool,
        mut verify: bool,
    ) -> Result<()> {
        if let Some(cp) = checkpoints.get(recording_id) {
            let intact = Self::cache_intact(rec_dir, cp);
            if intact && (cp.verified || !verify) {
                return Ok(());
            }
            if !intact {
                // A file changed outside this store: never build a cumulative ack on the old checkpoint.
                verify = true;
            }
        }
        let cp = self.scan(rec_dir, meta, mutate, verify, mutate)?;
        checkpoints.insert(recording_id.to_owned(), cp);
        Ok(())
    }

    fn reconcile_locked(&self, checkpoints: &mut Checkpoints<'_>, recording_id: &str) -> Result<RecorderState> {
        let rec_dir = self.rec_dir(recording_id)?;
        let mut meta = self.read_meta(&rec_dir, recording_id)?;
        let cp = self.scan(&rec_dir, &meta, true, true, true)?;
        if !meta_flag(&meta, "sealed") && meta.get("capture_state").and_then(Value::as_str) != Some("interrupted") {
            meta.insert("capture_state".into(), "interrupted".into());
            bump_revision(&mut meta);
        }
        let meta = self.checkpoint_meta(&rec_dir, meta, &cp)?;
        let result = state(&meta, &cp);
        checkpoints.insert(recording_id.to_owned(), cp);
        Ok(result)
    }

    /// Verify chunks and index, adopt/quarantine orphans, repair a partial index tail and mark the recording
    /// interrupted unless it was sealed. This is the startup recovery path, not a read of a live capture.
    pub fn reconcile(&self, recording_id: &str) -> Result<RecorderState> {
        self.reconcile_locked(&mut self.lock(), recording_id)
    }

    /// Reconcile every non-stopped recording at Core start; one corrupt recording does not block the others.
    pub fn reconcile_all(&self) -> Result<Vec<Value>> {
        let mut results = Vec::new();
        for recording_id in self.recording_ids()? {
            let outcome = (|| -> Result<Option<Value>> {
                let meta = self.read_meta(&self.root.join(&recording_id), &recording_id)?;
                if meta_flag(&meta, "sealed") && meta.get("capture_state").and_then(Value::as_str) == Some("stopped") {
                    return Ok(None);
                }
                Ok(Some(self.reconcile(&recording_id)?.document()))
            })();
            match outcome {
                Ok(Some(document)) => results.push(document),
                Ok(None) => {}
                Err(e) => results.push(json!({"id": recording_id, "error": e.code, "message": e.message})),
            }
        }
        Ok(results)
    }

    // -- lifecycle --------------------------------------------------------------------------------------------

    /// Create one recording directory and metadata. Returns the state document plus `free_seconds`.
    pub fn create(&self, request: CreateRecording) -> Result<Value> {
        if request.title.as_ref().is_some_and(|t| t.chars().count() > 500) {
            return Err(RecorderError::invalid("bad_metadata", "title is too long"));
        }
        for (name, value) in
            [("idempotency_sha256", &request.idempotency_sha256), ("recovery_sha256", &request.recovery_sha256)]
        {
            if value.as_ref().is_some_and(|v| !is_hex(v, 64)) {
                return Err(RecorderError::invalid(
                    "bad_metadata",
                    format!("{name} must be a lowercase sha256 hex digest or None"),
                ));
            }
        }
        let mut checkpoints = self.lock();
        let root = self.root_ready()?;
        let rid = match &request.recording_id {
            Some(id) => validate_recording_id(id)?.to_owned(),
            None => nx_base::ids::token_hex(16),
        };
        let rec_dir = root.join(&rid);
        if fsx::lstat(&rec_dir)?.is_some() {
            return Err(RecorderError::conflict("recording_exists", format!("recording already exists: {rid}")));
        }
        let mut created = false;
        let written = (|| -> Result<Meta> {
            fsx::private_directory(&rec_dir, false)?;
            created = true;
            fsx::fsync_dir(&root)?; // the directory entry must be durable before meta is acknowledged
            fsx::private_directory(&rec_dir.join("chunks"), false)?;
            fsx::private_directory(&rec_dir.join("exports"), false)?;
            let timestamp = nx_base::time::utc_millis_z(request.now.unwrap_or_else(nx_base::time::now));
            let Value::Object(meta) = json!({
                "version": META_VERSION,
                "id": rid,
                "created_at": timestamp,
                "owner": {"stream_id": request.owner_stream_id, "client_id": request.owner_client_id},
                "generation": 1,
                "format": format_value(),
                "capture_state": "recording",
                "final_sample_count": null,
                "sealed": false,
                "durable_offset": 0,
                "durable_bytes": 0,
                "chunks": 0,
                "next_sequence": 0,
                "holes": [],
                "problems": [],
                "title": request.title,
                "idempotency_sha256": request.idempotency_sha256,
                "recovery_sha256": request.recovery_sha256,
                "revision": 1,
            }) else {
                return Err(bad_meta("recording metadata is not an object"));
            };
            self.write_meta(&rec_dir, &meta)?;
            Ok(meta)
        })();
        let meta = match written {
            Ok(meta) => meta,
            Err(error) => {
                if created {
                    // The original failure is the one to report.
                    let _ = fs::remove_dir_all(&rec_dir);
                    let _ = fsx::fsync_dir(&root);
                }
                return Err(error);
            }
        };
        let cp = Checkpoint { verified: true, ..Checkpoint::default() };
        let mut result = state(&meta, &cp).document();
        checkpoints.insert(rid, cp);
        result["free_seconds"] = json!(self.free_seconds()?);
        Ok(result)
    }

    /// Creation-time capability hashes written atomically with the recording metadata:
    /// `(idempotency_sha256, recovery_sha256)`.
    pub fn creation_hashes(&self, recording_id: &str) -> Result<(Option<String>, Option<String>)> {
        let _guard = self.lock();
        let rec_dir = self.rec_dir(recording_id)?;
        let meta = self.read_meta(&rec_dir, recording_id)?;
        let get = |key| meta.get(key).and_then(Value::as_str).map(str::to_owned);
        Ok((get("idempotency_sha256"), get("recovery_sha256")))
    }

    fn get_locked(&self, checkpoints: &mut Checkpoints<'_>, recording_id: &str) -> Result<RecorderState> {
        let rec_dir = self.rec_dir(recording_id)?;
        let meta = self.read_meta(&rec_dir, recording_id)?;
        self.refresh(checkpoints, &rec_dir, recording_id, &meta, false, false)?;
        Ok(state(&meta, checkpoints.entry(recording_id.to_owned()).or_default()))
    }

    /// Read metadata and the checkpoint derived from the index without mutating the recording.
    pub fn get(&self, recording_id: &str) -> Result<RecorderState> {
        self.get_locked(&mut self.lock(), recording_id)
    }

    /// Bounded recent-recording list, newest first, using meta.json as the cheap state hint.
    pub fn list(&self, limit: usize) -> Result<Vec<Value>> {
        if limit == 0 {
            return Err(RecorderError::invalid("bad_limit", "limit must be a positive integer"));
        }
        let checkpoints = self.lock();
        let mut items = Vec::new();
        for recording_id in self.recording_ids()? {
            let Ok(meta) = self.read_meta(&self.root.join(&recording_id), &recording_id) else { continue };
            let document = match checkpoints.get(&recording_id) {
                Some(cp) => state(&meta, cp).document(),
                None => {
                    let list = |key| meta.get(key).filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([]));
                    let mut document = state(&meta, &Checkpoint::default()).document();
                    for key in ["durable_offset", "durable_bytes", "chunks", "next_sequence"] {
                        document[key] = meta_u64(&meta, key, 0).into();
                    }
                    document["holes"] = list("holes");
                    document["problems"] = list("problems");
                    document
                }
            };
            items.push(document);
        }
        let key =
            |v: &Value| (v["created_at"].as_str().unwrap_or("").to_owned(), v["id"].as_str().unwrap_or("").to_owned());
        items.sort_by_cached_key(|v| std::cmp::Reverse(key(v)));
        items.truncate(limit.min(50));
        Ok(items)
    }

    fn each_id(&self, mut each: impl FnMut(&str)) -> Result<()> {
        for entry in fs::read_dir(self.root_ready()?)? {
            let entry = entry?;
            if entry.file_type().is_ok_and(|t| t.is_dir())
                && let Some(name) = entry.file_name().to_str()
                && is_hex(name, 32)
            {
                each(name);
            }
        }
        Ok(())
    }

    fn recording_ids(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        self.each_id(|name| ids.push(name.to_owned()))?;
        ids.sort();
        Ok(ids)
    }

    /// One cursor page of recording ids in strict id order, including stopped recordings. Only `limit + 1`
    /// candidates are kept in memory.
    pub fn recording_ids_page(&self, after: Option<&str>, limit: usize) -> Result<(Vec<String>, Option<String>)> {
        if limit == 0 {
            return Err(RecorderError::invalid("bad_limit", "limit must be a positive integer"));
        }
        let limit = limit.min(MAX_ENUM_PAGE);
        if let Some(after) = after {
            validate_recording_id(after)?;
        }
        let mut smallest = BinaryHeap::new();
        // Fixed-width lowercase hex orders as the number does.
        self.each_id(|name| {
            if after.is_some_and(|after| name <= after) {
                return;
            }
            smallest.push(name.to_owned());
            if smallest.len() > limit + 1 {
                smallest.pop();
            }
        })?;
        let mut ordered = smallest.into_sorted_vec();
        if ordered.len() > limit {
            ordered.truncate(limit);
            let cursor = ordered.last().cloned();
            return Ok((ordered, cursor));
        }
        Ok((ordered, None))
    }

    /// Remove one recording and all of its chunks/exports. The service must reject deletion of an active
    /// capture.
    pub fn delete(&self, recording_id: &str) -> Result<bool> {
        let mut checkpoints = self.lock();
        let Some(rec_dir) = self.rec_dir_maybe(recording_id)? else {
            checkpoints.remove(recording_id);
            return Ok(false);
        };
        fs::remove_dir_all(&rec_dir)?;
        fsx::fsync_dir(&self.root)?;
        checkpoints.remove(recording_id);
        Ok(true)
    }

    /// The recording's private `transcript/` directory, creating only that child.
    pub fn transcript_dir(&self, recording_id: &str) -> Result<PathBuf> {
        let _guard = self.lock();
        let path = self.rec_dir(recording_id)?.join("transcript");
        fsx::durable_mkdir(&path)?;
        fsx::private_directory(&path, false)
    }

    // -- chunks -----------------------------------------------------------------------------------------------

    /// Commit one bounded PCM16 chunk at its exact contiguous sample offset.
    ///
    /// Identical retries return the current durable checkpoint; conflicting duplicates, sequence gaps and
    /// offset gaps are conflicts. `recovery` allows appending pre-existing spooled audio up to a sealed
    /// `final_sample_count`; it is a storage hook, not capture permission.
    pub fn put_chunk(
        &self,
        recording_id: &str,
        sequence: u64,
        start: u64,
        data: &[u8],
        sha256: &str,
        recovery: bool,
    ) -> Result<ChunkReceipt> {
        if data.is_empty() || !data.len().is_multiple_of(2) || data.len() > MAX_CHUNK_BYTES {
            return Err(RecorderError::invalid(
                "bad_chunk_size",
                format!("chunk must be 1..{MAX_CHUNK_BYTES} bytes of 16-bit PCM"),
            ));
        }
        if sequence > MAX_SEQUENCE {
            return Err(RecorderError::invalid("bad_chunk", "chunk sequence is too large"));
        }
        let digest = fsx::sha256_hex(data);
        if sha256.to_lowercase() != digest {
            return Err(RecorderError::invalid("bad_chunk_hash", "chunk sha256 does not match its body"));
        }
        let samples = data.len() as u64 / BYTES_PER_SAMPLE;

        let mut checkpoints = self.lock();
        let rec_dir = self.rec_dir(recording_id)?;
        let meta = self.read_meta(&rec_dir, recording_id)?;
        self.refresh(&mut checkpoints, &rec_dir, recording_id, &meta, true, true)?;
        // Taken out of the cache: any failure below leaves no checkpoint, so a retry rescans and adopts.
        let cp = checkpoints.remove(recording_id).unwrap_or_default();
        let receipt = |cp: &Checkpoint, duplicate| ChunkReceipt {
            id: recording_id.to_owned(),
            sequence,
            start,
            samples,
            sha256: digest.clone(),
            durable_offset: cp.durable_offset,
            durable_bytes: cp.durable_bytes,
            chunks: cp.chunks,
            next_sequence: cp.next_sequence,
            duplicate,
        };
        let refusal = if let Some(existing) = cp.records.iter().find(|c| c.seq == sequence) {
            if (existing.start, existing.samples, &existing.sha256) != (start, samples, &digest) {
                Some(Err(RecorderError::conflict(
                    "chunk_conflict",
                    "chunk is already committed with different content",
                )
                .with("durable_offset", cp.durable_offset)
                .with("sequence", sequence)))
            } else {
                match chunk_probe(&rec_dir, existing, true) {
                    Ok(Ok(_)) => Some(Ok(receipt(&cp, true))),
                    Ok(Err(problem)) => Some(Err(RecorderError::corrupt(
                        "acked_chunk_damaged",
                        format!("committed chunk {sequence} is damaged: {problem}"),
                    ))),
                    Err(e) => Some(Err(e)),
                }
            }
        } else {
            let sealed = meta_flag(&meta, "sealed");
            let last = final_count(&meta);
            if sealed && !recovery {
                Some(Err(RecorderError::conflict(
                    "recording_sealed",
                    "recording is sealed; only recovery uploads are accepted",
                )
                .with("durable_offset", cp.durable_offset)
                .with("final_sample_count", last)))
            } else if sealed && last.is_some_and(|last| start.saturating_add(samples) > last) {
                Some(Err(RecorderError::conflict(
                    "beyond_sealed",
                    "recovery chunk extends past the sealed final sample count",
                )
                .with("durable_offset", cp.durable_offset)
                .with("final_sample_count", last)))
            } else if sequence != cp.next_sequence || start != cp.durable_offset {
                Some(Err(RecorderError::conflict("noncontiguous", "chunk does not continue the durable recording")
                    .with("durable_offset", cp.durable_offset)
                    .with("next_sequence", cp.next_sequence)))
            } else {
                None
            }
        };
        if let Some(outcome) = refusal {
            checkpoints.insert(recording_id.to_owned(), cp);
            return outcome;
        }

        let chunks_dir = fsx::private_directory(&rec_dir.join("chunks"), false)?;
        let final_path = chunk_path(&rec_dir, sequence);
        if fsx::lstat(&final_path)?.is_some() {
            checkpoints.insert(recording_id.to_owned(), cp);
            return Err(RecorderError::conflict(
                "chunk_conflict",
                format!("an unindexed chunk file already exists for sequence {sequence}"),
            ));
        }
        let temporary =
            chunks_dir.join(format!(".tmp-{sequence:08}-{}-{}", std::process::id(), nx_base::ids::token_hex(4)));
        let chunk = Chunk { seq: sequence, start, samples, sha256: digest.clone() };
        let committed = (|| -> Result<FileIdentity> {
            fsx::write_new(&temporary, data)?;
            fsx::rename(&temporary, &final_path)?;
            fsx::fsync_dir(&chunks_dir)?;
            let info = fs::symlink_metadata(&final_path)?;
            self.append_index(&rec_dir, &chunk)?;
            Ok(identity(&info))
        })();
        fsx::unlink_quietly(&temporary);
        let file_identity = committed?;

        let mut new_cp = cp;
        new_cp.identities.insert(sequence, file_identity);
        new_cp.records.push(chunk.clone());
        new_cp.valid.push(chunk);
        new_cp.verified = true;
        let new_cp = new_cp.build(final_count(&meta));
        let result = receipt(&new_cp, false);
        let checkpoint_due = new_cp.chunks.is_multiple_of(META_CHECKPOINT_CHUNKS) || meta_flag(&meta, "sealed");
        let hint = if checkpoint_due { Some(new_cp.clone()) } else { None };
        checkpoints.insert(recording_id.to_owned(), new_cp);
        if let Some(cp) = hint {
            self.checkpoint_meta(&rec_dir, meta, &cp)?;
        }
        Ok(result)
    }

    /// Declare capture finished. Idempotent for the same count; the count cannot be below the durable offset.
    /// All files are rehashed first, because this is the final cumulative acknowledgement.
    pub fn seal(&self, recording_id: &str, final_sample_count: Option<u64>) -> Result<RecorderState> {
        let mut checkpoints = self.lock();
        let rec_dir = self.rec_dir(recording_id)?;
        let mut meta = self.read_meta(&rec_dir, recording_id)?;
        let cp = self.scan(&rec_dir, &meta, true, true, true)?;
        let last = final_sample_count.unwrap_or(cp.durable_offset);
        if meta_flag(&meta, "sealed") {
            let result = if Some(last) == final_count(&meta) {
                Ok(state(&meta, &cp))
            } else {
                Err(RecorderError::conflict(
                    "final_count_conflict",
                    "recording was already sealed with a different final sample count",
                )
                .with("final_sample_count", final_count(&meta)))
            };
            checkpoints.insert(recording_id.to_owned(), cp);
            return result;
        }
        if last < cp.durable_offset {
            let error =
                RecorderError::conflict("final_count_before_durable", "final sample count is before durable audio")
                    .with("durable_offset", cp.durable_offset)
                    .with("final_sample_count", last);
            checkpoints.insert(recording_id.to_owned(), cp);
            return Err(error);
        }
        meta.insert("sealed".into(), true.into());
        meta.insert("final_sample_count".into(), last.into());
        meta.insert("capture_state".into(), "stopped".into());
        bump_revision(&mut meta);
        let cp = cp.build(Some(last));
        let meta = self.checkpoint_meta(&rec_dir, meta, &cp)?;
        let result = state(&meta, &cp);
        checkpoints.insert(recording_id.to_owned(), cp);
        Ok(result)
    }

    /// Name a recording. A title already given is kept unless `only_if_empty` is false.
    pub fn set_title(&self, recording_id: &str, title: &str, only_if_empty: bool) -> Result<RecorderState> {
        if title.chars().count() > 500 {
            return Err(RecorderError::invalid("bad_metadata", "title is too long"));
        }
        let mut checkpoints = self.lock();
        let rec_dir = self.rec_dir(recording_id)?;
        let mut meta = self.read_meta(&rec_dir, recording_id)?;
        let has_title = meta.get("title").and_then(Value::as_str).is_some_and(|t| !t.is_empty());
        if !(only_if_empty && has_title) {
            meta.insert("title".into(), title.into());
            bump_revision(&mut meta);
            self.write_meta(&rec_dir, &meta)?;
        }
        self.get_locked(&mut checkpoints, recording_id)
    }

    // -- output -----------------------------------------------------------------------------------------------

    fn verified_chunk(rec_dir: &Path, chunk: &Chunk) -> Result<Vec<u8>> {
        let expected = (chunk.samples * BYTES_PER_SAMPLE) as usize;
        let data = fsx::read_private(&chunk_path(rec_dir, chunk.seq), expected)?;
        if data.len() != expected {
            return Err(RecorderError::corrupt(
                "chunk_short",
                format!("chunk {} ended before its recorded size", chunk.seq),
            ));
        }
        if fsx::sha256_hex(&data) != chunk.sha256 {
            return Err(RecorderError::corrupt("chunk_hash", format!("chunk {} changed after commit", chunk.seq)));
        }
        Ok(data)
    }

    /// Read a contiguous durable range, hashing every touched chunk before returning any of it.
    fn read_range(&self, recording_id: &str, start: u64, end: u64) -> Result<Vec<u8>> {
        let mut checkpoints = self.lock();
        let rec_dir = self.rec_dir(recording_id)?;
        let meta = self.read_meta(&rec_dir, recording_id)?;
        self.refresh(&mut checkpoints, &rec_dir, recording_id, &meta, false, true)?;
        let cp = checkpoints.entry(recording_id.to_owned()).or_default();
        if end > cp.durable_offset {
            return Err(RecorderError::conflict("range_unavailable", "sample range extends past the durable audio")
                .with("durable_offset", cp.durable_offset));
        }
        let mut output = Vec::new();
        for chunk in &cp.prefix {
            let chunk_end = chunk.start + chunk.samples;
            if chunk_end <= start {
                continue;
            }
            if chunk.start >= end {
                break;
            }
            let data = Self::verified_chunk(&rec_dir, chunk)?;
            let first = (start.max(chunk.start) - chunk.start) * BYTES_PER_SAMPLE;
            let last = (end.min(chunk_end) - chunk.start) * BYTES_PER_SAMPLE;
            output.extend_from_slice(data.get(first as usize..last as usize).unwrap_or_default());
        }
        if output.len() as u64 != (end - start) * BYTES_PER_SAMPLE {
            return Err(RecorderError::corrupt(
                "range_gap",
                "contiguous durable range did not cover the requested samples",
            ));
        }
        Ok(output)
    }

    /// Read at most two seconds of contiguous durable PCM, hash-verified per touched chunk.
    pub fn read_pcm(&self, recording_id: &str, start: u64, end: u64) -> Result<Vec<u8>> {
        validate_range(start, end, MAX_CHUNK_SAMPLES)?;
        self.read_range(recording_id, start, end)
    }

    /// Read at most 120 s as a valid WAV, zero-padding only the returned copy. `pad_to_samples` is the
    /// minimum total sample count of the returned WAV (for the 0.2 s inference floor).
    pub fn read_window_wav(
        &self,
        recording_id: &str,
        start: u64,
        end: u64,
        pad_to_samples: Option<u64>,
    ) -> Result<Vec<u8>> {
        validate_range(start, end, MAX_WINDOW_SAMPLES)?;
        if pad_to_samples.is_some_and(|pad| pad > MAX_WINDOW_SAMPLES) {
            return Err(RecorderError::invalid(
                "bad_padding",
                format!("pad_to_samples must be an integer between 0 and {MAX_WINDOW_SAMPLES}"),
            ));
        }
        let total = (end - start).max(pad_to_samples.unwrap_or(0));
        let data = self.read_range(recording_id, start, end)?;
        let mut out = wav_header(total)?;
        out.extend_from_slice(&data);
        out.resize(44 + (total * BYTES_PER_SAMPLE) as usize, 0);
        Ok(out)
    }

    /// A valid 44-byte WAV header for the contiguous durable range, then bounded chunk bytes. The prefix is
    /// hash-verified before the header is published; holes beyond it are not replaced with silence.
    pub fn stream_wav(&self, recording_id: &str) -> Result<WavStream> {
        let mut checkpoints = self.lock();
        let rec_dir = self.rec_dir(recording_id)?;
        let meta = self.read_meta(&rec_dir, recording_id)?;
        // A full pass rather than a cache lookup: export must not emit bad bytes first.
        let cp = self.scan(&rec_dir, &meta, false, true, false)?;
        let stream =
            WavStream { header: Some(wav_header(cp.durable_offset)?), rec_dir, prefix: cp.prefix.clone().into_iter() };
        checkpoints.insert(recording_id.to_owned(), cp);
        Ok(stream)
    }

    /// Materialise `exports/audio.wav` atomically from the streamed source chunks.
    pub fn export_wav(&self, recording_id: &str) -> Result<PathBuf> {
        let exports = {
            let _guard = self.lock();
            fsx::private_directory(&self.rec_dir(recording_id)?.join("exports"), false)?
        };
        let target = exports.join("audio.wav");
        let temporary = exports.join(format!(".audio.wav.{}.{}.tmp", std::process::id(), nx_base::ids::token_hex(4)));
        let written = (|| -> Result<()> {
            let mut file = fsx::open_private(&temporary, OpenOptions::new().write(true).create_new(true), true)?;
            for block in self.stream_wav(recording_id)? {
                file.write_all(&block?)?;
            }
            fsx::fsync_file(&file, &temporary)?;
            fsx::rename(&temporary, &target)?;
            fsx::fsync_dir(&exports)
        })();
        fsx::unlink_quietly(&temporary);
        written.map(|()| target)
    }

    // -- space ------------------------------------------------------------------------------------------------

    pub fn free_bytes(&self) -> Result<u64> {
        let root = self.root_ready()?;
        let path = CString::new(root.as_os_str().as_bytes())
            .map_err(|_| RecorderError::security("directory_unsafe", "recorder path contains NUL"))?;
        // SAFETY: `path` is NUL terminated and `stats` is a valid out parameter.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        #[allow(clippy::unnecessary_cast)] // the field widths differ by platform
        Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
    }

    pub fn free_seconds(&self) -> Result<f64> {
        Ok(self.free_bytes()? as f64 / BYTES_PER_SECOND as f64)
    }
}

/// The blocks of an exported WAV. Each step reads at most one chunk from disk.
pub struct WavStream {
    header: Option<Vec<u8>>,
    rec_dir: PathBuf,
    prefix: std::vec::IntoIter<Chunk>,
}

impl Iterator for WavStream {
    type Item = Result<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(header) = self.header.take() {
            return Some(Ok(header));
        }
        let chunk = self.prefix.next()?;
        Some(RecorderStore::verified_chunk(&self.rec_dir, &chunk))
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
