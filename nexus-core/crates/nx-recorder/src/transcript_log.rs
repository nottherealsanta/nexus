//! Durable, bounded transcript log for one recording (plan 54, C3b).
//!
//! The recording directory is the only place transcript text may live. This module owns
//! `recordings/<id>/transcript/log.jsonl` and `checkpoint.json`:
//!
//! * `log.jsonl` is append-only JSON Lines `{"v": 1, "k": ...}`: `seg` (a closed range and finalization
//!   job), `rev` (an accepted durable revision) or `end`/`resume` (segmentation state). Each append batch
//!   is written with one `write` and fsynced before it returns.
//! * `checkpoint.json` is an atomic hint sealed with a body hash and a hash of the log prefix it
//!   describes. The log is always authoritative; a bad checkpoint falls back to a full replay. When
//!   `log_offset > 0` its counts and revision cover only the prefix before that offset, because replay
//!   re-reads the tail.
//!
//! `append` also checks the durable sequence before writing. The log never creates the recording directory,
//! so it cannot recreate a deleted recording. Replay, paging and exports stream; per-segment replay state
//! lives in unlinked sparse disk indexes. Only an unterminated final line (crash tail) is forgiven.
//!
//! Every method blocks.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::error::{ErrorKind, RecorderError, Result};
use crate::fsx::{self, is_hex};
use crate::store::canonical_line;
use crate::transcript::{
    DEFAULT_MAX_TEXT_CHARS, JoinPolicy, MAX_ATTEMPTS, Transcript, TranscriptCheckpoint, TranscriptConfig,
    TranscriptSegment, join_boundary,
};

pub const LOG_VERSION: u64 = 1;
pub const LOG_NAME: &str = "log.jsonl";
pub const CHECKPOINT_NAME: &str = "checkpoint.json";
pub const MAX_RECORD_BYTES: usize = 256 * 1024;
pub const MAX_CHECKPOINT_BYTES: usize = 1024 * 1024;
pub const MAX_PAGE_LIMIT: u64 = 200;
pub const DEFAULT_PAGE_LIMIT: u64 = 50;
/// Replay keeps the live set well below Transcript's default.
pub const REPLAY_MAX_ACTIVE: usize = 512;
pub const REPLAY_PAGE_THRESHOLD: usize = 256;
pub const REPLAY_KEEP: usize = 8;
pub const MAX_PAGED_REVISIONS: usize = 256;
pub const RECENT_SEGMENTS: usize = 64;

const PENDING: u8 = 1;
const FINAL: u8 = 2;
const ERROR: u8 = 3;
const SKIPPED: u8 = 4;

fn status_code(name: &str) -> u8 {
    match name {
        "final" => FINAL,
        "error" => ERROR,
        "skipped" => SKIPPED,
        _ => PENDING,
    }
}

fn corrupt(message: &str) -> RecorderError {
    RecorderError::corrupt("transcript_corrupt", message)
}

fn invalid(message: &str) -> RecorderError {
    RecorderError::invalid("invalid_transcript", message)
}

type Doc = Map<String, Value>;

fn require_int(document: &Doc, key: &str, minimum: u64) -> Result<u64> {
    document.get(key).and_then(Value::as_u64).filter(|v| *v >= minimum).ok_or_else(|| {
        corrupt("transcript record has an invalid integer field")
            .with("field", key)
            .with("value", document.get(key).cloned().unwrap_or(Value::Null))
    })
}

fn kind(document: &Doc) -> &str {
    document.get("k").and_then(Value::as_str).unwrap_or("")
}

/// The integer field of an already validated record.
fn int(document: &Doc, key: &str) -> u64 {
    document.get(key).and_then(Value::as_u64).unwrap_or(0)
}

// -- secure private filesystem primitives ---------------------------------------------------------------------

/// Whether the private transcript directory (or its parent) exists and is safe.
fn private_dir(path: &Path, missing_ok: bool) -> Result<bool> {
    let Some(info) = fsx::lstat(path)? else {
        if missing_ok {
            return Ok(false);
        }
        return Err(RecorderError::not_found(
            "recording_not_found",
            format!("recording directory is gone: {}", path.display()),
        ));
    };
    let fail = |code: &str, what: &str| {
        Err(RecorderError::security(code, format!("transcript directory {what}: {}", path.display())))
    };
    if !info.is_dir() {
        return fail("directory_unsafe", "is not a real directory");
    }
    if info.uid() != fsx::uid() {
        return fail("directory_owner", "is not owned by this user");
    }
    if info.mode() & 0o7777 != fsx::PRIVATE_DIR_MODE {
        return fail("directory_mode", "must be mode 0700");
    }
    Ok(true)
}

/// Create the transcript directory inside an existing recording directory. Missing parents are never
/// created, which is what makes a late append unable to resurrect a deleted recording.
fn ensure_private_dir(path: &Path) -> Result<()> {
    if private_dir(path, true)? {
        return Ok(());
    }
    let parent = path.parent().unwrap_or(Path::new("."));
    private_dir(parent, false)?;
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            private_dir(path, false)?;
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    }
    fsx::chmod(path, fsx::PRIVATE_DIR_MODE)?;
    fsx::fsync_dir(parent)
}

/// `None` when the file does not exist and `options` does not create it.
fn open_private(path: &Path, options: &mut OpenOptions, create: bool) -> Result<Option<File>> {
    if !create && fsx::lstat(path)?.is_none() {
        return Ok(None);
    }
    if fsx::lstat(path)?.is_some_and(|info| info.is_dir()) {
        return Err(RecorderError::security(
            "file_type",
            format!("transcript file is not a regular file: {}", path.display()),
        ));
    }
    fsx::open_private(path, options, create).map(Some).map_err(|mut e| {
        if e.kind == ErrorKind::Security {
            e.message = e.message.replacen("recorder", "transcript", 1);
        }
        e
    })
}

fn size_of(file: &File) -> Result<u64> {
    Ok(file.metadata()?.len())
}

fn byte_at(file: &File, offset: u64) -> Result<u8> {
    let mut byte = [0];
    file.read_exact_at(&mut byte, offset)?;
    Ok(byte[0])
}

/// Drop an unterminated last line. Runs before replay and before append.
fn truncate_partial_tail(file: &File, path: &Path) -> Result<()> {
    let size = size_of(file)?;
    if size == 0 || byte_at(file, size - 1)? == b'\n' {
        return Ok(());
    }
    let mut position = size;
    let mut keep = 0;
    let mut block = vec![0; fsx::READ_BLOCK];
    while position > 0 {
        let start = position.saturating_sub(fsx::READ_BLOCK as u64);
        let part = block.get_mut(..(position - start) as usize).unwrap_or_default();
        file.read_exact_at(part, start)?;
        if let Some(index) = part.iter().rposition(|b| *b == b'\n') {
            keep = start + index as u64 + 1;
            break;
        }
        position = start;
    }
    file.set_len(keep)?;
    fsx::fsync_file(file, path)?;
    Ok(())
}

// -- record validation and framing ----------------------------------------------------------------------------

/// One framed log record and its byte range. `end_offset` is the byte after its newline.
#[derive(Clone, Debug)]
pub struct LogRecord {
    pub offset: u64,
    pub end_offset: u64,
    pub document: Map<String, Value>,
}

impl LogRecord {
    pub fn kind(&self) -> &str {
        kind(&self.document)
    }
}

fn validate_segment_document(document: &Doc) -> Result<TranscriptSegment> {
    if ["text", "raw_text"].iter().any(|key| document.get(*key).is_some_and(|v| !v.is_string())) {
        return Err(corrupt("transcript revision text is invalid"));
    }
    let attempt = document.get("attempt");
    if attempt.is_some_and(|v| !v.as_u64().is_some_and(|a| a >= 1 && a <= u64::from(MAX_ATTEMPTS))) {
        return Err(
            corrupt("transcript revision attempt is invalid").with("attempt", attempt.cloned().unwrap_or(Value::Null))
        );
    }
    let segment = TranscriptSegment::from_document(&Value::Object(document.clone()))
        .map_err(|e| corrupt("transcript revision is invalid").with("detail", e.code))?;
    if !matches!(segment.status.as_str(), "final" | "error" | "skipped") {
        return Err(corrupt("only final, error and skipped revisions are durable").with("status", segment.status));
    }
    if segment.revision == 0 {
        return Err(corrupt("transcript revision ids are invalid"));
    }
    if segment.end < segment.start {
        return Err(corrupt("transcript revision range is invalid"));
    }
    if segment.window_start.is_some_and(|w| w > segment.start) {
        return Err(corrupt("transcript revision window_start is invalid"));
    }
    if segment.text.chars().count() > DEFAULT_MAX_TEXT_CHARS
        || segment.raw_text.chars().count() > DEFAULT_MAX_TEXT_CHARS
    {
        return Err(corrupt("transcript revision text is too long"));
    }
    Ok(segment)
}

