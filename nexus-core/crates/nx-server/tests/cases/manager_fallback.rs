//! The Manager's fallback model end to end: config, consent, the snapshot record and real turns on mock providers.

use std::collections::HashSet;
use std::sync::Mutex;

use super::*;

#[derive(Default)]
struct Calls {
    log: Mutex<Vec<String>>,
    fail: Mutex<HashSet<String>>,
    auth_fail: Mutex<HashSet<String>>,
}

impl Calls {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
    fn fail(&self, reference: &str) {
        self.fail.lock().unwrap().insert(reference.to_owned());
    }
    fn auth_fail(&self, reference: &str) {
        self.auth_fail.lock().unwrap().insert(reference.to_owned());
    }
    fn recover(&self, reference: &str) {
        self.fail.lock().unwrap().remove(reference);
        self.auth_fail.lock().unwrap().remove(reference);
    }
}

struct ScriptedManager(Arc<Calls>);

impl Provider for ScriptedManager {
    fn name(&self) -> &str {
        "scripted-manager"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, request: Request) -> ProviderEvents {
        let reference = request.model.clone();
        self.0.log.lock().unwrap().push(reference.clone());
        let auth_failure = self.0.auth_fail.lock().unwrap().contains(&reference);
        let failure = self.0.fail.lock().unwrap().contains(&reference);
        if auth_failure {
            let mut error = ProviderError::new(format!("{reference}: not logged in; run `nexus login`"));
            error.network_kind = Some("AuthError".into());
            return Box::pin(futures::stream::iter(vec![Err(error)]));
        }
        if failure {
            return Box::pin(futures::stream::iter(vec![Err(ProviderError::new(format!(
                "{reference}: unavailable before a response"
            )))]));
        }
        let text = format!("answer from {reference}");
        let events = vec![
            Ok(Event::TextDelta { text: text.clone() }),
            Ok(Event::PartDone(Part::Text(Text::new(text)))),
            Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
        ];
        Box::pin(futures::stream::iter(events))
    }
}

/// OPENAI_API_KEY makes the openai fallback signed in; provider calls still go to the scripted model.
fn signed_in_openai() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe { std::env::set_var("OPENAI_API_KEY", "test-key") });
}

async fn configure(app: &Arc<App>, primary: &str, fallback: &str) {
    let current = json_body(&get(app, "/api/config").await.1);
    let patch = json!({
        "expected_revision": current["revision"],
        "set": {
            "manager.enabled": true, "manager.model": primary, "manager.fallback_model": fallback,
            "manager.mode": "duplex", "manager.live_warm": false, "manager.duplex_url": "ws://127.0.0.1:9/voice"
        }
    });
    let (status, body) = send(app, "PATCH", "/api/config", patch).await;
    assert_eq!(status, 200, "{body}");
}

async fn accept(app: &Arc<App>, provider: Option<&str>) -> Value {
    let status = json_body(&get(app, "/api/manager").await.1);
    let version = match provider {
        Some(_) => status["fallback"]["consent"]["version"].as_i64(),
        None => status["consent"]["version"].as_i64(),
    }
    .unwrap_or(1);
    let mut body = json!({"accept": true, "version": version});
    if let Some(provider) = provider {
        body["provider"] = json!(provider);
    }
    let (code, response) = send(app, "POST", "/api/manager/consent", body).await;
    assert_eq!(code, 200, "{response}");
    response
}

struct ManagerEnv {
    env: Env,
    stream_id: String,
    _stream: EventStream,
    calls: Arc<Calls>,
}

async fn manager_env(primary: &str, fallback: &str) -> ManagerEnv {
    signed_in_openai();
    let env = env();
    let calls = Arc::new(Calls::default());
    let provider: Arc<dyn Provider> = Arc::new(ScriptedManager(calls.clone()));
    env.runtime.set_providers(Arc::new(move |reference| Some((provider.clone(), reference.to_owned()))));
    configure(&env.app, primary, fallback).await;
    let mut stream = EventStream::open(&env.store, &env.runtime.bus, None, None).unwrap();
    let stream_id = stream.stream_id.clone();
    env.app.client_views.attach(&mut stream);
    ManagerEnv { env, stream_id, _stream: stream, calls }
}

