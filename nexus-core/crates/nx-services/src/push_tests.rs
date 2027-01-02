use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::pkcs8::DecodePrivateKey;
use serde_json::{Value, json};
use tempfile::tempdir;

use super::push::{
    Notification, PRESENCE_WINDOW, PushError, PushService, Sender, SessionInfo, Vapid, compact_approval, decrypt,
    encrypt, encrypt_with, question_text,
};
use crate::testing::TestClock;
use crate::util::lock;

const SUB: &str =
    r#"{"endpoint":"https://push.example.test/abc","keys":{"p256dh":"p256dh-value","auth":"auth-value"}}"#;

fn sub() -> Value {
    serde_json::from_str(SUB).unwrap()
}

fn fixture() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/push.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json")
}

#[derive(Default)]
struct Recording {
    sent: Mutex<Vec<(Value, Value)>>,
    fail: Mutex<Option<PushError>>,
}

#[async_trait]
impl Sender for Recording {
    async fn send(
        &self,
        subscription: &Value,
        data: &str,
        _vapid: &Vapid,
        _claims: &serde_json::Map<String, Value>,
    ) -> Result<(), PushError> {
        if let Some(error) = lock(&self.fail).clone() {
            return Err(error);
        }
        let payload: Value = serde_json::from_str(data).unwrap();
        lock(&self.sent).push((subscription.clone(), payload));
        Ok(())
    }
}

impl Recording {
    fn payloads(&self) -> Vec<Value> {
        lock(&self.sent).iter().map(|(_, p)| p.clone()).collect()
    }
}

fn info(session_id: &str, title: &str) -> SessionInfo {
    SessionInfo {
        id: session_id.into(),
        title: title.into(),
        root_id: session_id.into(),
        root_title: title.into(),
        general: false,
    }
}

#[test]
fn vapid_keys_python_reference_and_authorization() {
    let data = fixture();
    let pem = data["vapid"]["private_pem"].as_str().unwrap();
    let vapid = Vapid::from_pem(pem.as_bytes()).unwrap();
    assert_eq!(vapid.public_key(), data["vapid"]["public_key"].as_str().unwrap());

    // The Python-generated token verifies with the public key (RFC 8292 shape).
    let header = data["authorization"].as_str().unwrap();
    let (kind, rest) = header.split_once(' ').unwrap();
    assert_eq!(kind, "vapid");
    let parts: Vec<&str> = rest.split(',').collect();
    assert_eq!(parts.len(), 2);
    let t = parts[0].strip_prefix("t=").unwrap();
    let k = parts[1].strip_prefix("k=").unwrap();
    assert_eq!(k, vapid.public_key());
    let (token, sig) = t.rsplit_once('.').unwrap();
    let raw_sig = URL_SAFE_NO_PAD.decode(sig).unwrap();
    let key = VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(k).unwrap()).unwrap();
    let signature = Signature::from_slice(&raw_sig).unwrap();
    key.verify(token.as_bytes(), &signature).expect("python signature verifies");
    let payload = token.split('.').nth(1).unwrap();
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
    assert_eq!(claims["sub"], "mailto:nexus@example.com");
    assert_eq!(claims["aud"], "https://push.example.test");

    // Our token has the same shape and verifies.
    let ours =
        vapid.authorization("https://push.example.test/abc", "mailto:nexus@example.com", 1_800_000_000.0).unwrap();
    let ours_rest = ours.strip_prefix("vapid ").unwrap();
    let t = ours_rest.split(',').next().unwrap().strip_prefix("t=").unwrap();
    let (token, sig) = t.rsplit_once('.').unwrap();
    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(sig).unwrap()).unwrap();
    key.verify(token.as_bytes(), &signature).expect("our signature verifies");
    let header_value: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(token.split('.').next().unwrap()).unwrap()).unwrap();
    assert_eq!(header_value, json!({"typ": "JWT", "alg": "ES256"}));
    let claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
    assert_eq!(
        claims,
        json!({"aud": "https://push.example.test", "exp": 1_800_043_200, "sub": "mailto:nexus@example.com"})
    );
}