fn validate_record(document: &Doc) -> Result<()> {
    if document.get("v").and_then(Value::as_u64) != Some(LOG_VERSION) {
        return Err(corrupt("unsupported transcript log version")
            .with("version", document.get("v").cloned().unwrap_or(Value::Null)));
    }
    match kind(document) {
        "seg" => {
            require_int(document, "generation", 0)?;
            let start = require_int(document, "start", 0)?;
            let end = require_int(document, "end", 0)?;
            let window_start = require_int(document, "window_start", 0)?;
            let window_end = require_int(document, "window_end", 0)?;
            require_int(document, "segment_id", 0)?;
            require_int(document, "final_revision", 1)?;
            if end < start || window_start > start || window_end < end {
                return Err(corrupt("transcript segment range is invalid"));
            }
            if !document.get("close_reason").is_some_and(Value::is_string) {
                return Err(corrupt("transcript segment close_reason is invalid"));
            }
        }
        "rev" => {
            validate_segment_document(document)?;
        }
        "end" => {
            require_int(document, "generation", 0)?;
            require_int(document, "end_sample", 0)?;
            if !matches!(document.get("reason").and_then(Value::as_str), Some("stopped" | "interrupted")) {
                return Err(corrupt("transcript end reason is invalid")
                    .with("reason", document.get("reason").cloned().unwrap_or(Value::Null)));
            }
        }
        "resume" => {
            if document.contains_key("generation") {
                require_int(document, "generation", 0)?;
            }
            require_int(document, "from_sample", 0)?;
        }
        _ => {
            return Err(corrupt("unknown transcript log record kind")
                .with("kind", document.get("k").cloned().unwrap_or(Value::Null)));
        }
    }
    Ok(())
}

fn encode_record(document: &Doc) -> Result<Vec<u8>> {
    validate_record(document)?;
    let encoded = canonical_line(&Value::Object(document.clone()));
    if encoded.len() > MAX_RECORD_BYTES {
        return Err(invalid("transcript record is too large"));
    }
    Ok(encoded)
}

fn segments_equal(left: &Doc, right: &Doc) -> bool {
    ["generation", "segment_id", "start", "end", "window_start", "window_end", "close_reason", "final_revision"]
        .iter()
        .all(|key| left.get(*key) == right.get(*key))
}

/// The fields two revisions must share to be the same durable result.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fields {
    segment_id: u64,
    revision: u64,
    start: u64,
    end: u64,
    status: String,
    raw_text: String,
    attempt: u32,
    generation: u64,
    window_start: Option<u64>,
    token: Option<String>,
}

fn fields(segment: &TranscriptSegment) -> Fields {
    Fields {
        segment_id: segment.segment_id,
        revision: segment.revision,
        start: segment.start,
        end: segment.end,
        status: segment.status.clone(),
        raw_text: segment.raw_text.clone(),
        attempt: segment.attempt,
        generation: segment.generation,
        window_start: segment.window_start,
        token: segment.retranscription_token.clone(),
    }
}

fn raw_digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// Mirrors Transcript's durable transition rules.
fn validate_transition(previous: &Fields, current: &Fields) -> Option<&'static str> {
    if current.token.is_some() {
        return None;
    }
    if current.start != previous.start || current.end < previous.end {
        return Some("boundary_regression");
    }
    if previous.status == "final"
        && !(current.status == "final" && current.end == previous.end && current.raw_text == previous.raw_text)
    {
        return Some("final_immutable");
    }
    None
}

fn terminal_status(segment: &TranscriptSegment) -> &str {
    if segment.status == "error" && segment.attempt < MAX_ATTEMPTS { "pending" } else { &segment.status }
}

// -- public result types --------------------------------------------------------------------------------------

/// The next segment record that still needs a durable final revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FinalCursor {
    pub segment_id: u64,
    pub log_offset: u64,
}

impl FinalCursor {
    pub fn as_document(&self) -> Value {
        json!({"segment_id": self.segment_id, "log_offset": self.log_offset})
    }
    pub fn from_document(document: &Value) -> Result<Self> {
        let map = document.as_object().ok_or_else(|| corrupt("checkpoint final_cursor is not an object"))?;
        Ok(Self { segment_id: require_int(map, "segment_id", 0)?, log_offset: require_int(map, "log_offset", 0)? })
    }
}

/// Segmentation resume point, mirroring the `end`/`resume` records.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segmentation {
    pub next_segment_id: u64,
    pub resume_sample: u64,
    pub ended_at: Option<u64>,
}

impl Segmentation {
    pub fn as_document(&self) -> Value {
        json!({"next_segment_id": self.next_segment_id, "resume_sample": self.resume_sample, "ended_at": self.ended_at})
    }
    pub fn from_document(document: &Value) -> Result<Self> {
        let map = document.as_object().ok_or_else(|| corrupt("checkpoint segmentation is not an object"))?;
        let ended_at = match map.get("ended_at") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| corrupt("checkpoint ended_at is invalid"))?),
        };
        Ok(Self {
            next_segment_id: require_int(map, "next_segment_id", 0)?,
            resume_sample: require_int(map, "resume_sample", 0)?,
            ended_at,
        })
    }
}

/// Latest-status counts. `pending` includes segments with a non-terminal error revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub r#final: u64,
    pub error: u64,
    pub skipped: u64,
    pub pending: u64,
}

impl Counts {
    pub fn as_document(&self) -> Value {
        json!({"final": self.r#final, "error": self.error, "skipped": self.skipped, "pending": self.pending})
    }
    pub fn from_document(document: &Value) -> Result<Self> {
        let map = document.as_object().ok_or_else(|| corrupt("checkpoint counts is not an object"))?;
        Ok(Self {
            r#final: require_int(map, "final", 0)?,
            error: require_int(map, "error", 0)?,
            skipped: require_int(map, "skipped", 0)?,
            pending: require_int(map, "pending", 0)?,
        })
    }
    fn add(&mut self, status: u8) {
        match status {
            FINAL => self.r#final += 1,
            ERROR => self.error += 1,
            SKIPPED => self.skipped += 1,
            PENDING => self.pending += 1,
            _ => {}
        }
    }
}

fn body_sha256(document: &Doc) -> String {
    let mut body = document.clone();
    body.shift_remove("body_sha256");
    body.shift_remove("prefix_sha256");
    let text = py_dumps(&Value::Object(body), &PyOptions::compact().sorted().unicode());
    fsx::sha256_hex(text.as_bytes())
}

/// The atomic checkpoint hint. `counts` and `transcript_revision` describe only records before
/// `log_offset` when that offset is non-zero. The seals detect corruption; they are not authentication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub generation: u64,
    pub transcript: TranscriptCheckpoint,
    pub log_offset: u64,
    pub final_cursor: Option<FinalCursor>,
    pub segmentation: Segmentation,
    pub transcript_revision: u64,
    pub counts: Counts,
    pub state: String,
    pub reason: Option<String>,
    pub body_sha256: Option<String>,
    pub prefix_sha256: Option<String>,
}

impl Checkpoint {
    pub fn as_document(&self) -> Value {
        let mut document = json!({
            "v": LOG_VERSION,
            "generation": self.generation,
            "transcript": self.transcript.as_document(),
            "log_offset": self.log_offset,
            "final_cursor": self.final_cursor.map(|c| c.as_document()),
            "segmentation": self.segmentation.as_document(),
            "transcript_revision": self.transcript_revision,
            "counts": self.counts.as_document(),
            "state": self.state,
            "reason": self.reason,
        });
        if let Some(seal) = &self.body_sha256 {
            document["body_sha256"] = seal.as_str().into();
        }
        if let Some(seal) = &self.prefix_sha256 {
            document["prefix_sha256"] = seal.as_str().into();
        }
        document
    }

