//! HTTP contract for `POST/GET /api/manager/message`: validation, 404, disabled, consent and one real turn.

use std::sync::Arc;

use nx_types::Provider;
use serde_json::{Value, json};

use super::*;

struct ScriptedManager;

impl Provider for ScriptedManager {
    fn name(&self) -> &str {
        "scripted-manager"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    fn stream(&self, request: Request) -> ProviderEvents {
        let text = format!("answer from {}", request.model);
        let events = vec![
            Ok(Event::TextDelta { text: text.clone() }),
            Ok(Event::PartDone(Part::Text(Text::new(text)))),
            Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
        ];
        Box::pin(futures::stream::iter(events))
    }
}

async fn set_manager(app: &Arc<App>, enabled: bool, model: &str) {
    let current = json_body(&get(app, "/api/config").await.1);
    let patch = json!({
        "expected_revision": current["revision"],
        "set": {
            "manager.enabled": enabled, "manager.model": model, "manager.mode": "duplex",
            "manager.live_warm": false
        }
    });
    let (status, body) = send(app, "PATCH", "/api/config", patch).await;
    assert_eq!(status, 200, "{body}");
}

async fn accept_manager_consent(app: &Arc<App>) {
    let status = json_body(&get(app, "/api/manager").await.1);
    let version = status["consent"]["version"].as_i64().unwrap_or(1);
    let (code, body) = send(app, "POST", "/api/manager/consent", json!({"accept": true, "version": version})).await;
    assert_eq!(code, 200, "{body}");
}

fn message_body(id: &str) -> Value {
    json!({"origin": "whatsapp", "message_id": id, "text": "hello from the bridge"})
}

#[tokio::test]
async fn message_route_validates_404s_and_reports_manager_disabled() {
    let _lock = settings_lock().lock().await;
    let env = env();
    set_manager(&env.app, false, "codex/primary").await;
    let bad = [
        json!({"origin": "telegram", "message_id": "m1", "text": "hi"}),
        json!({"message_id": "m1", "text": "hi"}),
        json!({"origin": "whatsapp", "message_id": "", "text": "hi"}),
        json!({"origin": "whatsapp", "message_id": "x".repeat(201), "text": "hi"}),
        json!({"origin": "whatsapp", "message_id": "m1", "text": "   "}),
        json!({"origin": "whatsapp", "message_id": "m1", "text": "x".repeat(4001)}),
        json!({"origin": "whatsapp", "message_id": "m1", "text": "hi", "forwarded": "yes"}),
        json!({"origin": "whatsapp", "message_id": "m1", "text": "hi", "quoted": "yes"}),
        json!({"origin": "whatsapp", "message_id": "m1", "text": "hi", "quoted": {"text": "x"}}),
        json!({"origin": "whatsapp", "message_id": "m1", "text": "hi",
               "quoted": {"text": "x", "from_user": "yes"}}),
    ];
    for body in bad {
        let (status, response) = send(&env.app, "POST", "/api/manager/message", body.clone()).await;
        assert_eq!(status, 400, "{body} -> {response}");
        assert!(response.get("error").and_then(Value::as_str).is_some(), "{response}");
    }

    let (status, body) = send(&env.app, "POST", "/api/manager/message", message_body("disabled")).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "manager_disabled", "{body}");
    assert!(body["error"].as_str().is_some(), "{body}");

    let (status, response) = get(&env.app, "/api/manager/message?origin=whatsapp&message_id=missing").await;
    let body = json_body(&response);
    assert_eq!(status, 404, "{body}");
    assert!(body.get("error").and_then(Value::as_str).is_some());
    let (status, _) = get(&env.app, "/api/manager/message?origin=telegram&message_id=missing").await;
    assert_eq!(status, 400);
    let (status, _) = get(&env.app, "/api/manager/message?origin=whatsapp&message_id=missing&wait=31").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn message_route_reports_missing_consent_like_typed_session() {
    let _lock = settings_lock().lock().await;
    let env = env();
    set_manager(&env.app, true, "codex/primary").await;
    let (status, body) = send(&env.app, "POST", "/api/manager/consent", json!({"accept": false})).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = send(&env.app, "POST", "/api/manager/message", message_body("noconsent")).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "consent_required", "{body}");
    assert!(body["consent"].is_object(), "{body}");
}

#[tokio::test]
async fn message_route_answers_without_a_voice_call_or_client_stream() {
    let _lock = settings_lock().lock().await;
    let env = env();
    env.runtime.set_providers(Arc::new(|reference| {
        Some((Arc::new(ScriptedManager) as Arc<dyn Provider>, reference.to_owned()))
    }));
    set_manager(&env.app, true, "codex/primary").await;
    accept_manager_consent(&env.app).await;
    let (status, accepted) = send(&env.app, "POST", "/api/manager/message", message_body("end-to-end")).await;
    assert_eq!(status, 202, "{accepted}");
    assert_eq!(accepted["message_id"], "end-to-end");
    assert_eq!(accepted["status"], "queued");
    assert!(accepted["turn_id"].as_str().is_some_and(|id| id.starts_with("mt_")));

    let target = "/api/manager/message?origin=whatsapp&message_id=end-to-end&wait=5";
    let (status, response) = get(&env.app, target).await;
    assert_eq!(status, 200, "{}", json_body(&response));
    let result = json_body(&response);
    assert_eq!(result["message_id"], "end-to-end");
    assert_eq!(result["turn_id"], accepted["turn_id"]);
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["text"], "answer from codex/primary");
    assert!(result["error"].is_null());
}