#[test]
fn encryption_matches_python_http_ece_and_decrypts() {
    let data = fixture();
    let receiver = &data["receiver"];
    let private = p256::SecretKey::from_pkcs8_pem(receiver["private_pem"].as_str().unwrap()).unwrap();
    let p256dh = URL_SAFE_NO_PAD.decode(receiver["p256dh"].as_str().unwrap()).unwrap();
    let auth = URL_SAFE_NO_PAD.decode(receiver["auth"].as_str().unwrap()).unwrap();
    assert_eq!(format!("{:02x}", private.public_key().to_sec1_point(false).as_bytes()[0]), "04");
    assert_eq!(private.public_key().to_sec1_point(false).as_bytes(), p256dh.as_slice());
    assert_eq!(p256dh.len(), 65);
    assert_eq!(auth.len(), 16);

    // A body produced by pywebpush/http_ece decrypts with the receiver's private key.
    let python_body = STANDARD.decode(data["python_body"].as_str().unwrap()).unwrap();
    let plain = decrypt(&python_body, &private, &auth).unwrap();
    assert_eq!(String::from_utf8(plain).unwrap(), data["payload"].as_str().unwrap());

    // Our encryption with the same ephemeral key and salt is byte-identical to http_ece's.
    let ephemeral = p256::SecretKey::from_pkcs8_pem(data["deterministic"]["ephemeral_pem"].as_str().unwrap()).unwrap();
    let salt_bytes: [u8; 16] = match hex::decode_16(data["deterministic"]["salt_hex"].as_str().unwrap()).try_into() {
        Ok(salt) => salt,
        Err(_) => panic!("salt is 16 bytes"),
    };
    let body =
        encrypt_with(data["payload"].as_str().unwrap().as_bytes(), &p256dh, &auth, salt_bytes, &ephemeral).unwrap();
    let expected = hex::decode_16(data["deterministic"]["body_hex"].as_str().unwrap());
    assert_eq!(body, expected);
    assert_eq!(String::from_utf8(decrypt(&body, &private, &auth).unwrap()).unwrap(), data["payload"].as_str().unwrap());

    // Fresh randomness still decrypts.
    let fresh = encrypt(b"hello", &p256dh, &auth, None).unwrap();
    assert_eq!(decrypt(&fresh, &private, &auth).unwrap(), b"hello");
}

