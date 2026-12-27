use std::io;
use std::os::unix::fs::PermissionsExt;

use super::*;

const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
fn body(seed: u8) -> Vec<u8> {
    (0..320).map(|i| (i as u8).wrapping_add(seed)).collect()
}
fn store() -> (tempfile::TempDir, RecorderStore) {
    let dir = tempfile::tempdir().expect("temporary root");
    let store = RecorderStore::new(dir.path().join("recordings"));
    (dir, store)
}
fn create(store: &RecorderStore) -> String {
    store.create(CreateRecording { recording_id: Some(ID.into()), ..Default::default() }).unwrap();
    ID.into()
}
fn put(store: &RecorderStore, id: &str, seq: u64, start: u64, data: &[u8]) -> ChunkReceipt {
    store.put_chunk(id, seq, start, data, &fsx::sha256_hex(data), false).unwrap()
}

#[test]
fn python_recording_opens_and_rust_bytes_match_python_fixture() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python_recordings").join(ID);
    let (_tmp, store) = store();
    let rid = ID.to_owned();
    store
        .create(CreateRecording {
            recording_id: Some(rid.clone()),
            now: Some(1_700_000_000.0),
            owner_stream_id: Some("fixture-stream".into()),
            owner_client_id: Some("fixture-client".into()),
            ..Default::default()
        })
        .unwrap();
    let rec = store.root.join(&rid);
    // Python and Rust write the same canonical metadata and index bytes for a deterministic create+chunk.
    let rust_meta = fs::read(rec.join("meta.json")).unwrap();
    let python_meta = include_bytes!("../tests/fixtures/python_recordings/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/meta.json");
    assert_eq!(rust_meta, python_meta);
    let chunk =
        include_bytes!("../tests/fixtures/python_recordings/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/chunks/00000000.pcm");
    put(&store, &rid, 0, 0, chunk);
    assert_eq!(fs::read(rec.join("chunks/00000000.pcm")).unwrap(), chunk);
    assert_eq!(
        fs::read(rec.join("chunks.log")).unwrap(),
        include_bytes!("../tests/fixtures/python_recordings/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/chunks.log")
    );
    assert_eq!(store.read_pcm(&rid, 0, 160).unwrap(), chunk);

    // Also open a copy of the Python-written directory, without rewriting it. Git drops private modes.
    let copy = tempfile::tempdir().expect("temporary root");
    let root = copy.path().join("recordings");
    copy_private(fixture.parent().unwrap(), &root);
    let opened = RecorderStore::new(root);
    assert_eq!(opened.get(ID).unwrap().durable_offset, 160);
    assert_eq!(opened.read_pcm(ID, 0, 160).unwrap(), chunk);
}

fn copy_private(from: &Path, to: &Path) {
    let directory = from.is_dir();
    if directory {
        fs::create_dir(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            copy_private(&entry.path(), &to.join(entry.file_name()));
        }
    } else {
        fs::copy(from, to).unwrap();
    }
    fsx::chmod(to, if directory { 0o700 } else { 0o600 }).unwrap();
}

#[test]
fn retries_conflicts_ranges_wav_seal_and_delete() {
    let (_tmp, s) = store();
    let id = create(&s);
    let first = body(3);
    let receipt = put(&s, &id, 0, 0, &first);
    assert_eq!((receipt.durable_offset, receipt.chunks, receipt.duplicate), (160, 1, false));
    assert!(put(&s, &id, 0, 0, &first).duplicate);
    assert_eq!(s.put_chunk(&id, 0, 0, &body(4), &fsx::sha256_hex(&body(4)), false).unwrap_err().code, "chunk_conflict");
    assert_eq!(
        s.put_chunk(&id, 2, 160, &body(5), &fsx::sha256_hex(&body(5)), false).unwrap_err().code,
        "noncontiguous"
    );
    assert_eq!(s.read_pcm(&id, 10, 20).unwrap(), first[20..40]);
    let wav = s.read_window_wav(&id, 0, 160, Some(3_200)).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(wav.len(), 44 + 6_400);
    let sealed = s.seal(&id, Some(200)).unwrap();
    assert_eq!(sealed.final_sample_count, Some(200));
    assert!(s.seal(&id, Some(200)).unwrap().sealed);
    assert_eq!(
        s.put_chunk(&id, 1, 160, &body(6), &fsx::sha256_hex(&body(6)), false).unwrap_err().code,
        "recording_sealed"
    );
    assert!(s.delete(&id).unwrap());
    assert!(!s.delete(&id).unwrap());
}