    pub fn from_document(document: &Value) -> Result<Self> {
        let map = document
            .as_object()
            .filter(|m| m.get("v").and_then(Value::as_u64) == Some(LOG_VERSION))
            .ok_or_else(|| corrupt("unsupported transcript checkpoint version"))?;
        let generation = require_int(map, "generation", 0)?;
        let transcript_document = map
            .get("transcript")
            .filter(|v| v.is_object())
            .ok_or_else(|| corrupt("checkpoint transcript state is invalid"))?;
        let transcript = TranscriptCheckpoint::from_document(transcript_document)
            .map_err(|_| corrupt("checkpoint transcript state is invalid"))?;
        if transcript.generation != generation {
            return Err(corrupt("checkpoint generation does not match its transcript"));
        }
        let log_offset = require_int(map, "log_offset", 0)?;
        let final_cursor = match map.get("final_cursor") {
            None | Some(Value::Null) => None,
            Some(v) => Some(FinalCursor::from_document(v)?),
        };
        let segmentation = Segmentation::from_document(
            map.get("segmentation").ok_or_else(|| corrupt("checkpoint segmentation is missing"))?,
        )?;
        let paged = i128::from(transcript.paged_through);
        if i128::from(segmentation.next_segment_id) <= paged {
            return Err(corrupt("checkpoint next_segment_id is at or before its paged boundary"));
        }
        if let Some(cursor) = final_cursor {
            if i128::from(cursor.segment_id) <= paged || cursor.segment_id >= segmentation.next_segment_id {
                return Err(corrupt("checkpoint final_cursor is outside the unpaged range"));
            }
            if cursor.log_offset < log_offset && log_offset > 0 {
                return Err(corrupt("checkpoint final_cursor precedes the log boundary"));
            }
        }
        let transcript_revision = require_int(map, "transcript_revision", 0)?;
        let counts = Counts::from_document(map.get("counts").ok_or_else(|| corrupt("checkpoint counts are missing"))?)?;
        let state = map
            .get("state")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| corrupt("checkpoint transcription state is invalid"))?;
        let reason = match map.get("reason") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str().ok_or_else(|| corrupt("checkpoint reason is invalid"))?.to_owned()),
        };
        let seal = |name: &str| -> Result<Option<String>> {
            match map.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_str()
                    .filter(|s| is_hex(s, 64))
                    .map(|s| Some(s.to_owned()))
                    .ok_or_else(|| corrupt("checkpoint integrity seal is invalid").with("field", name)),
            }
        };
        let body = seal("body_sha256")?;
        let prefix = seal("prefix_sha256")?;
        if body.as_ref().is_some_and(|b| *b != body_sha256(map)) {
            return Err(corrupt("checkpoint body seal does not match its fields"));
        }
        Ok(Self {
            generation,
            transcript,
            log_offset,
            final_cursor,
            segmentation,
            transcript_revision,
            counts,
            state: state.to_owned(),
            reason,
            body_sha256: body,
            prefix_sha256: prefix,
        })
    }
}

/// State a scheduler needs after replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayCursors {
    pub generation: u64,
    pub transcript: TranscriptCheckpoint,
    pub log_offset: u64,
    pub end_offset: u64,
    pub final_cursor: Option<FinalCursor>,
    pub segmentation: Segmentation,
    pub transcript_revision: u64,
    pub counts: Counts,
    /// Aggregates for records before `log_offset` only.
    pub prefix_transcript_revision: u64,
    pub prefix_counts: Counts,
    pub state: Option<String>,
    pub reason: Option<String>,
}

impl ReplayCursors {
    pub fn as_checkpoint(&self, state: impl Into<String>, reason: Option<String>) -> Checkpoint {
        let (revision, counts) = if self.log_offset == 0 {
            (self.transcript_revision, self.counts)
        } else {
            (self.prefix_transcript_revision, self.prefix_counts)
        };
        Checkpoint {
            generation: self.generation,
            transcript: self.transcript.clone(),
            log_offset: self.log_offset,
            final_cursor: self.final_cursor,
            segmentation: self.segmentation,
            transcript_revision: revision,
            counts,
            state: state.into(),
            reason,
            body_sha256: None,
            prefix_sha256: None,
        }
    }
}

/// One bounded page of latest revisions (or pending segment summaries).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub segments: Vec<Value>,
    pub next_after: Option<u64>,
}

/// Which checkpoint `replay` may start from. A hint is only ever trusted after its seals verify.
#[derive(Clone, Debug, Default)]
pub enum Hint {
    #[default]
    Stored,
    Full,
    Given(Box<Checkpoint>),
    Document(Value),
}

/// Insertion-ordered map that forgets its oldest entries.
#[derive(Clone)]
struct Bounded<V> {
    values: HashMap<u64, V>,
    order: VecDeque<u64>,
    limit: usize,
}

impl<V> Bounded<V> {
    fn new(limit: usize) -> Self {
        Self { values: HashMap::new(), order: VecDeque::new(), limit }
    }
    fn get(&self, key: u64) -> Option<&V> {
        self.values.get(&key)
    }
    fn insert(&mut self, key: u64, value: V) {
        if self.values.insert(key, value).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > self.limit {
            if let Some(oldest) = self.order.pop_front() {
                self.values.remove(&oldest);
            }
        }
    }
}

/// Bounded append-time sequence state, rebuilt from the log once per instance.
#[derive(Clone)]
struct AppendState {
    generation: Option<u64>,
    next_segment_id: u64,
    recent: Bounded<Doc>,
    latest: Bounded<Fields>,
}

#[derive(Clone, Copy, Default)]
struct IndexRecord {
    status: u8,
    final_revision: u64,
    highest_revision: u64,
    start: u64,
    end: u64,
    latest_status: u8,
    digest: [u8; 32],
}

const INDEX_SIZE: usize = 66;

/// Sparse temporary per-segment index with O(1) live memory. The file is unlinked immediately and holds no
/// transcript text.
struct DiskIndex {
    file: File,
}

impl DiskIndex {
    fn new(directory: Option<&Path>) -> Result<Self> {
        let directory = directory.map_or_else(std::env::temp_dir, Path::to_path_buf);
        let path = directory.join(format!(".index-{}.tmp", nx_base::ids::token_hex(12)));
        let file = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
        std::fs::remove_file(&path)?;
        Ok(Self { file })
    }

    fn offset(segment_id: u64) -> Result<u64> {
        segment_id
            .checked_mul(INDEX_SIZE as u64)
            .filter(|o| *o < i64::MAX as u64)
            .ok_or_else(|| corrupt("replay segment id exceeds the supported range"))
    }

    fn get(&self, segment_id: u64) -> Result<IndexRecord> {
        let mut data = [0u8; INDEX_SIZE];
        match self.file.read_exact_at(&mut data, Self::offset(segment_id)?) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(IndexRecord::default()),
            Err(e) => return Err(e.into()),
        }
        let number = |at: usize| {
            let mut bytes = [0; 8];
            bytes.copy_from_slice(data.get(at..at + 8).unwrap_or(&[0; 8]));
            u64::from_be_bytes(bytes)
        };
        let mut digest = [0; 32];
        digest.copy_from_slice(&data[34..66]);
        Ok(IndexRecord {
            status: data[0],
            latest_status: data[1],
            final_revision: number(2),
            highest_revision: number(10),
            start: number(18),
            end: number(26),
            digest,
        })
    }

    fn set(&self, segment_id: u64, change: impl FnOnce(&mut IndexRecord)) -> Result<()> {
        let mut record = self.get(segment_id)?;
        change(&mut record);
        let mut data = [0u8; INDEX_SIZE];
        data[0] = record.status;
        data[1] = record.latest_status;
        data[2..10].copy_from_slice(&record.final_revision.to_be_bytes());
        data[10..18].copy_from_slice(&record.highest_revision.to_be_bytes());
        data[18..26].copy_from_slice(&record.start.to_be_bytes());
        data[26..34].copy_from_slice(&record.end.to_be_bytes());
        data[34..66].copy_from_slice(&record.digest);
        Ok(self.file.write_all_at(&data, Self::offset(segment_id)?)?)
    }
}

/// Streams framed records. An unterminated final line is a crash tail and is never parsed.
pub struct Records<'a> {
    log: &'a TranscriptLog,
    file: Option<File>,
    buffer: Vec<u8>,
    consumed: usize,
    line_start: u64,
}

impl Records<'_> {
    fn read_record(&mut self) -> Result<Option<LogRecord>> {
        let Some(file) = self.file.as_mut() else { return Ok(None) };
        let offset = self.line_start;
        let fail = |message: &str| corrupt(message).with("offset", offset);
        loop {
            let pending = self.buffer.get(self.consumed..).unwrap_or_default();
            if let Some(index) = pending.iter().position(|b| *b == b'\n') {
                let raw = pending.get(..index).unwrap_or_default();
                if raw.is_empty() {
                    return Err(fail("empty line in transcript log"));
                }
                if raw.len() > MAX_RECORD_BYTES {
                    return Err(fail("transcript log line is too large"));
                }
                let value: Value = serde_json::from_slice(raw).map_err(|_| fail("invalid JSON in transcript log"))?;
                let Value::Object(document) = value else {
                    return Err(fail("transcript log line is not an object"));
                };
                validate_record(&document)?;
                let end_offset = offset + index as u64 + 1;
                self.consumed += index + 1;
                self.line_start = end_offset;
                return Ok(Some(LogRecord { offset, end_offset, document }));
            }
            if pending.len() > MAX_RECORD_BYTES {
                return Err(fail("transcript log line is too large"));
            }
            self.buffer.drain(..self.consumed);
            self.consumed = 0;
            let length = self.buffer.len();
            self.buffer.resize(length + fsx::READ_BLOCK, 0);
            let read = file.read(self.buffer.get_mut(length..).unwrap_or_default())?;
            self.buffer.truncate(length + read);
            if read == 0 {
                return Ok(None);
            }
        }
    }
}