mod hex {
    pub fn decode_16(text: &str) -> Vec<u8> {
        (0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }
}

#[test]
fn vapid_key_is_generated_once_and_persisted() {
    let dir = tempdir().unwrap();
    let push_dir = dir.path().join("push");
    let sender = Arc::new(Recording::default());
    let service = PushService::new(Some(push_dir.clone()), sender.clone(), None, TestClock::new(1.0).clock());
    let public = service.public_key().unwrap();
    let raw = URL_SAFE_NO_PAD.decode(&public).unwrap();
    assert_eq!(raw.len(), 65);
    assert_eq!(raw[0], 4);
    assert!(!public.contains('='));
    let again = PushService::new(Some(push_dir.clone()), sender.clone(), None, TestClock::new(1.0).clock());
    assert_eq!(public, again.public_key().unwrap());
    let path = push_dir.join("vapid.json");
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(stored["private_key"].as_str().unwrap().starts_with("-----BEGIN PRIVATE KEY-----"));
    assert_eq!(stored["public_key"], public);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

    // An existing key on disk keeps working; a damaged one is replaced.
    let broken = dir.path().join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("vapid.json"), r#"{"private_key": "nope"}"#).unwrap();
    let replaced = PushService::new(Some(broken), sender, None, TestClock::new(1.0).clock());
    assert_eq!(URL_SAFE_NO_PAD.decode(replaced.public_key().unwrap()).unwrap().len(), 65);
}

#[test]
fn existing_python_keys_and_subscriptions_work() {
    let data = fixture();
    let dir = tempdir().unwrap();
    let push_dir = dir.path().join("push");
    std::fs::create_dir_all(&push_dir).unwrap();
    let stored = json!({"private_key": data["vapid"]["private_pem"], "public_key": data["vapid"]["public_key"]});
    std::fs::write(push_dir.join("vapid.json"), stored.to_string()).unwrap();
    let subscription = data["subscription"].clone();
    std::fs::write(push_dir.join("subscriptions.json"), json!([subscription]).to_string()).unwrap();
    let service = PushService::new(Some(push_dir), Arc::new(Recording::default()), None, TestClock::new(1.0).clock());
    assert_eq!(service.public_key().unwrap(), data["vapid"]["public_key"].as_str().unwrap());
    assert_eq!(service.subscriptions(), vec![subscription]);
}

#[tokio::test]
async fn subscribe_is_idempotent_per_endpoint_and_unsubscribe_removes() {
    let dir = tempdir().unwrap();
    let service = PushService::new(
        Some(dir.path().join("push")),
        Arc::new(Recording::default()),
        None,
        TestClock::new(1.0).clock(),
    );
    let mut with_expiry = sub();
    with_expiry["expirationTime"] = Value::Null;
    service.subscribe(&with_expiry).unwrap();
    service.subscribe(&sub()).unwrap();
    assert_eq!(service.subscriptions(), vec![sub()]);
    let path = dir.path().join("push").join("subscriptions.json");
    assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(), json!([sub()]));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    service.unsubscribe(&json!({"endpoint": "https://push.example.test/abc"})).unwrap();
    assert!(service.subscriptions().is_empty());
    service.unsubscribe(&json!({"endpoint": "https://push.example.test/abc"})).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(), json!([]));
    for bad in [
        json!({}),
        json!({"endpoint": ""}),
        json!({"endpoint": "https://x", "keys": {}}),
        json!({"endpoint": "https://x", "keys": {"p256dh": "k"}}),
    ] {
        assert!(service.subscribe(&bad).is_err(), "{bad}");
        if bad["endpoint"].as_str().is_none_or(str::is_empty) {
            assert!(service.unsubscribe(&bad).is_err());
        }
    }
}

#[tokio::test]
async fn events_send_notifications() {
    let dir = tempdir().unwrap();
    let sender = Arc::new(Recording::default());
    let service = PushService::new(Some(dir.path().join("push")), sender.clone(), None, TestClock::new(1.0).clock());
    service.subscribe(&sub()).unwrap();
    let lookup = |_: Option<&str>| Some(info("s1", "Fix tests"));
    let not_busy = |_: &str| false;
    service.observe(
        &json!({"type": "permission.asked", "session_id": "s1",
                "data": {"tool": "bash", "args": {"command": "rm -rf build"}}}),
        &lookup,
        &not_busy,
    );
    service.observe(
        &json!({"type": "question.asked", "session_id": "s1",
                "data": {"id": "q1", "questions": [{"id": "db", "question": "Which database?"}]}}),
        &lookup,
        &not_busy,
    );
    service.drain().await;
    assert_eq!(
        sender.payloads(),
        vec![
            json!({"title": "Fix tests", "body": "rm -rf build", "sessionId": "s1", "tag": "permission:s1", "kind": "permission"}),
            json!({"title": "Fix tests", "body": "Which database?", "sessionId": "s1", "tag": "question:s1", "kind": "question"}),
        ]
    );
    service.close().await;
}