async fn start(m: &ManagerEnv) {
    let (status, body) = send(
        &m.env.app,
        "POST",
        "/api/manager/start",
        json!({"stream_id": m.stream_id, "client_id": "tui", "audio": false}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

async fn manager_status(app: &Arc<App>) -> Value {
    json_body(&get(app, "/api/manager").await.1)
}

async fn episode_id(app: &Arc<App>) -> String {
    for _ in 0..200 {
        let episodes = json_body(&get(app, "/api/manager/episode").await.1);
        if let Some(id) = episodes.as_array().and_then(|list| list.first()).and_then(|row| row["id"].as_str()) {
            return id.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no Manager episode was created");
}

async fn settle(app: &Arc<App>, runtime: &Runtime, episode: &str, calls: usize, log: &Calls) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while log.log().len() < calls && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    loop {
        let status = manager_status(app).await;
        if !runtime.has_turn(episode) && status["working"] == json!(false) && status["call"]["phase"] == json!("idle") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the Manager turn did not settle: {status}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn say(m: &ManagerEnv, text: &str, expected_calls: usize) -> String {
    let (status, body) = send(
        &m.env.app,
        "POST",
        "/api/manager/say",
        json!({"stream_id": m.stream_id, "text": text, "source": "typed"}),
    )
    .await;
    assert_eq!(status, 202, "{body}");
    let episode = episode_id(&m.env.app).await;
    settle(&m.env.app, &m.env.runtime, &episode, expected_calls, &m.calls).await;
    episode
}

#[tokio::test]
async fn primary_failure_answers_on_fallback_then_the_next_turn_tries_the_primary_again() {
    let _lock = settings_lock().lock().await;
    let m = manager_env("codex/primary", "openai/gpt-6-luna").await;
    let before_start = manager_status(&m.env.app).await;
    assert_eq!(before_start["fallback"]["model"], json!("openai/gpt-6-luna"));
    let (status, refused) = send(
        &m.env.app,
        "POST",
        "/api/manager/start",
        json!({"stream_id": m.stream_id, "client_id": "tui", "audio": false}),
    )
    .await;
    assert_eq!((status, &refused["code"]), (409, &json!("consent_required")), "{refused}");
    accept(&m.env.app, None).await;
    accept(&m.env.app, Some("openai")).await;
    let status = manager_status(&m.env.app).await;
    assert_eq!((&status["fallback"]["usable"], &status["fallback"]["reason"]), (&json!(true), &json!("")), "{status}");
    assert_eq!(status["fallback"]["consent"]["provider"], json!("openai"));
    assert_eq!(status["fallback"]["consent"]["required"], json!(false));
    start(&m).await;

    m.calls.fail("codex/primary");
    let episode = say(&m, "first question", 2).await;
    assert_eq!(m.calls.log(), vec!["codex/primary".to_owned(), "openai/gpt-6-luna".to_owned()]);
    let status = manager_status(&m.env.app).await;
    assert!(status["call"]["error"].is_null(), "{status}");
    let fallback_events = m.env.store.db().events(&episode, 0, 100, Some(&["model_fallback"])).unwrap();
    assert!(!fallback_events.is_empty(), "no model_fallback event was recorded");
    let messages: Vec<String> = m
        .env
        .store
        .db()
        .messages(&episode)
        .unwrap()
        .into_iter()
        .map(|stored| {
            stored
                .message
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(text) => Some(text.text.clone()),
                    _ => None,
                })
                .collect::<String>()
        })
        .collect();
    assert!(messages.iter().any(|text| text.contains("answer from openai/gpt-6-luna")), "{messages:?}");

    // The next turn asks the primary again; once it works, no fallback is used and the session stays primary.
    m.calls.recover("codex/primary");
    say(&m, "second question", 3).await;
    assert_eq!(m.calls.log(), vec!["codex/primary", "openai/gpt-6-luna", "codex/primary"]);
    let stored = m.env.store.db().session(&episode).unwrap().unwrap();
    assert_eq!(stored.model, "codex/primary");
}

#[tokio::test]
async fn empty_and_equal_fallbacks_are_not_used() {
    let _lock = settings_lock().lock().await;
    let m = manager_env("codex/primary", "").await;
    accept(&m.env.app, None).await;
    let status = manager_status(&m.env.app).await;
    assert_eq!(status["fallback"]["model"], json!(""));
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["consent"].is_null());
    start(&m).await;
    m.calls.fail("codex/primary");
    let episode = say(&m, "one", 1).await;
    assert_eq!(m.calls.log(), vec!["codex/primary"]);
    let snapshot = m.env.store.db().snapshot(&episode).unwrap().unwrap();
    assert!(snapshot.get("model_fallbacks").is_none(), "{snapshot}");

    let m = manager_env("codex/primary", "codex/primary").await;
    accept(&m.env.app, None).await;
    let status = manager_status(&m.env.app).await;
    assert_eq!(status["fallback"]["model"], json!("codex/primary"));
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["reason"].as_str().unwrap().contains("same as the primary"), "{status}");
    start(&m).await;
    m.calls.fail("codex/primary");
    let episode = say(&m, "one", 1).await;
    assert_eq!(m.calls.log(), vec!["codex/primary"]);
    let snapshot = m.env.store.db().snapshot(&episode).unwrap().unwrap();
    assert_eq!(snapshot["model_fallbacks"]["models"], json!([]));
    assert_eq!(snapshot["model_fallbacks"]["skipped"], json!([]));
}

#[tokio::test]
async fn missing_fallback_consent_skips_the_fallback_and_reports_why_without_blocking_the_call() {
    let _lock = settings_lock().lock().await;
    let m = manager_env("codex/primary", "copilot/gpt-6-luna").await;
    accept(&m.env.app, None).await;
    start(&m).await;
    let status = manager_status(&m.env.app).await;
    assert_eq!(status["fallback"]["model"], json!("copilot/gpt-6-luna"));
    assert_eq!(status["fallback"]["usable"], json!(false));
    assert!(status["fallback"]["reason"].as_str().unwrap().contains("privacy notice"), "{status}");
    assert_eq!(status["fallback"]["consent"]["provider"], json!("copilot"));
    assert_eq!(status["fallback"]["consent"]["required"], json!(true));
    assert!(status["fallback"]["consent"]["notice"].as_str().unwrap().contains("GitHub Copilot"));

    m.calls.fail("codex/primary");
    let episode = say(&m, "hello", 1).await;
    assert_eq!(m.calls.log(), vec!["codex/primary"]);
    let status = manager_status(&m.env.app).await;
    assert!(!status["call"]["error"].is_null(), "{status}");
    let snapshot = m.env.store.db().snapshot(&episode).unwrap().unwrap();
    assert_eq!(snapshot["model_fallbacks"]["models"], json!([]));
    assert_eq!(snapshot["model_fallbacks"]["skipped"], json!(["copilot/gpt-6-luna"]));
    assert!(m.env.store.db().events(&episode, 0, 100, Some(&["model_fallback"])).unwrap().is_empty());
}

#[tokio::test]
async fn a_signed_out_primary_uses_the_fallback() {
    let _lock = settings_lock().lock().await;
    let m = manager_env("copilot/primary", "openai/gpt-6-luna").await;
    accept(&m.env.app, None).await;
    accept(&m.env.app, Some("openai")).await;
    let status = manager_status(&m.env.app).await;
    assert_eq!(status["fallback"]["usable"], json!(true), "{status}");
    start(&m).await;
    m.calls.auth_fail("copilot/primary");
    let episode = say(&m, "hello", 2).await;
    assert_eq!(m.calls.log(), vec!["copilot/primary", "openai/gpt-6-luna"]);
    let status = manager_status(&m.env.app).await;
    assert!(status["call"]["error"].is_null(), "{status}");
    let fallback_events = m.env.store.db().events(&episode, 0, 100, Some(&["model_fallback"])).unwrap();
    assert_eq!(fallback_events.len(), 1, "{fallback_events:?}");
}

#[tokio::test]
async fn both_models_failing_reports_both_names() {
    let _lock = settings_lock().lock().await;
    let m = manager_env("codex/primary", "openai/gpt-6-luna").await;
    accept(&m.env.app, None).await;
    accept(&m.env.app, Some("openai")).await;
    start(&m).await;
    m.calls.fail("codex/primary");
    m.calls.fail("openai/gpt-6-luna");
    let episode = say(&m, "hello", 2).await;
    assert_eq!(m.calls.log(), vec!["codex/primary", "openai/gpt-6-luna"]);
    let status = manager_status(&m.env.app).await;
    let error = &status["call"]["error"];
    assert_eq!(error["code"], json!("model_failed"), "{status}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("codex/primary") && message.contains("openai/gpt-6-luna"), "{message}");
    assert!(!m.env.store.db().events(&episode, 0, 100, Some(&["model_fallback"])).unwrap().is_empty());
}

#[tokio::test]
async fn changing_the_setting_applies_to_the_next_turn_of_an_open_episode() {
    let _lock = settings_lock().lock().await;
    let m = manager_env("codex/primary", "").await;
    accept(&m.env.app, None).await;
    start(&m).await;
    let episode = say(&m, "first", 1).await;
    assert_eq!(m.calls.log(), vec!["codex/primary"]);
    let before = m.env.store.db().snapshot(&episode).unwrap().unwrap();
    assert!(before.get("model_fallbacks").is_none());

    configure(&m.env.app, "codex/primary", "openai/gpt-6-luna").await;
    accept(&m.env.app, Some("openai")).await;
    let status = manager_status(&m.env.app).await;
    assert_eq!(status["fallback"]["usable"], json!(true), "{status}");
    m.calls.fail("codex/primary");
    let again = say(&m, "second", 3).await;
    assert_eq!(again, episode, "a new episode was created");
    assert_eq!(m.calls.log(), vec!["codex/primary", "codex/primary", "openai/gpt-6-luna"]);
    let after = m.env.store.db().snapshot(&episode).unwrap().unwrap();
    assert_eq!(after["model_fallbacks"]["models"], json!(["openai/gpt-6-luna"]));
    assert_eq!(after["system_prompt"], before["system_prompt"]);
    assert_eq!(after["tool_definitions"], before["tool_definitions"]);
    assert_eq!(after["tools"], before["tools"]);
}