impl Iterator for Records<'_> {
    type Item = Result<LogRecord>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.read_record() {
            Ok(record) => record.map(Ok),
            Err(e) => {
                if e.kind == ErrorKind::Corrupt {
                    self.log.corrupt.store(true, Ordering::SeqCst);
                }
                self.file = None;
                Some(Err(e))
            }
        }
    }
}

#[derive(Default)]
struct Writer {
    append_state: Option<AppendState>,
    log_entry_durable: bool,
}

type Provider = Box<dyn Fn() -> Result<PathBuf> + Send + Sync>;

/// Durable transcript log for one recording directory. The provider is called on every operation so a
/// deleted recording is observed and never recreated.
pub struct TranscriptLog {
    provider: Provider,
    policy: JoinPolicy,
    writer: Mutex<Writer>,
    corrupt: AtomicBool,
}

/// Replay-time bookkeeping around the bounded transcript.
struct Replay {
    transcript: Transcript,
    status: BTreeMap<u64, u8>,
}

impl Replay {
    fn new(generation: u64) -> Result<Self> {
        let config = TranscriptConfig { generation, max_active_segments: REPLAY_MAX_ACTIVE, ..Default::default() };
        let transcript = Transcript::with_sink(config, Some(Arc::new(|_| Ok(()))))?;
        Ok(Self { transcript, status: BTreeMap::new() })
    }

    fn maybe_page(&mut self, paged: &mut i64) -> Result<()> {
        let ids = self.transcript.active_segment_ids()?;
        if ids.len() < REPLAY_PAGE_THRESHOLD {
            return Ok(());
        }
        let Some(first) = ids.first().copied() else { return Ok(()) };
        let terminal: Vec<u64> = (first..)
            .zip(ids)
            .take_while(|(expected, id)| expected == id && self.status.get(id).is_some_and(|s| *s != PENDING))
            .map(|(_, id)| id)
            .collect();
        if terminal.len() <= REPLAY_KEEP {
            return Ok(());
        }
        let target = terminal.get(terminal.len() - REPLAY_KEEP - 1).copied().unwrap_or(first);
        if self.transcript.page_out_through(target).is_ok() {
            *paged = self.transcript.paged_through()?;
            self.status.retain(|id, _| i128::from(*id) > i128::from(*paged));
        }
        Ok(())
    }

    fn reserve_or_fail(&mut self, paged: &mut i64, segment_id: u64, revision: u64) -> Result<()> {
        let fail = |reason: String| {
            corrupt("replay could not restore a revision floor").with("segment_id", segment_id).with("reason", reason)
        };
        match self.transcript.reserve_through(segment_id, revision) {
            Ok(_) => Ok(()),
            Err(e) if e.code == "segment_paged_out" => Ok(()),
            Err(e) if e.code == "active_segments_full" => {
                self.maybe_page(paged)?;
                self.transcript.reserve_through(segment_id, revision).map(drop).map_err(|e| fail(e.code))
            }
            Err(e) => Err(fail(e.code)),
        }
    }

    fn duplicate_in_history(&self, segment: &TranscriptSegment) -> Result<bool> {
        for document in self.transcript.history_documents()? {
            if document["segment_id"].as_u64() == Some(segment.segment_id)
                && document["revision"].as_u64() == Some(segment.revision)
            {
                return Ok(TranscriptSegment::from_document(&document).is_ok_and(|s| fields(&s) == fields(segment)));
            }
        }
        Ok(false)
    }
}

struct Summary {
    counts: Counts,
    prefix_counts: Counts,
    transcript_revision: u64,
    prefix_transcript_revision: u64,
    next_segment_id: u64,
    resume_sample: u64,
    ended_at: Option<u64>,
    pending_id: Option<u64>,
    tail_offset: u64,
    pending_offset: Option<u64>,
}

fn generation_changed(expected: u64, actual: Option<&Value>) -> RecorderError {
    corrupt("transcript record generation changed")
        .with("expected", expected)
        .with("actual", actual.cloned().unwrap_or(Value::Null))
}

/// Check one record against the log's generation, adopting it from the first record.
fn same_generation(current: &mut Option<u64>, document: &Doc) -> Result<()> {
    match (*current, document.get("generation")) {
        (None, Some(v)) => *current = v.as_u64(),
        (None, None) => return Err(corrupt("transcript log has no generation")),
        (Some(g), Some(v)) if v.as_u64() != Some(g) => return Err(generation_changed(g, Some(v))),
        _ => {}
    }
    Ok(())
}

/// Segment ids are dense; a repeated record must be identical to the earlier one.
fn dense(expected: u64, actual: u64) -> RecorderError {
    corrupt("transcript segment ids are not dense").with("expected", expected).with("actual", actual)
}

impl TranscriptLog {
    pub fn with_provider(
        provider: impl Fn() -> Result<PathBuf> + Send + Sync + 'static,
        policy: Option<JoinPolicy>,
    ) -> Self {
        Self {
            provider: Box::new(provider),
            policy: policy.unwrap_or_default(),
            writer: Mutex::default(),
            corrupt: AtomicBool::new(false),
        }
    }