#[tokio::test]
async fn general_sessions_send_no_notifications() {
    let dir = tempdir().unwrap();
    let sender = Arc::new(Recording::default());
    let service = PushService::new(Some(dir.path().join("push")), sender.clone(), None, TestClock::new(1.0).clock());
    service.subscribe(&sub()).unwrap();
    let lookup = |id: Option<&str>| id.map(|id| SessionInfo { general: id == "nex", ..info(id, "Title") });
    let not_busy = |_: &str| false;
    for id in ["nex", "work"] {
        for event in [
            json!({"type": "session.status", "session_id": id, "data": {"status": "busy"}}),
            json!({"type": "session.status", "session_id": id, "data": {"status": "idle"}}),
            json!({"type": "permission.asked", "session_id": id, "data": {"tool": "bash", "args": {"command": "ls"}}}),
            json!({"type": "question.asked", "session_id": id, "data": {"questions": [{"question": "Which?"}]}}),
            json!({"type": "automation.notified", "data": {"name": "Daily", "message": "Done", "session": id}}),
        ] {
            service.observe(&event, &lookup, &not_busy);
        }
    }
    service.drain().await;
    let sent = sender.payloads();
    assert_eq!(sent.len(), 4);
    assert!(sent.iter().all(|p| p["sessionId"] == "work"));
    service.close().await;
}

#[tokio::test]
async fn finished_sends_once_when_the_root_goes_idle_and_failures_do_not_leak() {
    let dir = tempdir().unwrap();
    let sender = Arc::new(Recording::default());
    let service = PushService::new(Some(dir.path().join("push")), sender.clone(), None, TestClock::new(1.0).clock());
    service.subscribe(&sub()).unwrap();
    let info_of = |sid: Option<&str>| {
        sid.map(|_| SessionInfo {
            id: "child".into(),
            title: "Child task".into(),
            root_id: "root".into(),
            root_title: "Build the thing".into(),
            general: false,
        })
    };
    let busy = std::sync::atomic::AtomicBool::new(true);
    let busy_of = |_: &str| busy.load(std::sync::atomic::Ordering::SeqCst);
    service.observe(
        &json!({"type": "session.status", "session_id": "root", "data": {"status": "busy"}}),
        &info_of,
        &busy_of,
    );
    service.observe(
        &json!({"type": "session.status", "session_id": "child", "data": {"status": "idle"}}),
        &info_of,
        &busy_of,
    );
    service.drain().await;
    assert!(sender.payloads().is_empty());
    busy.store(false, std::sync::atomic::Ordering::SeqCst);
    service.observe(
        &json!({"type": "session.error", "session_id": "child",
                            "data": {"kind": "provider", "message": "provider returned 500"}}),
        &info_of,
        &busy_of,
    );
    service.observe(
        &json!({"type": "session.status", "session_id": "child", "data": {"status": "idle"}}),
        &info_of,
        &busy_of,
    );
    service.observe(
        &json!({"type": "session.status", "session_id": "root", "data": {"status": "idle"}}),
        &info_of,
        &busy_of,
    );
    service.observe(
        &json!({"type": "session.status", "session_id": "root", "data": {"status": "idle"}}),
        &info_of,
        &busy_of,
    );
    service.drain().await;
    assert_eq!(
        sender.payloads(),
        vec![json!({"title": "Build the thing", "body": "Failed: provider returned 500", "sessionId": "root",
                    "tag": "finished:root", "kind": "finished"})]
    );
    // A following turn without an error says Finished.
    service.observe(
        &json!({"type": "session.status", "session_id": "root", "data": {"status": "busy"}}),
        &info_of,
        &busy_of,
    );
    service.observe(
        &json!({"type": "session.status", "session_id": "root", "data": {"status": "idle"}}),
        &info_of,
        &busy_of,
    );
    service.drain().await;
    assert_eq!(sender.payloads()[1]["body"], "Finished");
    service.close().await;
}

