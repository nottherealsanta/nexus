use super::*;

fn silence(seconds: f64) -> Vec<u8> {
    vec![0; (seconds * SAMPLE_RATE as f64).round() as usize * 2]
}

#[test]
fn python_boundary_fixture_matches_real_segmenter() {
    let input = include_bytes!("../tests/fixtures/segmenter.pcm");
    let fixture: Value = serde_json::from_str(include_str!("../tests/fixtures/segmenter.json")).unwrap();
    let config = SegmenterConfig { window_s: 1.0, overlap_s: 0.25, silence_s: 0.5, ..Default::default() };
    let segments = segment_pcm(input, Some(config), 0, 0, 0).unwrap();
    let actual: Vec<Value> = segments.iter().map(Segment::document).collect();
    assert_eq!(Value::Array(actual), fixture["segments"]);
}

#[test]
fn silence_chunking_errors_resume_and_short_padding() {
    let mut seg = PcmSegmenter::new(None, 0, 0).unwrap();
    assert!(seg.feed(&silence(1.0), None).unwrap().is_empty());
    assert!(seg.finish(None).unwrap().is_empty());
    assert!(seg.finish(None).unwrap().is_empty());
    assert_eq!(seg.feed(&[0, 0], None).unwrap_err().code, "segmenter_finished");

    let mut seg = PcmSegmenter::new(None, 0, 4).unwrap();
    assert_eq!(seg.feed(&[0, 0], Some(0)).unwrap().len(), 0);
    assert_eq!(seg.feed(&[0, 0], Some(3)).unwrap_err().code, "noncontiguous_audio");
    let mut partial = PcmSegmenter::new(None, 0, 0).unwrap();
    partial.feed(&[0, 0, 0], None).unwrap();
    assert_eq!(partial.finish(None).unwrap_err().code, "partial_sample");
    let mut mismatch = PcmSegmenter::new(None, 0, 0).unwrap();
    mismatch.feed(&[0, 0], None).unwrap();
    assert_eq!(mismatch.finish(Some(2)).unwrap_err().code, "finish_offset_mismatch");
    assert_eq!(frame_rms(&[0]).unwrap_err(), "PCM16 frame must contain whole samples");
}

#[test]
fn config_rounding_and_pcm_rms_match_contract() {
    assert_eq!(samples_for(0.00001).unwrap(), 1);
    assert_eq!(samples_for(0.5 / SAMPLE_RATE as f64).unwrap(), 1); // ties-to-even then clamp to one
    assert_eq!(frame_rms(&[0xff, 0x7f]).unwrap(), 32767.0 / 32768.0);
    let invalid = SegmenterConfig { window_s: 0.1, ..Default::default() };
    assert!(invalid.validate().is_err());
    let s = Segment {
        segment_id: 1,
        generation: 2,
        start: 5,
        end: 6,
        window_start: 4,
        window_end: 6,
        close_reason: "stop".into(),
    };
    assert!(s.too_short());
    assert_eq!(s.inference_bounds(None), (4, 3_204));
}
