use super::*;
use futures::stream;
use std::sync::Arc;

fn headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

#[tokio::test]
async fn bounded_json_checks_media_type_length_and_object() {
    let body = stream::iter(vec![b"{\"mode\":".to_vec(), b"\"resume\"}".to_vec()]);
    let map = bounded_json(Some("application/json; charset=utf-8"), Some("18"), body).await.unwrap();
    assert_eq!(map["mode"], "resume");
    let err = bounded_json::<_>(Some("text/plain"), None, stream::empty()).await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (415, "unsupported_media_type"));
    let big = vec![b"x".to_vec(); MAX_RECORDER_JSON + 1];
    let err = bounded_json(Some("application/json"), None, stream::iter(big.clone())).await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (413, "request_too_large"));
    let err = bounded_json(Some("application/json"), Some("-1"), stream::empty()).await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (400, "bad_request"));
    let err = bounded_json(Some("application/json"), None, stream::iter(vec![b"[1]".to_vec()])).await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (400, "invalid_json"));
    let err = bounded_json(Some("application/json"), None, stream::iter(vec![b"not json".to_vec()])).await.unwrap_err();
    assert_eq!(err.code, "invalid_json");
    let empty = bounded_json(Some("application/json"), None, stream::empty()).await.unwrap();
    assert!(empty.is_empty());
}

#[tokio::test]
async fn optional_json_allows_an_absent_body() {
    let map = optional_json(None, Some("0"), stream::empty()).await.unwrap();
    assert!(map.is_empty());
    let map = optional_json(Some("application/json"), Some("0"), stream::empty()).await.unwrap();
    assert!(map.is_empty());
}

#[tokio::test]
async fn bounded_chunk_enforces_media_type_length_backpressure_and_streaming_cap() {
    let inflight = Arc::new(Inflight::new(1));
    let first = bounded_chunk(
        Some("application/octet-stream"),
        Some("4"),
        stream::iter(vec![vec![1, 2], vec![3, 4]]),
        inflight.clone(),
    )
    .await
    .unwrap();
    assert_eq!(first.data, vec![1, 2, 3, 4]);
    assert_eq!(inflight.in_use(), 1);
    let err = bounded_chunk(Some("application/octet-stream"), Some("4"), stream::empty(), inflight.clone())
        .await
        .unwrap_err();
    assert_eq!(
        (err.status, err.code.as_str(), err.headers.get("retry-after").map(String::as_str)),
        (503, "recorder_backpressure", Some("1"))
    );
    drop(first);
    assert_eq!(inflight.in_use(), 0);
    let err = bounded_chunk(Some("application/json"), Some("4"), stream::empty(), inflight.clone()).await.unwrap_err();
    assert_eq!(err.status, 415);
    let err =
        bounded_chunk(Some("application/octet-stream"), None, stream::empty(), inflight.clone()).await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (411, "length_required"));
    let err = bounded_chunk(Some("application/octet-stream"), Some("64001"), stream::empty(), inflight.clone())
        .await
        .unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (413, "chunk_too_large"));
    let chunks = vec![vec![0u8; 40_000]; 2];
    let err = bounded_chunk(Some("application/octet-stream"), Some("4"), stream::iter(chunks), inflight.clone())
        .await
        .unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (413, "chunk_too_large"));
    assert_eq!(inflight.in_use(), 0);
}