#[tokio::test]
async fn scheduled_send_and_automation_notifications() {
    let dir = tempdir().unwrap();
    let sender = Arc::new(Recording::default());
    let service = PushService::new(Some(dir.path().join("push")), sender.clone(), None, TestClock::new(1.0).clock());
    service.subscribe(&sub()).unwrap();
    let none = |_: Option<&str>| None;
    let no = |_: &str| false;
    let record = json!({"id": "ss1", "project": "proj_1", "project_name": "Design system", "state": "failed",
                        "dismissed": false, "error": "provider auth failed", "session_id": null});
    let mut dismissed = record.clone();
    dismissed["dismissed"] = json!(true);
    for r in [record.clone(), record.clone(), dismissed] {
        service.observe(&json!({"type": "scheduled_send.updated", "data": {"scheduled_send": r}}), &none, &no);
    }
    service.observe(
        &json!({"type": "scheduled_send.updated", "data": {"scheduled_send": {
            "id": "ss2", "project": "proj_1", "project_name": null, "state": "failed", "error": "interrupted"}}}),
        &none,
        &no,
    );
    for state in ["pending", "sent", "cancelled"] {
        service.observe(
            &json!({"type": "scheduled_send.updated", "data": {"scheduled_send": {
                "id": "ss3", "project": "proj_1", "state": state}}}),
            &none,
            &no,
        );
    }
    let payloads_after = |sender: &Recording, count: usize| -> Vec<Value> { sender.payloads()[count..].to_vec() };
    service.drain().await;
    assert_eq!(
        payloads_after(&sender, 0),
        vec![
            json!({"title": "Scheduled message not sent", "body": "Design system: provider auth failed",
                   "sessionId": null, "tag": "scheduled:ss1", "kind": "scheduled"}),
            json!({"title": "Scheduled message not sent", "body": "proj_1: interrupted",
                   "sessionId": null, "tag": "scheduled:ss2", "kind": "scheduled"}),
        ]
    );
    service.observe(
        &json!({"type": "automation.notified", "data": {"id": "a1", "name": "Daily report", "title": "Report ready",
            "message": "First line\nSecond line", "session": "run1", "source": "agent"}}),
        &none,
        &no,
    );
    service.observe(
        &json!({"type": "automation.notified", "data": {"id": "a1", "name": "Daily report",
            "message": "Run failed", "session": null, "source": "nexus"}}),
        &none,
        &no,
    );
    service.drain().await;
    let sent = sender.payloads()[2..].to_vec();
    assert_eq!(sent[0]["title"], "Report ready");
    assert_eq!(sent[0]["body"], "First line\nSecond line");
    assert_eq!(sent[0]["sessionId"], "run1");
    assert!(sent[0]["tag"].as_str().unwrap().starts_with("automation:"));
    assert_ne!(sent[0]["tag"], sent[1]["tag"]);
    assert_eq!(sent[1]["title"], "Daily report");
    assert_eq!(sent[1]["body"], "Run failed");
    assert_eq!(sent[1]["sessionId"], Value::Null);
    service.close().await;
}

#[tokio::test]
async fn expired_subscription_is_dropped_and_other_failures_keep_it() {
    for status in [404, 410] {
        let dir = tempdir().unwrap();
        let sender = Arc::new(Recording::default());
        *lock(&sender.fail) = Some(PushError::status(status, "gone"));
        let service = PushService::new(Some(dir.path().join("push")), sender, None, TestClock::new(1.0).clock());
        service.subscribe(&sub()).unwrap();
        assert_eq!(service.send_test().await.unwrap(), json!({"sent": 0, "failed": 1}));
        assert!(service.subscriptions().is_empty());
    }
    let dir = tempdir().unwrap();
    let sender = Arc::new(Recording::default());
    *lock(&sender.fail) = Some(PushError::status(500, "server error"));
    let service = PushService::new(Some(dir.path().join("push")), sender, None, TestClock::new(1.0).clock());
    service.subscribe(&sub()).unwrap();
    assert_eq!(service.send_test().await.unwrap(), json!({"sent": 0, "failed": 1}));
    assert_eq!(service.subscriptions(), vec![sub()]);
    let empty = PushService::new(
        Some(dir.path().join("empty")),
        Arc::new(Recording::default()),
        None,
        TestClock::new(1.0).clock(),
    );
    assert_eq!(empty.send_test().await.unwrap(), json!({"sent": 0, "failed": 0}));
}

