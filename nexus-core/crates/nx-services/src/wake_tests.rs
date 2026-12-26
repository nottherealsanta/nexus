use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::wake::{
    DETACH_GRACE_SECONDS, HEARTBEAT_SECONDS, LEASE_TTL_SECONDS, Streams, WakeService, parse_body, text_field,
};
use crate::testing::TestClock;
use crate::testing::TestEvents;
use crate::util::{Clock, lock};

struct FakeStreams {
    open: Mutex<HashMap<String, Value>>,
}

impl FakeStreams {
    fn new() -> Arc<Self> {
        Arc::new(Self { open: Mutex::new(HashMap::new()) })
    }

    fn attach(&self, stream_id: &str, client_id: &str) {
        lock(&self.open).insert(stream_id.to_owned(), json!({"client_id": client_id}));
    }

    fn detach(&self, stream_id: &str) {
        lock(&self.open).remove(stream_id);
    }
}

impl Streams for FakeStreams {
    fn has_stream(&self, stream_id: &str) -> bool {
        lock(&self.open).contains_key(stream_id)
    }

    fn view_for(&self, stream_id: &str) -> Value {
        lock(&self.open).get(stream_id).cloned().unwrap_or(Value::Null)
    }
}

struct Api {
    service: WakeService,
    events: Arc<TestEvents>,
    streams: Arc<FakeStreams>,
    clock: TestClock,
    holds: Arc<Mutex<Vec<bool>>>,
}

fn api(streams: Arc<FakeStreams>) -> Api {
    let events = TestEvents::new();
    let clock = TestClock::new(1000.0);
    let service = WakeService::with_clocks(
        Some(events.clone()),
        Some(streams.clone()),
        clock.clock(),
        clock.clock(),
    );
    let holds = Arc::new(Mutex::new(Vec::new()));
    let recorded = holds.clone();
    service.set_hold_callback(Some(Arc::new(move |held| lock(&recorded).push(held))));
    Api { service, events, streams, clock, holds }
}

fn acquire(api: &Api, stream: &str, client: &str) -> String {
    let body = api.service.acquire(client, stream).expect("acquire");
    assert_eq!(body["lease_seconds"], LEASE_TTL_SECONDS);
    assert_eq!(body["heartbeat_seconds"], HEARTBEAT_SECONDS);
    let token = body["token"].as_str().unwrap();
    assert!(token.len() >= 16);
    token.to_owned()
}

#[test]
fn listener_acquire_get_event_and_latest_wins() {
    let streams = FakeStreams::new();
    streams.attach("s1", "tui");
    streams.attach("s2", "rune");
    let api = api(streams);
    assert_eq!(api.service.listener_state(), json!({"holder_client_id": null, "since": null}));
    let first = acquire(&api, "s1", "tui");
    assert_eq!(api.service.listener_state(), json!({"holder_client_id": "tui", "since": 1000.0}));
    let events = api.events.of_kind("wake.listener");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["data"], json!({"holder_client_id": "tui", "since": 1000.0}));
    assert_eq!(&*lock(&api.holds), &vec![true]);
    api.clock.advance(5.0);
    let second = acquire(&api, "s2", "rune");
    assert_ne!(first, second);
    assert_eq!(api.service.listener_state()["holder_client_id"], "rune");
    assert_eq!(api.events.of_kind("wake.listener").len(), 2);
    assert_eq!(&*lock(&api.holds), &vec![true]);
    let error = api.service.heartbeat(&json!(first)).unwrap_err();
    assert_eq!(error.status(), 409);
    assert_eq!(error.envelope()["code"], "not_holder");
}

#[test]
fn heartbeat_renews_lease_until_expiry() {
    let api = api(FakeStreams::new());
    let token = acquire(&api, "s1", "tui");
    api.clock.advance(LEASE_TTL_SECONDS - 1.0);
    api.service.heartbeat(&json!(token)).unwrap();
    api.clock.advance(LEASE_TTL_SECONDS - 1.0);
    assert_eq!(api.service.listener_state()["holder_client_id"], "tui");
    api.clock.advance(1.0);
    assert_eq!(api.service.listener_state(), json!({"holder_client_id": null, "since": null}));
    assert_eq!(api.events.of_kind("wake.listener").last().unwrap()["data"]["holder_client_id"], Value::Null);
    assert_eq!(&*lock(&api.holds), &vec![true, false]);
    let error = api.service.detect(&json!(token), &json!("nexus"), &json!(0.9), &json!("t")).unwrap_err();
    assert_eq!(error.status(), 409);
    assert_eq!(error.envelope()["code"], "not_holder");
}

#[test]
fn release_is_idempotent_and_publishes() {
    let api = api(FakeStreams::new());
    let token = acquire(&api, "s1", "tui");
    api.service.release(&json!(token)).unwrap();
    api.service.release(&json!(token)).unwrap();
    assert_eq!(api.service.listener_state()["holder_client_id"], Value::Null);
    assert_eq!(api.events.of_kind("wake.listener").len(), 2);
    assert_eq!(&*lock(&api.holds), &vec![true, false]);
    api.service.require_holder(&json!(token)).unwrap_err();
    assert_eq!(
        api.service.require_holder(&json!("short")).unwrap_err().status(),
        400
    );
}

