use super::*;
use std::fs;

fn recording(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(&path).unwrap();
    fsx::chmod(&path, 0o700).unwrap();
    path
}

fn make_log(root: &Path) -> (TranscriptLog, PathBuf) {
    let rec = recording(root, "rec");
    (TranscriptLog::new(rec.join("transcript")), rec)
}

fn seg(id: u64, start: u64, end: u64) -> Value {
    json!({"v": 1, "k": "seg", "generation": 0, "segment_id": id, "start": start, "end": end,
           "window_start": start, "window_end": end, "close_reason": "silence", "final_revision": 1})
}

fn rev(id: u64, revision: u64, start: u64, end: u64, text: &str) -> Value {
    json!({"v": 1, "k": "rev", "generation": 0, "segment_id": id, "revision": revision, "start": start,
           "end": end, "status": "final", "text": text, "raw_text": text, "attempt": 1,
           "window_start": start, "uncertain_join": false, "join": "none", "retranscription_token": null})
}

fn rev_token(id: u64, revision: u64, start: u64, end: u64, text: &str, token: &str) -> Value {
    let mut value = rev(id, revision, start, end, text);
    value["window_start"] = start.into();
    value["retranscription_token"] = json!(token);
    value
}

fn end(end_sample: u64) -> Value {
    json!({"v": 1, "k": "end", "generation": 0, "end_sample": end_sample, "reason": "stopped"})
}

fn pairs(count: u64, start: u64) -> Vec<Value> {
    let mut out = Vec::new();
    for id in start..start + count {
        out.push(seg(id, id * 1000, id * 1000 + 1000));
        out.push(rev(id, 1, id * 1000, id * 1000 + 1000, &format!("word{id}")));
    }
    out
}

fn raw_log(dir: &Path, data: &[u8]) {
    fs::create_dir_all(dir).unwrap();
    fsx::chmod(dir, 0o700).unwrap();
    let path = dir.join("log.jsonl");
    fs::write(&path, data).unwrap();
    fsx::chmod(&path, 0o600).unwrap();
}

fn encode(values: &[Value]) -> Vec<u8> {
    values.iter().flat_map(canonical_line).collect()
}

fn text(transcript: &Transcript) -> String {
    transcript.text(" ").unwrap()
}

#[test]
fn append_replay_page_and_exports() {
    let root = tempfile::tempdir().unwrap();
    let (log, rec) = make_log(root.path());
    log.append(json!([seg(0, 0, 1000), rev(0, 1, 0, 1000, "hello")])).unwrap();
    log.append(seg(1, 1000, 2000)).unwrap();
    let mut second = rev(1, 1, 1000, 2000, "world");
    second["window_start"] = 900.into();
    log.append(second).unwrap();
    let offset = log.append(end(2000)).unwrap();
    let size = fs::metadata(rec.join("transcript/log.jsonl")).unwrap().len();
    assert_eq!(offset, size);

    let (transcript, cursors) = log.replay(Hint::Full).unwrap();
    assert_eq!(text(&transcript), "hello world");
    assert_eq!(transcript.paged_through().unwrap(), -1);
    assert_eq!(cursors.generation, 0);
    assert_eq!(cursors.log_offset, 0);
    assert_eq!(cursors.end_offset, size);
    assert_eq!(cursors.counts.r#final, 2);
    assert_eq!(cursors.transcript_revision, 2);
    assert!(cursors.final_cursor.is_none());
    assert_eq!(cursors.segmentation.next_segment_id, 2);
    assert_eq!(cursors.segmentation.ended_at, Some(2000));
    assert_eq!(cursors.segmentation.resume_sample, 2000);

    let page = log.read_page(-1, 10).unwrap();
    let ids: Vec<u64> = page.segments.iter().map(|s| s["segment_id"].as_u64().unwrap()).collect();
    assert_eq!(ids, vec![0, 1]);
    assert_eq!(page.next_after, Some(1));
    assert!(log.read_page(1, 10).unwrap().segments.is_empty());
    assert_eq!(log.read_page(1, 10).unwrap().next_after, None);

    let exported: String = log.export_txt(" ").map(|r| r.unwrap()).collect();
    assert_eq!(exported, "hello world");
    let json_text: String = log.export_json(None, None).map(|r| r.unwrap()).collect();
    let parsed: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed["complete"], true);
    assert_eq!(parsed["segments"][1]["segment_id"], 1);

    let segments: Vec<LogRecord> = log.iter_seg(0).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].offset, 0);
    assert!(segments[1].offset > segments[0].end_offset);
}