    /// A log at a fixed transcript directory.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        Self::with_provider(move || Ok(directory.clone()), None)
    }

    fn lock(&self) -> MutexGuard<'_, Writer> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn directory(&self) -> Result<PathBuf> {
        (self.provider)()
    }

    fn existing_directory(&self) -> Result<Option<PathBuf>> {
        let path = self.directory()?;
        if private_dir(&path, true)? {
            return Ok(Some(path));
        }
        let parent = path.parent().unwrap_or(Path::new("."));
        if !private_dir(parent, true)? {
            return Err(RecorderError::not_found(
                "recording_not_found",
                format!("recording directory is gone: {}", parent.display()),
            ));
        }
        Ok(None)
    }

    fn open_log(&self, options: &mut OpenOptions) -> Result<Option<(PathBuf, File)>> {
        let Some(directory) = self.existing_directory()? else { return Ok(None) };
        let path = directory.join(LOG_NAME);
        Ok(open_private(&path, options, false)?.map(|file| (path, file)))
    }

    fn records(&self, start: u64, truncate_tail: bool) -> Result<Records<'_>> {
        let empty = |file| Records { log: self, file, buffer: Vec::new(), consumed: 0, line_start: start };
        let Some((path, mut file)) = self.open_log(OpenOptions::new().read(true).write(truncate_tail))? else {
            if start > 0 {
                return Err(invalid("log offset points past a missing log").with("offset", start));
            }
            return Ok(empty(None));
        };
        let past =
            |size: u64| invalid("log offset is past the end of the log").with("offset", start).with("size", size);
        let size = size_of(&file)?;
        if start > size {
            return Err(past(size));
        }
        if start > 0 && byte_at(&file, start - 1)? != b'\n' {
            return Err(invalid("log offset is not at a record boundary").with("offset", start));
        }
        if truncate_tail {
            truncate_partial_tail(&file, &path)?;
        }
        let size = size_of(&file)?;
        if start > size {
            return Err(past(size));
        }
        file.seek(SeekFrom::Start(start))?;
        Ok(empty(Some(file)))
    }

    // -- append --------------------------------------------------------------------------------------------

    /// Append one record or a batch (an array) atomically and durably; return the new byte offset.
    ///
    /// Everything is validated against the durable sequence before the file is opened. Exact duplicate
    /// records stay accepted, preserving at-least-once delivery.
    pub fn append(&self, records: impl Into<Value>) -> Result<u64> {
        let batch = match records.into() {
            Value::Array(items) => items,
            one => vec![one],
        };
        if batch.is_empty() {
            return self.log_size();
        }
        let wrap = |e: RecorderError| {
            if e.kind != ErrorKind::Corrupt {
                return e;
            }
            let mut out = invalid("invalid transcript record").with("detail", e.message);
            out.details.extend(*e.details);
            out
        };
        let mut framed = Vec::with_capacity(batch.len());
        let mut encoded = Vec::new();
        for record in batch {
            let Value::Object(mut record) = record else {
                return Err(wrap(corrupt("transcript log line is not an object")));
            };
            record.entry("v").or_insert_with(|| LOG_VERSION.into());
            encoded.extend(encode_record(&record).map_err(wrap)?);
            framed.push(record);
        }
        let mut writer = self.lock();
        if self.corrupt.load(Ordering::SeqCst) {
            return Err(
                corrupt("transcript log is corrupt; no new records are appended").with("reason", "transcript_corrupt")
            );
        }
        let before = self.log_size()?;
        if writer.append_state.is_none() {
            writer.append_state = Some(self.load_append_state()?);
        }
        let Some(state) = writer.append_state.as_ref() else {
            return Err(invalid("transcript append state is unavailable"));
        };
        let next_state = self.validate_append_sequence(state, &framed, before)?;
        let directory = self.directory()?;
        ensure_private_dir(&directory)?;
        let path = directory.join(LOG_NAME);
        let existed = fsx::lstat(&path)?.is_some();
        let Some(mut file) = open_private(&path, OpenOptions::new().read(true).append(true).create(true), true)? else {
            return Err(invalid("transcript log could not be opened"));
        };
        let written = (|| -> Result<u64> {
            truncate_partial_tail(&file, &path)?;
            let start = size_of(&file)?;
            fsx::fault("append", &path)?;
            file.write_all(&encoded)?;
            fsx::fsync_file(&file, &path)?;
            // Without the directory entry the contents can survive while the name is lost in a crash.
            if !existed || !writer.log_entry_durable {
                fsx::fsync_dir(&directory)?;
                writer.log_entry_durable = true;
            }
            Ok(start + encoded.len() as u64)
        })();
        match written {
            Ok(offset) => {
                writer.append_state = Some(next_state);
                Ok(offset)
            }
            Err(e) => {
                writer.append_state = None;
                writer.log_entry_durable = false;
                Err(e)
            }
        }
    }

    fn load_append_state(&self) -> Result<AppendState> {
        let mut generation = None;
        let mut expected = 0;
        let mut recent = Bounded::new(RECENT_SEGMENTS);
        let mut latest: Bounded<Fields> = Bounded::new(MAX_PAGED_REVISIONS);
        for record in self.records(0, true)? {
            let record = record?;
            let document = &record.document;
            match generation {
                None => generation = Some(int(document, "generation")),
                Some(g) if document.get("generation").is_some_and(|v| v.as_u64() != Some(g)) => {
                    return Err(generation_changed(g, document.get("generation")));
                }
                Some(_) => {}
            }
            let segment_id = int(document, "segment_id");
            match record.kind() {
                "seg" => {
                    if segment_id < expected {
                        if !recent.get(segment_id).is_some_and(|p| segments_equal(p, document)) {
                            return Err(
                                corrupt("conflicting transcript segment records").with("segment_id", segment_id)
                            );
                        }
                        continue;
                    }
                    if segment_id > expected {
                        return Err(dense(expected, segment_id));
                    }
                    expected = segment_id + 1;
                    recent.insert(segment_id, record.document);
                }
                "rev" => {
                    if segment_id >= expected {
                        return Err(corrupt("durable revision has no segment record").with("segment_id", segment_id));
                    }
                    let current = fields(&validate_segment_document(document)?);
                    let previous = match latest.get(segment_id) {
                        Some(p) => Some(p.clone()),
                        None => self.latest_revision_before(segment_id, record.offset)?,
                    };
                    if let Some(previous) = previous {
                        if current.revision < previous.revision {
                            // Skipping without this check would let a forged stale line pass.
                            let earlier = self.revision_before(segment_id, current.revision, record.offset)?;
                            if earlier.as_ref() != Some(&current) {
                                return Err(corrupt("stale transcript revision conflicts with the durable log")
                                    .with("segment_id", segment_id)
                                    .with("revision", current.revision));
                            }
                            continue;
                        }
                        if current.revision == previous.revision {
                            if current != previous {
                                return Err(corrupt("conflicting transcript revisions").with("segment_id", segment_id));
                            }
                            continue;
                        }
                        if let Some(reason) = validate_transition(&previous, &current) {
                            return Err(corrupt("transcript revision is not a legal durable transition")
                                .with("segment_id", segment_id)
                                .with("revision", current.revision)
                                .with("reason", reason));
                        }
                    }
                    latest.insert(segment_id, current);
                }
                _ => {}
            }
        }
        Ok(AppendState { generation, next_segment_id: expected, recent, latest })
    }

    fn revision_before(&self, segment_id: u64, revision: u64, before: u64) -> Result<Option<Fields>> {
        let mut found: Option<Fields> = None;
        for record in self.records(0, false)? {
            let record = record?;
            if record.offset >= before {
                break;
            }
            if record.kind() != "rev" || int(&record.document, "segment_id") != segment_id {
                continue;
            }
            let segment = validate_segment_document(&record.document)?;
            if segment.revision != revision {
                continue;
            }
            let current = fields(&segment);
            if found.as_ref().is_some_and(|f| *f != current) {
                return Err(corrupt("conflicting transcript revisions")
                    .with("segment_id", segment_id)
                    .with("revision", revision));
            }
            found = Some(current);
        }
        Ok(found)
    }

    /// The latest accepted revision for one segment before `before`, with O(1) memory.
    fn latest_revision_before(&self, segment_id: u64, before: u64) -> Result<Option<Fields>> {
        let mut latest: Option<Fields> = None;
        for record in self.records(0, false)? {
            let record = record?;
            if record.offset >= before {
                break;
            }
            if record.kind() != "rev" || int(&record.document, "segment_id") != segment_id {
                continue;
            }
            let current = fields(&validate_segment_document(&record.document)?);
            match &latest {
                Some(l) if current.revision < l.revision => {}
                Some(l) if current.revision == l.revision => {
                    if current != *l {
                        return Err(corrupt("conflicting transcript revisions")
                            .with("segment_id", segment_id)
                            .with("revision", current.revision));
                    }
                }
                _ => latest = Some(current),
            }
        }
        Ok(latest)
    }

    fn segment_before(&self, segment_id: u64, before: u64) -> Result<Option<Doc>> {
        let mut found: Option<Doc> = None;
        for record in self.records(0, false)? {
            let record = record?;
            if record.offset >= before {
                break;
            }
            if record.kind() != "seg" || int(&record.document, "segment_id") != segment_id {
                continue;
            }
            if found.as_ref().is_some_and(|f| !segments_equal(f, &record.document)) {
                return Err(corrupt("conflicting transcript segment records").with("segment_id", segment_id));
            }
            found = Some(record.document);
        }
        Ok(found)
    }

    fn validate_append_sequence(&self, state: &AppendState, batch: &[Doc], before: u64) -> Result<AppendState> {
        let mut next = state.clone();
        let mut batch_history: HashMap<(u64, u64), Fields> = HashMap::new();
        for document in batch {
            match next.generation {
                None => next.generation = Some(int(document, "generation")),
                Some(g) if document.get("generation").is_some_and(|v| v.as_u64() != Some(g)) => {
                    return Err(invalid("transcript record generation does not match the log")
                        .with("expected", g)
                        .with("actual", int(document, "generation")));
                }
                Some(_) => {}
            }
            let segment_id = int(document, "segment_id");
            match kind(document) {
                "seg" => {
                    if segment_id == next.next_segment_id {
                        next.next_segment_id += 1;
                        next.recent.insert(segment_id, document.clone());
                    } else if segment_id < next.next_segment_id {
                        let previous = match next.recent.get(segment_id) {
                            Some(p) => Some(p.clone()),
                            None => self.segment_before(segment_id, before)?,
                        };
                        if !previous.is_some_and(|p| segments_equal(&p, document)) {
                            return Err(invalid("transcript segment conflicts with the durable sequence")
                                .with("segment_id", segment_id));
                        }
                    } else {
                        return Err(invalid("transcript segment ids must be dense")
                            .with("expected", next.next_segment_id)
                            .with("actual", segment_id));
                    }
                }
                "rev" => {
                    if segment_id >= next.next_segment_id {
                        return Err(
                            invalid("transcript revision has no durable segment record").with("segment_id", segment_id)
                        );
                    }
                    let current = fields(&validate_segment_document(document)?);
                    let revision = current.revision;
                    let previous = match next.latest.get(segment_id) {
                        Some(p) => Some(p.clone()),
                        None => self.latest_revision_before(segment_id, before)?,
                    };
                    let conflict =
                        |message: &str| invalid(message).with("segment_id", segment_id).with("revision", revision);
                    if let Some(previous) = previous {
                        if revision < previous.revision {
                            // At-least-once delivery may repeat an older revision, but only an exact one.
                            let known = match batch_history.get(&(segment_id, revision)) {
                                Some(k) => Some(k.clone()),
                                None => self.revision_before(segment_id, revision, before)?,
                            };
                            if known.as_ref() != Some(&current) {
                                return Err(conflict("transcript revision is older than the durable revision"));
                            }
                            continue;
                        }
                        if revision == previous.revision {
                            if current != previous {
                                return Err(conflict("transcript revision conflicts with the durable revision"));
                            }
                            continue;
                        }
                        if let Some(reason) = validate_transition(&previous, &current) {
                            return Err(conflict("transcript revision is not a legal durable transition")
                                .with("reason", reason));
                        }
                    }
                    batch_history.insert((segment_id, revision), current.clone());
                    next.latest.insert(segment_id, current);
                }
                _ => {}
            }
        }
        Ok(next)
    }

    fn log_size(&self) -> Result<u64> {
        match self.open_log(OpenOptions::new().read(true))? {
            Some((_, file)) => size_of(&file),
            None => Ok(0),
        }
    }

    // -- checkpoint ----------------------------------------------------------------------------------------

    /// Read and validate `checkpoint.json`; missing is `None`, malformed is corruption.
    pub fn read_checkpoint(&self) -> Result<Option<Checkpoint>> {
        let Some(directory) = self.existing_directory()? else { return Ok(None) };
        let Some(mut file) = open_private(&directory.join(CHECKPOINT_NAME), OpenOptions::new().read(true), false)?
        else {
            return Ok(None);
        };
        let data = fsx::read_limited(&mut file, MAX_CHECKPOINT_BYTES)?
            .ok_or_else(|| corrupt("transcript file is too large"))?;
        let document: Value =
            serde_json::from_slice(&data).map_err(|_| corrupt("invalid JSON in transcript checkpoint"))?;
        Checkpoint::from_document(&document).map(Some)
    }

    fn prefix_sha256(&self, offset: u64) -> Result<String> {
        let mut digest = Sha256::new();
        if offset > 0 {
            let missing = || invalid("checkpoint prefix is missing");
            let (_, mut file) = self.open_log(OpenOptions::new().read(true))?.ok_or_else(missing)?;
            if size_of(&file)? < offset {
                return Err(invalid("checkpoint prefix is past the end of the log"));
            }
            if byte_at(&file, offset - 1)? != b'\n' {
                return Err(invalid("checkpoint prefix is not at a record boundary"));
            }
            file.seek(SeekFrom::Start(0))?;
            let mut remaining = offset;
            let mut block = vec![0; fsx::READ_BLOCK];
            while remaining > 0 {
                let want = remaining.min(fsx::READ_BLOCK as u64) as usize;
                let read = file.read(block.get_mut(..want).unwrap_or_default())?;
                if read == 0 {
                    return Err(invalid("checkpoint prefix is shorter than expected"));
                }
                digest.update(block.get(..read).unwrap_or_default());
                remaining -= read as u64;
            }
        }
        Ok(fsx::hex(&digest.finalize()))
    }

    /// Atomically write a sealed checkpoint (temp + fsync + rename + directory fsync).
    pub fn write_checkpoint(&self, checkpoint: &Checkpoint) -> Result<()> {
        let _guard = self.lock();
        let mut value = checkpoint.clone();
        value.body_sha256 = None;
        value.prefix_sha256 = None;
        let mut document = value.as_document();
        document["prefix_sha256"] = self.prefix_sha256(value.log_offset)?.into();
        let seal = document.as_object().map(body_sha256).unwrap_or_default();
        document["body_sha256"] = seal.into();
        let data = canonical_line(&document);
        if data.len() > MAX_CHECKPOINT_BYTES {
            return Err(invalid("transcript checkpoint is too large"));
        }
        let directory = self.directory()?;
        ensure_private_dir(&directory)?;
        let temporary =
            directory.join(format!(".{CHECKPOINT_NAME}.{}.{}.tmp", std::process::id(), nx_base::ids::token_hex(16)));
        let result = fsx::write_new(&temporary, &data)
            .and_then(|()| fsx::rename(&temporary, &directory.join(CHECKPOINT_NAME)))
            .and_then(|()| fsx::fsync_dir(&directory));
        fsx::unlink_quietly(&temporary);
        result
    }

    /// `write_checkpoint` for a checkpoint held as JSON.
    pub fn write_checkpoint_document(&self, document: &Value) -> Result<()> {
        self.write_checkpoint(&Checkpoint::from_document(document)?)
    }

    // -- replay --------------------------------------------------------------------------------------------

    fn checkpoint_hint(&self, hint: Hint) -> Result<Option<Checkpoint>> {
        let value = match hint {
            Hint::Full => None,
            Hint::Stored => match self.read_checkpoint() {
                Err(e) if e.kind == ErrorKind::Corrupt => None,
                other => other?,
            },
            Hint::Given(value) => Some(*value),
            Hint::Document(document) => Checkpoint::from_document(&document).ok(),
        };
        Ok(value.filter(|v| {
            v.log_offset > 0
                && v.transcript.paged_through >= 0
                && v.body_sha256.is_some()
                && v.prefix_sha256.is_some()
                && self.prefix_sha256(v.log_offset).ok() == v.prefix_sha256
        }))
    }

    /// Replay the log into a bounded transcript and return the scheduler cursors. A hint that is malformed,
    /// stale, altered or inconsistent falls back to a full replay.
    pub fn replay(&self, hint: Hint) -> Result<(Transcript, ReplayCursors)> {
        let _guard = self.lock();
        let mut hint = self.checkpoint_hint(hint)?;
        let mut start = hint.as_ref().map_or(0, |h| h.log_offset);
        let mut records = self.records(start, true)?;
        let mut first = records.next().transpose()?;
        let mut replay = None;
        if let Some(h) = &hint {
            let usable = first.as_ref().is_none_or(|first| {
                first.document.get("generation").is_none_or(|g| g.as_u64() == Some(h.generation))
                    && (matches!(first.kind(), "end" | "resume")
                        || (first.kind() == "seg"
                            && i128::from(int(&first.document, "segment_id"))
                                == i128::from(h.transcript.paged_through) + 1))
            });
            if usable {
                let candidate = Replay::new(h.generation)?;
                // Structurally valid but inconsistent with its own transcript state: not usable.
                if candidate.transcript.restore_checkpoint(&h.transcript).is_ok() {
                    replay = Some(candidate);
                }
            }
            if replay.is_none() {
                hint = None;
                start = 0;
                records = self.records(0, true)?;
                first = records.next().transpose()?;
            }
        }
        let generation = match &hint {
            Some(h) => h.generation,
            None => first.as_ref().map_or(0, |f| int(&f.document, "generation")),
        };
        let mut replay = match replay {
            Some(replay) => replay,
            None => Replay::new(generation)?,
        };
        let mut paged = hint.as_ref().map_or(-1, |h| h.transcript.paged_through);
        let directory = self.existing_directory()?;
        let index = DiskIndex::new(directory.as_deref())?;
        let highest = DiskIndex::new(directory.as_deref())?;
        let mut expected = u64::try_from(i128::from(paged) + 1).unwrap_or(0);
        let mut recent: Bounded<Doc> = Bounded::new(RECENT_SEGMENTS);
        let mut end_offset = start;
        if start > 0 {
            // Seed revision watermarks from the sealed prefix, so a paged late retry needs one bounded
            // disk lookup.
            let mut seeded_expected = 0;
            for record in self.records(0, false)? {
                let record = record?;
                if record.offset >= start {
                    break;
                }
                let segment_id = int(&record.document, "segment_id");
                match record.kind() {
                    "seg" => {
                        if segment_id > seeded_expected {
                            return Err(dense(seeded_expected, segment_id));
                        }
                        seeded_expected = seeded_expected.max(segment_id + 1);
                    }
                    "rev" => {
                        let revision = validate_segment_document(&record.document)?.revision;
                        if revision > highest.get(segment_id)?.highest_revision {
                            highest.set(segment_id, |r| r.highest_revision = revision)?;
                        }
                    }
                    _ => {}
                }
            }
        }

        for record in first.map(Ok).into_iter().chain(records) {
            let record = record?;
            let document = &record.document;
            if document.get("generation").is_some_and(|g| g.as_u64() != Some(generation)) {
                return Err(generation_changed(generation, document.get("generation")));
            }
            end_offset = record.end_offset;
            let segment_id = int(document, "segment_id");
            match record.kind() {
                "seg" => {
                    if segment_id < expected {
                        let previous = match recent.get(segment_id) {
                            Some(p) => Some(p.clone()),
                            None => self.segment_before(segment_id, record.offset)?,
                        };
                        if !previous.is_some_and(|p| segments_equal(&p, document)) {
                            return Err(
                                corrupt("duplicate or out-of-order transcript segment").with("segment_id", segment_id)
                            );
                        }
                        continue;
                    }
                    if segment_id > expected {
                        return Err(dense(expected, segment_id));
                    }
                    expected = segment_id + 1;
                    let floor = int(document, "final_revision");
                    index.set(segment_id, |r| r.final_revision = floor)?;
                    recent.insert(segment_id, record.document);
                }
                "rev" => {
                    let segment = validate_segment_document(document)?;
                    let current = fields(&segment);
                    let revision = segment.revision;
                    let top = highest.get(segment_id)?.highest_revision;
                    if revision > top {
                        highest.set(segment_id, |r| r.highest_revision = revision)?;
                    }
                    let conflict =
                        |message: &str| corrupt(message).with("segment_id", segment_id).with("revision", revision);
                    if i128::from(segment_id) <= i128::from(paged) {
                        // A late retranscription of an already-paged segment.
                        let missing =
                            || corrupt("paged revision has no earlier durable revision").with("segment_id", segment_id);
                        if top == 0 {
                            return Err(missing());
                        }
                        if revision <= top {
                            if self.revision_before(segment_id, revision, record.offset)?.as_ref() != Some(&current) {
                                return Err(conflict(if revision < top {
                                    "stale paged revision conflicts with the durable log"
                                } else {
                                    "conflicting paged retranscription revisions"
                                }));
                            }
                        } else if current.token.is_none() {
                            let previous =
                                self.latest_revision_before(segment_id, record.offset)?.ok_or_else(missing)?;
                            if let Some(reason) = validate_transition(&previous, &current) {
                                return Err(
                                    conflict("paged retranscription is not a legal transition").with("reason", reason)
                                );
                            }
                        }
                        continue;
                    }
                    if segment_id >= expected {
                        return Err(corrupt("durable revision has no segment record").with("segment_id", segment_id));
                    }
                    let floor = index.get(segment_id)?.final_revision;
                    if floor > 0 {
                        replay.reserve_or_fail(&mut paged, segment_id, floor)?;
                    }
                    if let Some(token) = &segment.retranscription_token
                        && !replay.duplicate_in_history(&segment)?
                    {
                        replay.transcript.arm_retranscription(segment_id, token)?;
                    }
                    let mut outcome = replay.transcript.apply(segment.clone())?;
                    if !outcome.accepted && outcome.reason == "active_segments_full" {
                        replay.maybe_page(&mut paged)?;
                        outcome = replay.transcript.apply(segment.clone())?;
                    }
                    if outcome.accepted {
                        replay.status.insert(segment_id, status_code(terminal_status(&segment)));
                        if outcome.reason != "duplicate" {
                            replay.maybe_page(&mut paged)?;
                        }
                    } else if outcome.reason == "stale_revision" {
                        if self.revision_before(segment_id, revision, record.offset)?.as_ref() != Some(&current) {
                            return Err(conflict("stale revision conflicts with the durable log"));
                        }
                    } else if outcome.reason != "duplicate" {
                        return Err(
                            conflict("durable revision was rejected during replay").with("reason", outcome.reason)
                        );
                    }
                }
                _ => {}
            }
        }

        paged = replay.transcript.paged_through()?;
        let summary = self.summary(paged, end_offset)?;
        let mut final_cursor = None;
        if let Some(pending) = summary.pending_id {
            let floor = index.get(pending)?.final_revision;
            if floor > 0 {
                match replay.reserve_or_fail(&mut paged, pending, floor) {
                    // Blocked by a full active set of later segments; re-reserved on dequeue.
                    Err(e) if e.kind == ErrorKind::Corrupt => {}
                    other => other?,
                }
            }
            final_cursor =
                Some(FinalCursor { segment_id: pending, log_offset: summary.pending_offset.unwrap_or(end_offset) });
        }
        let cursors = ReplayCursors {
            generation,
            transcript: replay.transcript.checkpoint()?,
            log_offset: summary.tail_offset,
            end_offset,
            final_cursor,
            segmentation: Segmentation {
                next_segment_id: summary.next_segment_id,
                resume_sample: summary.resume_sample,
                ended_at: summary.ended_at,
            },
            transcript_revision: summary.transcript_revision,
            counts: summary.counts,
            prefix_transcript_revision: summary.prefix_transcript_revision,
            prefix_counts: summary.prefix_counts,
            state: hint.as_ref().map(|h| h.state.clone()),
            reason: hint.and_then(|h| h.reason),
        };
        Ok((replay.transcript, cursors))
    }

    /// Authoritative cursors with O(1) live memory. Prefix counts describe the latest statuses of paged
    /// segments, which is what a tail replay must seed.
    fn summary(&self, paged: i64, end_offset: u64) -> Result<Summary> {
        let directory = self.existing_directory()?;
        let status = DiskIndex::new(directory.as_deref())?;
        let highest = DiskIndex::new(directory.as_deref())?;
        let mut generation = None;
        let mut expected = 0;
        let mut ended_at = None;
        let mut resume_sample = 0;
        let mut revision = 0;
        let mut prefix_revision = 0;
        let mut tail = None;
        for record in self.records(0, false)? {
            let record = record?;
            let document = &record.document;
            same_generation(&mut generation, document)?;
            let segment_id = int(document, "segment_id");
            match record.kind() {
                "seg" => {
                    if segment_id < expected {
                        continue;
                    }
                    if segment_id > expected {
                        return Err(dense(expected, segment_id));
                    }
                    expected = segment_id + 1;
                    status.set(segment_id, |r| r.status = PENDING)?;
                    if tail.is_none() && i128::from(segment_id) == i128::from(paged) + 1 {
                        tail = Some(record.offset);
                        prefix_revision = revision;
                    }
                }
                "rev" => {
                    if segment_id >= expected {
                        return Err(corrupt("durable revision has no segment record").with("segment_id", segment_id));
                    }
                    let segment = validate_segment_document(document)?;
                    // Equal/stale revisions are duplicates and never change the latest status.
                    if segment.revision > highest.get(segment_id)?.highest_revision {
                        highest.set(segment_id, |r| r.highest_revision = segment.revision)?;
                        let code = status_code(terminal_status(&segment));
                        status.set(segment_id, |r| r.status = code)?;
                        revision += 1;
                        if tail.is_none() {
                            prefix_revision += 1;
                        }
                    }
                }
                "end" => {
                    resume_sample = int(document, "end_sample");
                    ended_at = Some(resume_sample);
                }
                "resume" => {
                    resume_sample = int(document, "from_sample");
                    ended_at = None;
                }
                _ => {}
            }
        }
        if tail.is_none() {
            prefix_revision = revision;
        }
        let mut counts = Counts::default();
        let mut prefix_counts = Counts::default();
        let mut pending_id = None;
        for segment_id in 0..expected {
            let code = status.get(segment_id)?.status;
            counts.add(code);
            if i128::from(segment_id) <= i128::from(paged) {
                prefix_counts.add(code);
            } else if code == PENDING && pending_id.is_none() {
                pending_id = Some(segment_id);
            }
        }
        let mut pending_offset = None;
        if let Some(pending) = pending_id {
            for record in self.records(0, false)? {
                let record = record?;
                if record.kind() == "seg" && int(&record.document, "segment_id") == pending {
                    pending_offset = Some(record.offset);
                    break;
                }
            }
        }
        Ok(Summary {
            counts,
            prefix_counts,
            transcript_revision: revision,
            prefix_transcript_revision: prefix_revision,
            next_segment_id: expected,
            resume_sample,
            ended_at,
            pending_id,
            tail_offset: tail.unwrap_or(end_offset),
            pending_offset,
        })
    }

    // -- cursor iteration and paging -----------------------------------------------------------------------

    /// Stream `seg` records (with byte offsets) from `from_offset`.
    pub fn iter_seg(&self, from_offset: u64) -> Result<impl Iterator<Item = Result<LogRecord>> + '_> {
        Ok(self.records(from_offset, false)?.filter(|r| r.as_ref().map_or(true, |r| r.kind() == "seg")))
    }

    /// At most `limit` latest revisions after `after` (dense ids, window `after+1..after+limit`). A segment
    /// without a revision is returned as pending.
    pub fn read_page(&self, after: i64, limit: u64) -> Result<Page> {
        if after < -1 {
            return Err(invalid("after must be an integer of at least -1"));
        }
        if !(1..=MAX_PAGE_LIMIT).contains(&limit) {
            return Err(invalid(&format!("limit must be between 1 and {MAX_PAGE_LIMIT}")));
        }
        let low = u64::try_from(i128::from(after) + 1).unwrap_or(0);
        let high = u64::try_from(i128::from(after) + i128::from(limit)).unwrap_or(u64::MAX);
        let anchor = u64::try_from(after).ok();
        let in_window = |id: u64| (low..=high).contains(&id) || anchor == Some(id);
        let mut latest: HashMap<u64, Doc> = HashMap::new();
        let mut segments: HashMap<u64, Doc> = HashMap::new();
        let mut expected = 0;
        let mut generation = None;
        let directory = self.existing_directory()?;
        let index = DiskIndex::new(directory.as_deref())?;
        {
            let _guard = self.lock();
            for record in self.records(0, false)? {
                let record = record?;
                let document = &record.document;
                same_generation(&mut generation, document)?;
                let segment_id = int(document, "segment_id");
                match record.kind() {
                    "seg" => {
                        if segment_id < expected {
                            let existing = match segments.get(&segment_id) {
                                Some(e) => Some(e.clone()),
                                None => self.segment_before(segment_id, record.offset)?,
                            };
                            if !existing.is_some_and(|e| segments_equal(&e, document)) {
                                return Err(
                                    corrupt("conflicting transcript segment records").with("segment_id", segment_id)
                                );
                            }
                            continue;
                        }
                        if segment_id > expected {
                            return Err(dense(expected, segment_id));
                        }
                        expected = segment_id + 1;
                        if in_window(segment_id) {
                            segments.insert(segment_id, record.document);
                        }
                    }
                    "rev" => {
                        if segment_id >= expected {
                            return Err(
                                corrupt("durable revision has no segment record").with("segment_id", segment_id)
                            );
                        }
                        let incoming = validate_segment_document(document)?;
                        let revision = incoming.revision;
                        let conflict =
                            |message: &str| corrupt(message).with("segment_id", segment_id).with("revision", revision);
                        let seen = index.get(segment_id)?;
                        if revision > seen.highest_revision {
                            if seen.highest_revision > 0 && incoming.retranscription_token.is_none() {
                                let reason = if incoming.start != seen.start || incoming.end < seen.end {
                                    Some("boundary_regression")
                                } else if seen.latest_status == FINAL
                                    && !(incoming.status == "final"
                                        && incoming.end == seen.end
                                        && raw_digest(&incoming.raw_text) == seen.digest)
                                {
                                    Some("final_immutable")
                                } else {
                                    None
                                };
                                if let Some(reason) = reason {
                                    return Err(conflict("transcript revision is not a legal durable transition")
                                        .with("reason", reason));
                                }
                            }
                            index.set(segment_id, |r| {
                                r.highest_revision = revision;
                                r.start = incoming.start;
                                r.end = incoming.end;
                                r.latest_status = status_code(&incoming.status);
                                r.digest = raw_digest(&incoming.raw_text);
                            })?;
                            if in_window(segment_id) {
                                latest.insert(segment_id, record.document);
                            }
                            continue;
                        }
                        // A duplicate is tolerated only when the exact earlier record is identical.
                        if self.revision_before(segment_id, revision, record.offset)?.as_ref()
                            != Some(&fields(&incoming))
                        {
                            return Err(conflict("conflicting transcript revision"));
                        }
                        if revision == seen.highest_revision && in_window(segment_id) {
                            latest.entry(segment_id).or_insert(record.document);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut output: Vec<Value> = Vec::new();
        let mut previous: Option<Doc> = anchor.and_then(|a| latest.get(&a).cloned());
        for segment_id in low..=high.min(expected.saturating_sub(1)) {
            if segment_id >= expected {
                break;
            }
            if let Some(document) = latest.get(&segment_id) {
                let mut result = document.clone();
                let text = |d: &Doc| d.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
                if let Some(previous) = &previous {
                    let (before, now) = (text(previous), text(&result));
                    if !before.is_empty() && !now.is_empty() {
                        let window = result.get("window_start").and_then(Value::as_u64);
                        let overlap = window.unwrap_or(int(&result, "start")) < int(previous, "end");
                        let joined = join_boundary(&before, &now, overlap, Some(&self.policy));
                        result.insert("uncertain_join".into(), joined.uncertain.into());
                        result.insert("join".into(), joined.reason.into());
                    }
                }
                output.push(Value::Object(result.clone()));
                previous = Some(result);
            } else if let Some(segment) = segments.get(&segment_id) {
                output.push(json!({
                    "segment_id": segment_id,
                    "status": "pending",
                    "start": int(segment, "start"),
                    "end": int(segment, "end"),
                }));
                previous = None;
            } else {
                previous = None;
            }
        }
        let next_after = output.last().and_then(|v| v["segment_id"].as_u64());
        Ok(Page { segments: output, next_after })
    }

    // -- exports -------------------------------------------------------------------------------------------

    fn ended_at(&self) -> Result<Option<u64>> {
        let mut ended = None;
        for record in self.records(0, false)? {
            let record = record?;
            match record.kind() {
                "end" => ended = Some(int(&record.document, "end_sample")),
                "resume" => ended = None,
                _ => {}
            }
        }
        Ok(ended)
    }

    fn pages(&self) -> Pages<'_> {
        Pages { log: self, after: -1, done: false }
    }

    /// Canonical text in segment order, as fragments with bounded memory.
    pub fn export_txt<'a>(&'a self, separator: &'a str) -> impl Iterator<Item = Result<String>> + 'a {
        let mut first = true;
        self.pages().flat_map(move |page| {
            let mut out = Vec::new();
            match page {
                Err(e) => out.push(Err(e)),
                Ok(documents) => {
                    for document in documents {
                        let text = document["text"].as_str().unwrap_or("");
                        if document["status"] == "skipped" || text.is_empty() {
                            continue;
                        }
                        if !first {
                            out.push(Ok(separator.to_owned()));
                        }
                        first = false;
                        out.push(Ok(text.to_owned()));
                    }
                }
            }
            out
        })
    }

    /// A JSON object with the complete ordered transcript. `complete` comes last so it can be derived
    /// while streaming when not supplied.
    pub fn export_json<'a>(
        &'a self,
        complete: Option<bool>,
        indent: Option<usize>,
    ) -> impl Iterator<Item = Result<String>> + 'a {
        let mut options = PyOptions::default().sorted().unicode();
        if let Some(indent) = indent {
            options = options.indented(indent);
        }
        ExportJson {
            log: self,
            options,
            complete,
            header: true,
            emitted: false,
            pending: false,
            pages: self.pages(),
            queue: VecDeque::new(),
            done: false,
        }
    }
}

struct ExportJson<'a> {
    log: &'a TranscriptLog,
    options: PyOptions,
    complete: Option<bool>,
    header: bool,
    emitted: bool,
    pending: bool,
    pages: Pages<'a>,
    queue: VecDeque<Result<String>>,
    done: bool,
}