#[test]
fn validation_messages_and_codes_match_python() {
    assert_eq!(recording_id("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap(), "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert_eq!(recording_id("short").unwrap_err().message, "recording id must be 32 lowercase hex characters");
    assert_eq!(sequence("000000000").unwrap(), 0);
    assert_eq!(sequence("1234567890").unwrap_err().code, "bad_request");
    assert_eq!(sequence("abc").unwrap_err().message, "chunk sequence must be a decimal integer");
    let h = headers(&[("x-recorder-lease", "abcdefghijklmnop1234"), ("x-recorder-recovery", &"r".repeat(43))]);
    assert_eq!(lease(&h).unwrap(), "abcdefghijklmnop1234");
    assert_eq!(lease(&HashMap::new()).unwrap_err().code, "invalid_lease");
    assert_eq!(recovery(&h).unwrap().len(), 43);
    assert_eq!(create_recovery(&h).unwrap().len(), 43);
    assert_eq!(create_recovery(&HashMap::new()).unwrap_err().code, "recovery_required");
    let h = headers(&[
        ("x-recorder-stream", "s"),
        ("x-recorder-client", "c"),
        ("x-sample-start", "160"),
        ("x-content-sha256", &"A".repeat(64)),
        ("idempotency-key", "key:1-a_b.c"),
    ]);
    assert_eq!(stream_header(&h).unwrap(), "s");
    assert_eq!(client_header(&h).unwrap(), "c");
    assert_eq!(sample_start(&h).unwrap(), 160);
    assert_eq!(sha(&h).unwrap(), "A".repeat(64));
    assert_eq!(idempotency_key(&h).unwrap(), "key:1-a_b.c");
    let long = headers(&[("x-recorder-stream", &"s".repeat(129))]);
    assert_eq!(stream_header(&long).unwrap_err().message, "X-Recorder-Stream is too long");
    let bad = headers(&[("x-sample-start", "-1")]);
    assert_eq!(sample_start(&bad).unwrap_err().code, "bad_request");
    let bad = headers(&[("x-content-sha256", "abc")]);
    assert_eq!(sha(&bad).unwrap_err().message, "X-Content-SHA256 must be 64 hex characters");
    assert_eq!(sha(&headers(&[])).unwrap_err().message, "x-content-sha256 is required");
    assert_eq!(sample_start(&headers(&[])).unwrap_err().message, "x-sample-start is required");
    let bad = headers(&[("idempotency-key", "a b")]);
    assert_eq!(idempotency_key(&bad).unwrap_err().code, "bad_request");
    assert_eq!(idempotency_key(&HashMap::new()).unwrap_err().code, "idempotency_key_required");
}

#[test]
fn fields_queries_scopes_and_limits() {
    let data: Map<String, Value> = serde_json::from_value(
        json!({"client_id": "c", "title": null, "mode": "resume", "n": 5, "bad": -1, "nan": 1.5}),
    )
    .unwrap();
    assert_eq!(text_field(&data, "client_id", true, 128).unwrap().unwrap(), "c");
    assert_eq!(text_field(&data, "stream_id", true, 128).unwrap_err().message, "stream_id is required");
    assert_eq!(text_field(&data, "title", false, 500).unwrap(), None);
    assert_eq!(int_field(&data, "n").unwrap(), Some(5));
    assert_eq!(int_field(&data, "bad").unwrap_err().message, "bad must be a non-negative integer");
    assert_eq!(int_field(&data, "nan").unwrap_err().code, "bad_request");
    assert_eq!(int_field(&data, "missing").unwrap(), None);
    assert_eq!(query_int(None, "after", -1, -1, MAX_SEGMENT_ID as i64).unwrap(), -1);
    assert_eq!(query_int(Some("-1"), "after", 0, -1, 10).unwrap(), -1);
    assert_eq!(
        query_int(Some("11"), "after", 0, -1, 10).unwrap_err().message,
        "after must be an integer between -1 and 10"
    );
    assert_eq!(query_int(Some("x"), "limit", 50, 1, 200).unwrap_err().code, "bad_request");
    assert_eq!(list_limit(None).unwrap(), 50);
    assert_eq!(list_limit(Some("0")).unwrap_err().message, "limit must be an integer between 1 and 50");
    assert_eq!(scope(None).unwrap(), RetryScope::Failed);
    assert_eq!(scope(Some(&json!("all"))).unwrap(), RetryScope::All);
    assert_eq!(scope(Some(&json!([1, 2]))).unwrap(), RetryScope::Explicit(vec![1, 2]));
    assert_eq!(scope(Some(&json!("other"))).unwrap_err().code, "bad_request");
    assert_eq!(
        scope(Some(&json!(vec![1u64; MAX_RETRY_SCOPE + 1]))).unwrap_err().message,
        "scope may name at most 100 segments"
    );
    assert_eq!(scope(Some(&json!([1, -1]))).unwrap_err().message, "scope segment ids must be non-negative integers");
    assert_eq!(buckets(None).unwrap(), 400);
    assert_eq!(buckets(Some("-5")).unwrap(), 16);
    assert_eq!(buckets(Some("9999")).unwrap(), 4000);
    assert_eq!(buckets(Some("x")).unwrap_err().message, "buckets must be an integer");
}

#[test]
fn error_response_maps_every_family_to_its_status_and_details() {
    let ok = json!({"error": "x", "code": "recorder_busy"});
    let e = RecorderError::service("recorder_busy", "busy", 409).with("final_sample_count", 10).with("token", "secret");
    let r = error_response(&e);
    assert_eq!((r.status, r.body["code"].as_str()), (409, Some("recorder_busy")));
    assert_eq!(r.body["final_sample_count"], 10);
    assert!(r.body.get("token").is_none());
    let r = error_response(&RecorderError::not_found("recording_not_found", "gone"));
    assert_eq!(r.status, 404);
    let r = error_response(&RecorderError::conflict("noncontiguous", "gap").with("durable_offset", 5));
    assert_eq!(r.status, 409);
    assert_eq!(r.body["durable_offset"], 5);
    let r = error_response(&RecorderError::corrupt("chunk_hash", "bad"));
    assert_eq!(r.status, 409);
    let r = error_response(&RecorderError::corrupt("", "bad"));
    assert_eq!(r.body["code"], "recording_corrupt");
    let r = error_response(&RecorderError::invalid("bad_chunk", "bad"));
    assert_eq!(r.status, 400);
    let r = error_response(&RecorderError::security("file_mode", "secret path /tmp/x"));
    assert_eq!((r.status, r.body["error"].as_str()), (500, Some("the recording storage is not private")));
    let r = error_response(&RecorderError::from(std::io::Error::other("disk")));
    assert_eq!((r.status, r.body["code"].as_str()), (500, Some("recording_unreadable")));
    let r = http_error_response(&HttpError::new(503, "recorder_backpressure", "busy").with_header("retry-after", "1"));
    assert_eq!(r.headers["retry-after"], "1");
    assert_eq!(r.body["code"], "recorder_backpressure");
    let _ = ok;
}

#[test]
fn peaks_double_scale_and_round_like_python() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RecorderStore::new(tmp.path().join("recordings"));
    let created = store.create(crate::store::CreateRecording::default()).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    // Four samples: 0, 16384 (0.5), -32768 (1.0), 100 (0.00305 -> 0.003).
    let mut pcm = Vec::new();
    for sample in [0i16, 16384, -32768, 100] {
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    store.put_chunk(&id, 0, 0, &pcm, &crate::fsx::sha256_hex(&pcm), false).unwrap();
    store.seal(&id, Some(4)).unwrap();
    let out = peaks(&store, &id, 2).unwrap();
    assert_eq!(out["samples"], 4);
    assert_eq!(out["sample_rate"], 16000);
    assert_eq!(out["buckets"], json!([0.5, 1.0]));
    let one = peaks(&store, &id, 1).unwrap();
    assert_eq!(one["buckets"], json!([1.0]));
}

#[test]
fn peaks_uneven_buckets_across_blocks() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RecorderStore::new(tmp.path().join("recordings"));
    let created = store.create(crate::store::CreateRecording::default()).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let first: Vec<u8> = [0i16, -32768, 100, 200].iter().flat_map(|s| s.to_le_bytes()).collect();
    let second: Vec<u8> = [300i16, 400, -16000, 500, 600, 700, 800].iter().flat_map(|s| s.to_le_bytes()).collect();
    store.put_chunk(&id, 0, 0, &first, &crate::fsx::sha256_hex(&first), false).unwrap();
    store.put_chunk(&id, 1, 4, &second, &crate::fsx::sha256_hex(&second), false).unwrap();
    store.seal(&id, Some(11)).unwrap();
    let result = peaks(&store, &id, 3).unwrap();
    assert_eq!(result["samples"], 11);
    assert_eq!(result["buckets"], json!([1.0, 0.488, 0.024]));
}

#[test]
fn wav_and_export_headers_and_status_assembly() {
    let id = "0123456789abcdef0123456789abcdef";
    let state = json!({"active": true, "sealed": false, "complete": false, "durable_offset": 0, "holes": []});
    assert_eq!(wav_headers(id, &state, &[]).unwrap_err().code, "recording_active");
    let state = json!({"active": false, "sealed": false});
    assert_eq!(wav_headers(id, &state, &[]).unwrap_err().code, "recording_not_stopped");
    let state =
        json!({"active": false, "sealed": true, "complete": true, "durable_offset": 4, "holes": [], "problems": []});
    let mut wav = vec![0u8; 44];
    wav[40..44].copy_from_slice(&64u32.to_le_bytes());
    let download = wav_headers(id, &state, &wav).unwrap();
    assert_eq!(download.samples, 32);
    assert_eq!(download.headers["content-length"], "108");
    assert_eq!(download.headers["content-disposition"], "attachment; filename=\"recording-01234567.wav\"");
    assert_eq!(download.headers["x-recording-complete"], "1");
    assert_eq!(download.headers["x-recording-samples"], "32");
    assert_eq!(download.headers["cache-control"], "no-store");
    let mut short = wav.clone();
    short[40..44].copy_from_slice(&4u32.to_le_bytes());
    assert_eq!(wav_headers(id, &state, &short).unwrap_err().code, "recording_corrupt");
    let headers = export_headers(id, true, true);
    assert_eq!(headers["content-disposition"], "attachment; filename=\"recording-01234567.json\"");
    assert_eq!(headers["x-recorder-transcript-complete"], "true");
    assert_eq!(export_media_type(false), "text/plain; charset=utf-8");
    let status = transcript_status(
        &json!({"transcription_state": "live"}),
        Some(&json!({"state": "live", "transcript_revision": 3})),
        json!({}),
    );
    assert_eq!(status, json!({"state": "live", "transcript_revision": 3, "complete": false}));
    let fallback =
        transcript_status(&json!({}), None, json!({"state": "complete", "transcript_revision": 2, "complete": true}));
    assert_eq!(fallback["state"], "complete");
    assert_eq!(
        transcript_response(&json!({"segments": [], "next_after": null}), json!({"provisional": null}), &status, true)
            ["complete"],
        false
    );
    assert_eq!(live_provisional(None, -1), json!({"provisional": null}));
    let mut emitted = false;
    let mut out = Vec::new();
    export_txt_page(
        &json!({"segments": [{"status": "final", "text": "a"}, {"status": "skipped", "text": "b"}, {"status": "final", "text": "c"}]}),
        &mut emitted,
        &mut out,
    );
    assert_eq!(out.join(""), "a c");
    let mut emitted = false;
    let mut out = Vec::new();
    export_json_page(&json!({"segments": [{"b": 1, "a": 2}]}), &mut emitted, &mut out);
    assert_eq!(out, vec!["{\"a\": 2, \"b\": 1}"]);
    assert_eq!(export_json_header(), "{\"segments\":[");
    assert_eq!(export_json_tail(true), "],\"complete\":true}");
    assert!(retryable_export_code("recorder_backpressure"));
    assert!(!retryable_export_code("recorder_unavailable"));
    assert_eq!(export_next_after(&json!({"next_after": 5}), Some(5)), None);
    assert_eq!(export_next_after(&json!({"next_after": 6}), Some(5)), Some(6));
}

#[tokio::test]
async fn transcript_text_reads_pages_and_stops_at_the_last() {
    let page1 = json!({"segments": [{"status": "final", "text": " hello "}, {"status": "provisional", "text": "x"}], "next_after": 1});
    let page2 = json!({"segments": [{"status": "final", "text": "world"}], "next_after": null});
    let text = transcript_text(move |after, limit| {
        let page = if after < 0 { page1.clone() } else { page2.clone() };
        async move {
            assert_eq!(limit, 200);
            Ok(page)
        }
    })
    .await
    .unwrap();
    assert_eq!(text, "hello world");
}

#[test]
fn pins_and_title_helpers() {
    let pins = ExportPins::new(2);
    assert!(pins.acquire("a"));
    assert!(pins.acquire("a"));
    assert!(!pins.acquire("a"));
    assert!(pins.active("a"));
    pins.release("a");
    assert!(pins.active("a"));
    pins.release("a");
    assert!(!pins.active("a"));
    assert_eq!(title_needed(&json!({"id": "x", "sealed": true, "title": null})), Some("x".to_owned()));
    assert_eq!(title_needed(&json!({"id": "x", "sealed": true, "title": "t"})), None);
    assert_eq!(title_needed(&json!({"id": "x", "sealed": false})), None);
    assert!(transcription_settled(&json!({"transcription_state": "complete"}), None));
    assert!(transcription_settled(&json!({}), Some(&json!({"state": "failed"}))));
    assert!(!transcription_settled(&json!({"transcription_state": "live"}), None));
}

#[test]
fn transcript_pages_and_log_status_work_off_an_empty_recording() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RecorderStore::new(tmp.path().join("recordings"));
    let created = store.create(crate::store::CreateRecording::default()).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let page = read_transcript_page(&store, &id, -1, 50).unwrap();
    assert!(page["segments"].as_array().unwrap().is_empty());
    let status = transcript_log_status(&store, &id, false).unwrap();
    assert_eq!(status["state"], "catching_up");
    assert_eq!(status["complete"], false);
    let active = transcript_log_status(&store, &id, true).unwrap();
    assert_eq!(active["state"], "preparing");
}