#[test]
fn stream_detach_gets_grace_then_releases() {
    let streams = FakeStreams::new();
    streams.attach("s1", "tui");
    let api = api(streams.clone());
    let token = acquire(&api, "s1", "tui");
    api.clock.advance(5.0);
    api.service.on_stream_detached("s1");
    api.clock.advance(DETACH_GRACE_SECONDS - 1.0);
    assert_eq!(api.service.listener_state()["holder_client_id"], "tui");
    let error = api.service.heartbeat(&json!(token)).unwrap_err();
    assert_eq!(error.envelope()["code"], "stream_detached");
    api.clock.advance(1.0);
    assert_eq!(api.service.listener_state()["holder_client_id"], Value::Null);
    // An unknown stream or wrong label is refused.
    assert_eq!(api.service.acquire("tui", "nope").unwrap_err().envelope()["code"], "stream_closed");
    assert_eq!(api.service.acquire("rune", "s1").unwrap_err().envelope()["code"], "client_mismatch");
    streams.attach("s2", "");
    assert_eq!(api.service.acquire("tui", "s2").unwrap_err().envelope()["code"], "stream_unbound");
}

#[test]
fn detection_from_holder_publishes_exact_event_and_bad_bodies_fail() {
    let api = api(FakeStreams::new());
    let token = acquire(&api, "s1", "tui");
    api.service.detect(&json!(token), &json!("hey_nexus"), &json!(0.83), &json!("2026-11-28T10:00:00Z")).unwrap();
    let events = api.events.of_kind("wake.detected");
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["data"],
        json!({"client_id": "tui", "phrase": "hey_nexus", "score": 0.83, "at": "2026-11-28T10:00:00Z"})
    );
    assert_eq!(events[0]["id"], Value::Null);
    assert_eq!(events[0]["session_id"], Value::Null);
    // Non-holder or bad body.
    let other = {
        let mut streams = FakeStreams::new();
        streams.attach("s9", "other");
        let _ = &mut streams;
        api.streams.attach("s9", "other");
        acquire(&api, "s9", "other")
    };
    assert_eq!(
        api.service.detect(&json!(other), &json!("nexus"), &json!(0.5), &json!(1.0)).unwrap_err().envelope()["code"],
        "not_holder"
    );
    let holder = acquire(&api, "s1", "tui");
    for (phrase, score, at) in [
        (json!("wrong"), json!(0.5), json!(1.0)),
        (json!("nexus"), json!("0.5"), json!(1.0)),
        (json!("nexus"), json!(1.5), json!(1.0)),
        (json!("nexus"), json!(0.5), json!(true)),
        (json!("nexus"), json!(0.5), json!("")),
        (json!("nexus"), json!(0.5), json!("x".repeat(129))),
        (json!("nexus"), json!(0.5), json!([])),
    ] {
        let error = api.service.detect(&json!(holder), &phrase, &score, &at).unwrap_err();
        assert_eq!(error.status(), 400, "{phrase} {score} {at}");
    }
    assert_eq!(api.service.detect(&json!("short"), &json!("nexus"), &json!(0.5), &json!(1.0)).unwrap_err().status(), 400);
}

#[test]
fn playback_aggregates_two_clients_and_clears_on_detach() {
    let streams = FakeStreams::new();
    streams.attach("s1", "tui");
    streams.attach("s2", "rune");
    let api = api(streams.clone());
    assert_eq!(api.service.playback_state(), json!({"playing": false, "client_ids": []}));
    let state = api.service.set_playback("tui", "s1", true).unwrap();
    assert_eq!(state, json!({"playing": true, "client_ids": ["tui"]}));
    let state = api.service.set_playback("rune", "s2", true).unwrap();
    assert_eq!(state, json!({"playing": true, "client_ids": ["rune", "tui"]}));
    assert_eq!(api.events.of_kind("voice.playback").len(), 2);
    api.service.set_playback("tui", "s1", true).unwrap();
    assert_eq!(api.events.of_kind("voice.playback").len(), 2);
    let state = api.service.set_playback("tui", "s1", false).unwrap();
    assert_eq!(state, json!({"playing": true, "client_ids": ["rune"]}));
    api.service.on_stream_detached("s2");
    assert_eq!(api.service.playback_state(), json!({"playing": false, "client_ids": []}));
    // A stream that closes without a detach drops out on the next sweep.
    streams.attach("s3", "tui");
    api.service.set_playback("tui", "s3", true).unwrap();
    streams.detach("s3");
    api.service.sweep();
    assert_eq!(api.service.playback_state(), json!({"playing": false, "client_ids": []}));
    // Wrong label, bad body.
    assert_eq!(api.service.set_playback("rune", "s1", true).unwrap_err().envelope()["code"], "client_mismatch");
    assert_eq!(api.service.set_playback("tui", "s1", false).unwrap()["client_ids"].as_array().unwrap().len(), 0);
}

#[test]
fn pick_acknowledgement_avoids_repeating_the_last() {
    let api = api(FakeStreams::new());
    let phrases: Vec<String> = vec!["Alpha".into(), "Beta".into()];
    let first = api.service.pick_acknowledgement(&phrases).unwrap().unwrap();
    let second = api.service.pick_acknowledgement(&phrases).unwrap().unwrap();
    let third = api.service.pick_acknowledgement(&phrases).unwrap().unwrap();
    assert_ne!(first, second);
    assert_eq!(first, third);
    assert!(api.service.pick_acknowledgement(&[]).unwrap().is_none());
}

#[test]
fn route_body_helpers() {
    let body = parse_body(b"{}").unwrap();
    let long = vec![b'x'; super::wake::MAX_WAKE_JSON + 1];
    assert!(parse_body(&long).unwrap_err().message().contains("too large"));
    assert!(parse_body(b"[]").unwrap_err().message().contains("JSON object"));
    assert!(parse_body(b"").unwrap().is_empty());
    assert_eq!(text_field(&body, "x").unwrap_err().message(), "x must be a string");
    let _: Clock = TestClock::new(1.0).clock();
}