#[test]
fn pending_segment_and_final_cursor() {
    let root = tempfile::tempdir().unwrap();
    let (log, _) = make_log(root.path());
    log.append(seg(0, 0, 1000)).unwrap();
    log.append(rev(0, 1, 0, 1000, "done")).unwrap();
    log.append(seg(1, 1000, 2000)).unwrap();
    let (transcript, cursors) = log.replay(Hint::Full).unwrap();
    assert_eq!(text(&transcript), "done");
    assert_eq!(cursors.counts.r#final, 1);
    assert_eq!(cursors.counts.pending, 1);
    let cursor = cursors.final_cursor.unwrap();
    assert_eq!(cursor.segment_id, 1);
    let record = log.iter_seg(0).unwrap().flatten().find(|r| r.document["segment_id"] == 1).unwrap();
    assert_eq!(cursor.log_offset, record.offset);
    let page = log.read_page(-1, 10).unwrap();
    assert_eq!(page.segments[1], json!({"segment_id": 1, "status": "pending", "start": 1000, "end": 2000}));
    assert_eq!(log.export_txt(" ").map(|r| r.unwrap()).collect::<String>(), "done");
    let parsed: Value =
        serde_json::from_str(&log.export_json(None, None).map(|r| r.unwrap()).collect::<String>()).unwrap();
    assert_eq!(parsed["complete"], false);
    assert_eq!(parsed["segments"][1]["status"], "pending");
}

#[test]
fn crash_truncation_at_every_byte_of_last_line() {
    let root = tempfile::tempdir().unwrap();
    let prefix = encode(&[seg(0, 0, 1000), rev(0, 1, 0, 1000, "hello"), seg(1, 1000, 2000)]);
    let line = canonical_line(&rev(1, 1, 1000, 2000, "hello world"));
    for cut in 0..=line.len() {
        let dir = recording(root.path(), &format!("cut{cut}")).join("transcript");
        let mut data = prefix.clone();
        data.extend_from_slice(&line[..cut]);
        raw_log(&dir, &data);
        let log = TranscriptLog::new(&dir);
        let (transcript, _) = log.replay(Hint::Full).unwrap();
        if cut < line.len() {
            assert_eq!(text(&transcript), "hello");
            assert_eq!(fs::metadata(dir.join("log.jsonl")).unwrap().len() as usize, prefix.len());
        } else {
            assert_eq!(text(&transcript), "hello hello world");
        }
    }
}

#[test]
fn checkpoint_plus_tail_replay_equals_full_replay() {
    let root = tempfile::tempdir().unwrap();
    let (log, _) = make_log(root.path());
    let n = REPLAY_PAGE_THRESHOLD as u64;
    log.append(Value::Array(pairs(n + 44, 0))).unwrap();
    let (_, cursors) = log.replay(Hint::Full).unwrap();
    assert!(cursors.log_offset > 0);
    let checkpoint = cursors.as_checkpoint("live", None);
    log.write_checkpoint(&checkpoint).unwrap();
    let stored = log.read_checkpoint().unwrap().unwrap();
    assert_eq!(Checkpoint { body_sha256: None, prefix_sha256: None, ..stored.clone() }, checkpoint);
    assert!(stored.body_sha256.is_some() && stored.prefix_sha256.is_some());

    log.append(Value::Array(pairs(20, n + 44))).unwrap();
    log.append(end((n + 64) * 1000)).unwrap();
    let (tail, tail_cursors) = log.replay(Hint::Stored).unwrap();
    let (full, full_cursors) = log.replay(Hint::Full).unwrap();
    assert_eq!(text(&tail), text(&full));
    assert_eq!(tail.paged_through().unwrap(), full.paged_through().unwrap());
    assert_eq!(tail_cursors.counts, full_cursors.counts);
    assert_eq!(tail_cursors.transcript_revision, full_cursors.transcript_revision);
    assert_eq!(tail_cursors.segmentation, full_cursors.segmentation);
    assert_eq!(tail_cursors.final_cursor, full_cursors.final_cursor);
    assert_eq!(tail_cursors.log_offset, full_cursors.log_offset);
    assert_eq!(tail_cursors.end_offset, full_cursors.end_offset);
}

#[test]
fn duplicates_are_idempotent_and_conflicts_are_corruption() {
    let root = tempfile::tempdir().unwrap();
    let (log, _) = make_log(root.path());
    let first = seg(0, 0, 1000);
    let old = rev(0, 1, 0, 1000, "first");
    let new = rev_token(0, 2, 0, 1000, "second", "retry");
    log.append(json!([first.clone(), old.clone(), new.clone(), old.clone(), new.clone(), first.clone()])).unwrap();
    let (transcript, cursors) = log.replay(Hint::Full).unwrap();
    assert_eq!(text(&transcript), "second");
    assert_eq!(cursors.transcript_revision, 2);
    assert_eq!(cursors.counts.r#final, 1);
    log.append(json!([old, new])).unwrap();
    assert_eq!(text(&log.replay(Hint::Full).unwrap().0), "second");

    let conflicting = rev(0, 2, 0, 1000, "different");
    assert_eq!(log.append(json!([first.clone(), old, conflicting.clone()])).unwrap_err().code, "invalid_transcript");

    let dir = recording(root.path(), "conflict").join("transcript");
    raw_log(&dir, &encode(&[first, old, conflicting]));
    assert_eq!(TranscriptLog::new(&dir).replay(Hint::Full).unwrap_err().code, "transcript_corrupt");
}

#[test]
fn strict_corruption_and_mixed_generations() {
    let root = tempfile::tempdir().unwrap();
    let cases: Vec<Vec<Value>> = vec![vec![rev(0, 1, 0, 1000, "orphan")], vec![seg(0, 0, 1000), seg(2, 2000, 3000)], {
        let mut changed = rev(0, 1, 0, 1000, "x");
        changed["generation"] = 1.into();
        vec![seg(0, 0, 1000), changed]
    }];
    for (index, records) in cases.into_iter().enumerate() {
        let dir = recording(root.path(), &format!("c{index}")).join("transcript");
        raw_log(&dir, &encode(&records));
        assert_eq!(TranscriptLog::new(&dir).replay(Hint::Full).unwrap_err().code, "transcript_corrupt");
    }
    let dir = recording(root.path(), "mixed").join("transcript");
    let mut end1 = end(1000);
    end1["generation"] = 1.into();
    raw_log(&dir, &encode(&[seg(0, 0, 1000), rev(0, 1, 0, 1000, "x"), end1]));
    let log = TranscriptLog::new(&dir);
    assert_eq!(log.read_page(-1, 10).unwrap_err().code, "transcript_corrupt");
    assert!(log.export_txt(" ").any(|r| r.is_err()));
    assert!(log.export_json(None, None).any(|r| r.is_err()));
}

#[test]
fn malformed_middle_line_fails_and_blocks_appends() {
    let root = tempfile::tempdir().unwrap();
    let dir = recording(root.path(), "bad").join("transcript");
    let mut data = canonical_line(&seg(0, 0, 1000));
    data.extend_from_slice(b"{\"v\":1,\"k\":\n");
    data.extend_from_slice(&canonical_line(&seg(1, 1000, 2000)));
    raw_log(&dir, &data);
    let log = TranscriptLog::new(&dir);
    assert_eq!(log.replay(Hint::Full).unwrap_err().code, "transcript_corrupt");
    assert!(log.read_page(-1, 10).is_err());
    assert!(log.iter_seg(0).unwrap().any(|r| r.is_err()));
    assert!(log.append(rev(0, 1, 0, 1000, "x")).is_err());
    assert_eq!(fs::read(dir.join("log.jsonl")).unwrap(), data);
}

#[test]
fn append_after_recording_deletion_is_refused_and_does_not_recreate() {
    let root = tempfile::tempdir().unwrap();
    let rec = recording(root.path(), "gone");
    let dir = rec.join("transcript");
    let log = TranscriptLog::new(&dir);
    log.append(seg(0, 0, 1000)).unwrap();
    fs::remove_dir_all(&rec).unwrap();
    assert_eq!(log.append(rev(0, 1, 0, 1000, "late")).unwrap_err().code, "recording_not_found");
    assert!(!rec.exists());
}

#[test]
fn invalid_batch_writes_nothing_and_invalid_checkpoint_falls_back() {
    let root = tempfile::tempdir().unwrap();
    let (log, rec) = make_log(root.path());
    let err = log.append(json!([seg(0, 0, 1000), json!({"v": 1, "k": "bogus"})])).unwrap_err();
    assert_eq!(err.code, "invalid_transcript");
    assert!(!rec.join("transcript").exists());
    log.append(seg(0, 0, 1000)).unwrap();
    log.append(rev(0, 1, 0, 1000, "x")).unwrap();
    let boundary = log.append(end(1000)).unwrap();
    log.append(seg(1, 1000, 2000)).unwrap();
    log.append(rev(1, 1, 1000, 2000, "y")).unwrap();
    // A checkpoint with an altered seal is ignored and replay is full.
    let checkpoint = Checkpoint {
        generation: 0,
        transcript: TranscriptCheckpoint {
            generation: 0,
            paged_through: -1,
            last_paged: None,
            revision_floors: Vec::new(),
        },
        log_offset: boundary,
        final_cursor: None,
        segmentation: Segmentation { next_segment_id: 1, resume_sample: 1000, ended_at: Some(1000) },
        transcript_revision: 0,
        counts: Counts::default(),
        state: "live".into(),
        reason: None,
        body_sha256: Some("0".repeat(64)),
        prefix_sha256: Some("0".repeat(64)),
    };
    log.write_checkpoint(&checkpoint).unwrap();
    let (transcript, _) = log.replay(Hint::Stored).unwrap();
    assert_eq!(text(&transcript), "x y");
}

#[test]
fn end_resume_and_retranscription_of_paged_segment() {
    let root = tempfile::tempdir().unwrap();
    let (log, _) = make_log(root.path());
    log.append(Value::Array(pairs(300, 0))).unwrap();
    log.append(json!({"v": 1, "k": "resume", "generation": 0, "from_sample": 50_000})).unwrap();
    log.append(rev_token(3, 2, 3000, 4000, "retried", "tok")).unwrap();
    let (transcript, cursors) = log.replay(Hint::Full).unwrap();
    assert_eq!(transcript.paged_through().unwrap(), 247);
    assert_eq!(cursors.segmentation.resume_sample, 50_000);
    assert_eq!(cursors.segmentation.ended_at, None);
    assert_eq!(transcript.segment(3).unwrap().unwrap_or(TranscriptSegment::new(0, 0, 0, 0, "final", "")).text, "");
    let page = log.read_page(2, 2).unwrap();
    assert_eq!(page.segments[0]["text"], "retried");
    assert_eq!(page.segments[0]["revision"], 2);
}

#[test]
fn read_page_validates_limits_and_rejects_forged_stale_and_final_rewrite() {
    let root = tempfile::tempdir().unwrap();
    let (log, _) = make_log(root.path());
    assert_eq!(log.read_page(-2, 10).unwrap_err().code, "invalid_transcript");
    assert_eq!(log.read_page(-1, 0).unwrap_err().code, "invalid_transcript");
    assert_eq!(log.read_page(-1, MAX_PAGE_LIMIT + 1).unwrap_err().code, "invalid_transcript");
    log.append(json!([seg(0, 0, 1000), rev(0, 1, 0, 1000, "a")])).unwrap();
    // Rewriting a final without a token is corruption.
    let dir = recording(root.path(), "rewrite").join("transcript");
    raw_log(&dir, &encode(&[seg(0, 0, 1000), rev(0, 1, 0, 1000, "a"), rev(0, 2, 0, 1000, "b")]));
    assert_eq!(TranscriptLog::new(&dir).read_page(-1, 10).unwrap_err().code, "transcript_corrupt");
    // With a token it is a legal retranscription.
    let dir = recording(root.path(), "tokened").join("transcript");
    raw_log(&dir, &encode(&[seg(0, 0, 1000), rev(0, 1, 0, 1000, "a"), rev_token(0, 2, 0, 1000, "b", "t")]));
    assert_eq!(TranscriptLog::new(&dir).read_page(-1, 10).unwrap().segments[0]["text"], "b");
    // An off-page forged stale revision is rejected.
    let dir = recording(root.path(), "stale").join("transcript");
    raw_log(
        &dir,
        &encode(&[
            seg(0, 0, 1000),
            rev(0, 1, 0, 1000, "a"),
            rev(0, 1, 0, 1000, "forged"),
            seg(1, 1000, 2000),
            rev(1, 1, 1000, 2000, "b"),
        ]),
    );
    let log = TranscriptLog::new(&dir);
    let err = log.read_page(1, 1).unwrap_err();
    assert_eq!(err.code, "transcript_corrupt");
}

#[test]
fn read_page_recomputes_join_flags() {
    let root = tempfile::tempdir().unwrap();
    let (log, _) = make_log(root.path());
    log.append(seg(0, 0, 1000)).unwrap();
    log.append(rev(0, 1, 0, 1000, "hello big world")).unwrap();
    let mut second = rev(1, 1, 1000, 2000, "big world again");
    second["window_start"] = 900.into();
    log.append(seg(1, 900, 2000)).unwrap();
    log.append(second).unwrap();
    let page = log.read_page(-1, 10).unwrap();
    assert_eq!(page.segments[1]["uncertain_join"], true);
    assert_eq!(page.segments[1]["join"], "ambiguous_overlap");
    assert_eq!(page.segments[0]["join"], "none");
}

#[test]
fn append_rejects_orphans_gaps_and_out_of_order_revisions() {
    let root = tempfile::tempdir().unwrap();
    let (log, rec) = make_log(root.path());
    assert!(log.append(rev(0, 1, 0, 1000, "orphan")).is_err());
    assert!(!rec.join("transcript").exists());
    log.append(seg(0, 0, 1000)).unwrap();
    assert!(log.append(seg(2, 2000, 3000)).is_err());
    log.append(rev(0, 2, 0, 1000, "two")).unwrap();
    assert!(log.append(rev(0, 1, 0, 1000, "one")).is_err());
    let mut changed = seg(0, 0, 1000);
    changed["close_reason"] = "forced".into();
    assert!(log.append(changed).is_err());
    // Exact retry batches are accepted.
    log.append(json!([seg(0, 0, 1000), rev(0, 2, 0, 1000, "two")])).unwrap();
    assert_eq!(text(&log.replay(Hint::Full).unwrap().0), "two");
}

#[test]
fn partial_tail_is_ignored_by_reads_and_truncated_by_replay() {
    let root = tempfile::tempdir().unwrap();
    let dir = recording(root.path(), "tail").join("transcript");
    let mut data = encode(&[seg(0, 0, 1000), rev(0, 1, 0, 1000, "x")]);
    let good = data.len();
    data.extend_from_slice(b"{\"v\":1,\"k\":\"seg\"");
    raw_log(&dir, &data);
    let log = TranscriptLog::new(&dir);
    assert_eq!(log.read_page(-1, 10).unwrap().segments.len(), 1);
    let (transcript, _) = log.replay(Hint::Full).unwrap();
    assert_eq!(text(&transcript), "x");
    assert_eq!(fs::metadata(dir.join("log.jsonl")).unwrap().len() as usize, good);
}

#[test]
fn python_log_replays_identically() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transcript_log");
    let Ok(meta) = fs::read_to_string(fixture.join("transcript/cursors.json")) else {
        return; // fixture not generated
    };
    let copy = tempfile::tempdir().unwrap();
    let target = copy.path().join("transcript");
    fs::create_dir(&target).unwrap();
    fsx::chmod(&target, 0o700).unwrap();
    fs::copy(fixture.join("transcript/log.jsonl"), target.join("log.jsonl")).unwrap();
    fsx::chmod(&target.join("log.jsonl"), 0o600).unwrap();
    let log = TranscriptLog::new(&target);
    let (transcript, cursors) = log.replay(Hint::Full).unwrap();
    let expected: Value = serde_json::from_str(&meta).unwrap();
    assert_eq!(json!(text(&transcript)), expected["text"]);
    assert_eq!(json!(cursors.log_offset), expected["log_offset"]);
    assert_eq!(json!(cursors.end_offset), expected["end_offset"]);
    assert_eq!(json!(cursors.transcript_revision), expected["transcript_revision"]);
    assert_eq!(cursors.counts.as_document(), expected["counts"]);
    let page = log.read_page(-1, 10).unwrap();
    assert_eq!(Value::Array(page.segments), expected["page"]);
    let exported: String = log.export_txt(" ").map(|r| r.unwrap()).collect();
    assert_eq!(json!(exported), expected["txt"]);
    // Rust appends produce the same framed bytes as Python's.
    let fresh = tempfile::tempdir().unwrap();
    let rec = recording(fresh.path(), "rec");
    let rust_log = TranscriptLog::new(rec.join("transcript"));
    rust_log.append(Value::Array(pairs(3, 0))).unwrap();
    rust_log.append(end(3000)).unwrap();
    assert_eq!(
        fs::read(rec.join("transcript/log.jsonl")).unwrap(),
        fs::read(fixture.join("transcript/log.jsonl")).unwrap()
    );
}