#[test]
fn recovery_adopts_orphans_truncates_partial_index_and_reports_holes() {
    let (tmp, s) = store();
    let id = create(&s);
    let first = body(1);
    put(&s, &id, 0, 0, &first);
    let root = tmp.path().join("recordings");
    let rec = root.join(ID);
    let index = rec.join("chunks.log");
    use std::io::Write;
    fs::OpenOptions::new().append(true).open(&index).unwrap().write_all(b"{\"seq\":").unwrap();
    let orphan = rec.join("chunks/00000001.pcm");
    fs::write(&orphan, body(2)).unwrap();
    fsx::chmod(&orphan, 0o600).unwrap();
    let state = RecorderStore::new(&root).reconcile(&id).unwrap();
    assert_eq!(state.durable_offset, 320);
    assert_eq!(state.chunks, 2);
    assert!(fs::read(&index).unwrap().ends_with(b"\n"));
    fs::write(rec.join("chunks/00000000.pcm"), body(99)).unwrap();
    let state = RecorderStore::new(&root).reconcile(&id).unwrap();
    assert_eq!(state.durable_offset, 0);
    assert_eq!(state.holes, vec![(0, 160)]);
}

#[test]
fn crash_at_each_chunk_commit_stage_recovers_and_retries() {
    for stage in ["write", "data_fsync", "rename", "dir_fsync", "index_fsync"] {
        let (tmp, s) = store();
        let id = create(&s);
        let a = body(1);
        put(&s, &id, 0, 0, &a);
        let root = tmp.path().join("recordings");
        let stage_owned = stage.to_owned();
        fsx::faults::set(move |op, path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let target = match stage_owned.as_str() {
                "write" => op == "write" && name.starts_with(".tmp-00000001-"),
                "data_fsync" => op == "fsync_file" && name.starts_with(".tmp-00000001-"),
                "rename" => op == "rename" && name == "00000001.pcm",
                "dir_fsync" => op == "fsync_dir" && path.file_name().is_some_and(|n| n == "chunks"),
                "index_fsync" => op == "fsync_file" && name == "chunks.log",
                _ => false,
            };
            if target { Err(io::Error::other("injected crash")) } else { Ok(()) }
        });
        let b = body(2);
        let failed = s.put_chunk(&id, 1, 160, &b, &fsx::sha256_hex(&b), false).is_err();
        fsx::faults::clear();
        assert!(failed, "stage {stage}");
        let recovered = RecorderStore::new(root.clone()).reconcile(&id).unwrap();
        assert!(recovered.durable_offset == 160 || recovered.durable_offset == 320, "stage {stage}: {recovered:?}");
        let retry = RecorderStore::new(root).put_chunk(&id, 1, 160, &b, &fsx::sha256_hex(&b), false).unwrap();
        assert_eq!(retry.durable_offset, 320, "stage {stage}");
        fsx::forget_durable_dirs(tmp.path());
    }
}

#[test]
fn validates_ids_metadata_pages_and_private_transcript_directory() {
    let (_tmp, s) = store();
    let id = create(&s);
    assert_eq!(validate_recording_id("../unsafe").unwrap_err().code, "bad_recording_id");
    assert_eq!(s.list(0).unwrap_err().code, "bad_limit");
    assert_eq!(s.recording_ids_page(None, 1).unwrap().0, vec![ID]);
    let transcript = s.transcript_dir(&id).unwrap();
    assert!(transcript.is_dir());
    assert_eq!(fs::metadata(transcript).unwrap().permissions().mode() & 0o777, 0o700);
}