impl Iterator for ExportJson<'_> {
    type Item = Result<String>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.queue.pop_front() {
                return Some(item);
            }
            if self.done {
                return None;
            }
            if self.header {
                self.header = false;
                return Some(Ok("{\"segments\":[".to_owned()));
            }
            match self.pages.next() {
                None => {
                    self.done = true;
                    let complete = match self.complete {
                        Some(complete) => complete,
                        None => match self.log.ended_at() {
                            Ok(ended) => ended.is_some() && !self.pending,
                            Err(e) => return Some(Err(e)),
                        },
                    };
                    return Some(Ok(format!("],\"complete\":{complete}}}")));
                }
                Some(Err(e)) => return Some(Err(e)),
                Some(Ok(documents)) => {
                    for document in documents {
                        if document["status"] == "pending" {
                            self.pending = true;
                        }
                        if self.emitted {
                            self.queue.push_back(Ok(",".to_owned()));
                        }
                        self.emitted = true;
                        self.queue.push_back(Ok(py_dumps(&document, &self.options)));
                    }
                }
            }
        }
    }
}

struct Pages<'a> {
    log: &'a TranscriptLog,
    after: i64,
    done: bool,
}

impl Iterator for Pages<'_> {
    type Item = Result<Vec<Value>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.log.read_page(self.after, MAX_PAGE_LIMIT) {
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
            Ok(page) if page.segments.is_empty() => None,
            Ok(page) => {
                match page.next_after.and_then(|n| i64::try_from(n).ok()) {
                    Some(next) if next > self.after => self.after = next,
                    _ => self.done = true,
                }
                Some(Ok(page.segments))
            }
        }
    }
}

#[cfg(test)]
#[path = "transcript_log_tests.rs"]
mod tests;