#[tokio::test]
async fn no_subscriptions_is_a_no_op_and_presence_suppresses() {
    let dir = tempdir().unwrap();
    let sender = Arc::new(Recording::default());
    let service = PushService::new(Some(dir.path().join("push")), sender.clone(), None, TestClock::new(1.0).clock());
    let lookup = |_: Option<&str>| Some(info("s1", "Fix tests"));
    let no = |_: &str| false;
    service.observe(&json!({"type": "question.asked", "session_id": "s1", "data": {}}), &lookup, &no);
    service.drain().await;
    assert_eq!(service.send_test().await.unwrap(), json!({"sent": 0, "failed": 0}));
    assert!(sender.payloads().is_empty());

    for client in ["rune-desktop", "rune-web", "tui", "other-client", "rune-phone"] {
        let dir = tempdir().unwrap();
        let sender = Arc::new(Recording::default());
        let clock = TestClock::new(1000.0);
        let service =
            PushService::with_clock(Some(dir.path().join("push")), sender.clone(), None, clock.clock(), clock.clock());
        service.subscribe(&sub()).unwrap();
        service.record_presence(client);
        service.observe(&json!({"type": "question.asked", "session_id": "s1", "data": {}}), &lookup, &no);
        service.drain().await;
        if client == "rune-phone" {
            assert_eq!(sender.payloads().len(), 1, "{client}");
        } else {
            assert!(sender.payloads().is_empty(), "{client}");
            assert_eq!(service.send_test().await.unwrap(), json!({"sent": 1, "failed": 0}));
            clock.advance(PRESENCE_WINDOW);
            service.observe(&json!({"type": "question.asked", "session_id": "s1", "data": {}}), &lookup, &no);
            service.drain().await;
            let kinds: Vec<String> = sender.payloads().iter().map(|p| p["kind"].as_str().unwrap().to_owned()).collect();
            assert_eq!(kinds, vec!["test", "question"], "{client}");
        }
        service.close().await;
    }
}

#[test]
fn approval_and_question_lines() {
    assert_eq!(compact_approval(&json!({"tool": "bash", "args": {"command": "rm -rf build"}})), "rm -rf build");
    assert_eq!(compact_approval(&json!({"tool": "bash", "args": {"cmd": "ls"}})), "ls");
    assert_eq!(compact_approval(&json!({"reason": "  why  ", "tool": "x"})), "why");
    assert_eq!(
        compact_approval(&json!({"tool": "patch", "args": {"patch": "diff\n*** Update File: src/a.rs\n+x"}})),
        "src/a.rs"
    );
    assert_eq!(compact_approval(&json!({"tool": "read", "args": {"file_path": "/a/b"}})), "/a/b");
    assert_eq!(compact_approval(&json!({"tool": "x", "args": {"z": 1}})), "1");
    assert_eq!(compact_approval(&json!({"tool": "bash"})), "bash");
    assert_eq!(compact_approval(&json!({})), "Nexus needs your approval");
    assert_eq!(compact_approval(&json!({"args": {"z": [1, "é"]}})), "[1, \"é\"]");
    let long = "a".repeat(300);
    assert_eq!(compact_approval(&json!({"reason": long})).chars().count(), 200);
    assert_eq!(question_text(&json!({})), "Nexus has a question");
    assert_eq!(question_text(&json!({"questions": [{"question": "Which?"}, {"question": "Two"}]})), "Which? (+1 more)");
    let payload = Notification {
        kind: "test".into(),
        title: "Nexus".into(),
        body: "Test notification".into(),
        session_id: None,
        tag: "test".into(),
    };
    assert_eq!(
        Value::Object(payload.payload()),
        json!({"title": "Nexus", "body": "Test notification", "sessionId": null, "tag": "test", "kind": "test"})
    );
}

#[tokio::test]
async fn web_push_names_itself() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let mut stream = listener.accept().unwrap().0;
        let mut head = Vec::new();
        let mut chunk = [0; 1024];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut chunk).unwrap();
            head.extend_from_slice(&chunk[..n]);
        }
        stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
        String::from_utf8(head).unwrap()
    });
    let _ = super::push::WebPushSender::default().client.get(url).send().await;
    assert!(server.join().unwrap().contains("user-agent: python-requests/2.34.2\r\n"));
}
