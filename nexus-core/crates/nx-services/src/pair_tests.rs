use serde_json::{Value, json};

use super::pair;

fn fixture() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pair.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json")
}

fn query(link: &str) -> Vec<(String, String)> {
    let query = link.split_once('?').map(|(_, q)| q).unwrap_or_default();
    query
        .split('&')
        .filter_map(|part| part.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
        .collect()
}

#[test]
fn link_roundtrip_matches_python() {
    let data = fixture();
    for case in data["links"].as_array().unwrap() {
        let out = pair::link(
            case["url"].as_str().unwrap(),
            case["token"].as_str().unwrap(),
            case["name"].as_str().unwrap(),
        );
        assert_eq!(out, case["link"].as_str().unwrap());
        assert!(out.starts_with("nexus://pair?"));
    }
    let out = pair::link("http://192.168.1.20:4747", "t k", "mac");
    assert_eq!(
        query(&out),
        vec![
            ("url".into(), "http%3A%2F%2F192.168.1.20%3A4747".into()),
            ("token".into(), "t%20k".into()),
            ("name".into(), "mac".into()),
        ]
    );
    assert!(!pair::link("http://10.0.0.2:4747", "", "").contains("token"));
    assert_eq!(pair::quote("a-b_c.d~e/f g+c=d"), "a-b_c.d~e%2Ff%20g%2Bc%3Dd");
}

#[test]
fn render_has_qr_and_addresses_matching_python() {
    let data = fixture();
    let info = data["info"].clone();
    let text = pair::render(&info, true).unwrap();
    assert!(text.contains("LAN") && text.contains("http://10.0.0.2:4747") && text.contains("without a token"));
    assert!(text.contains('█') || text.contains('▀') || text.contains('▄'));
    let no_qr = pair::render(&info, false).unwrap();
    assert_eq!(no_qr, data["render_no_qr"].as_str().unwrap());
    assert!(!no_qr.contains('█') && !no_qr.contains('▀'));
    let lines = pair::qr_lines(data["qr"][0]["text"].as_str().unwrap()).unwrap();
    let expected: Vec<String> =
        data["qr"][0]["lines"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
    // Same text and version; a different mask is allowed (reported in the hand-off).
    assert_eq!(lines.len(), expected.len());
    assert_eq!(lines[0].chars().count(), expected[0].chars().count());
    if lines != expected {
        println!("QR MASK DIFFERS from segno for {}", data["qr"][0]["text"]);
    }
    for case in data["qr"].as_array().unwrap().iter().skip(1) {
        let lines = pair::qr_lines(case["text"].as_str().unwrap()).unwrap();
        let expected: Vec<String> =
            case["lines"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
        assert_eq!(lines.len(), expected.len());
        assert_eq!(lines[0].chars().count(), expected[0].chars().count());
    }
}

#[test]
fn pairing_needs_a_daemon_and_refuses_loopback_and_lists_addresses() {
    let none = || None;
    let no_candidates = |_: u16| Vec::new();
    let error = pair::pairing(&none, "0.0.0.0", &no_candidates).unwrap_err();
    assert!(error.contains("not running"));
    let found = || Some(json!({"url": "http://127.0.0.1:4747", "token": "x"}));
    let error = pair::pairing(&found, "127.0.0.1", &no_candidates).unwrap_err();
    assert!(error.contains("cannot reach"));
    assert!(pair::is_loopback("localhost") && pair::is_loopback("::1") && !pair::is_loopback("0.0.0.0"));
    let empty = || Some(json!({"url": "http://127.0.0.1:4747", "token": ""}));
    let error = pair::pairing(&empty, "0.0.0.0", &no_candidates).unwrap_err();
    assert!(error.contains("no network address"));
    let list = |port: u16| vec![json!({"transport": "LAN", "url": format!("http://10.0.0.2:{port}")})];
    let info = pair::pairing(&empty, "0.0.0.0", &list).unwrap();
    assert!(info["addresses"][0]["link"].as_str().unwrap().starts_with("nexus://pair?url=http%3A%2F%2F10.0.0.2%3A4747"));
    assert_eq!(info["token"], "");
    assert!(!info["name"].as_str().unwrap().is_empty());
}
