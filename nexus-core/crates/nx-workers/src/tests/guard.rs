//! What protects the user: permission answers that are late, repeated, broken or after a cancel, and size bounds.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::acp::{HandlerError, PermissionHandler, permission_outcome};
use crate::base::MAX_DIAGNOSTIC_CHARS;

/// The Python suite's fake agy, with every answer it receives logged and an optional prompt of its own.
fn logged_agy(dir: &Path, scenario: &str, prompt: &str) -> PathBuf {
    std::fs::write(dir.join("acp-scenario.txt"), scenario).unwrap();
    let launcher = dir.join("fake-agy");
    let fixture = fixtures().join("fake_agy_acp.py");
    script(
        &launcher,
        &format!(
            "import importlib.util\n\
             spec = importlib.util.spec_from_file_location('fake', {:?})\n\
             m = importlib.util.module_from_spec(spec)\n\
             spec.loader.exec_module(m)\n\
             read = m.read\n\
             def logged():\n value = read()\n if isinstance(value, dict) and 'method' not in value:\n  m.log({{'answer': value}})\n return value\n\
             m.read = logged\n\
             {prompt}\n\
             m.main()\n",
            fixture.to_str().unwrap()
        ),
    );
    launcher
}

/// The permission options the agent was told were chosen, in order.
fn chosen(dir: &Path) -> Vec<String> {
    requests(dir)
        .iter()
        .filter_map(|r| {
            let outcome = &r["answer"]["result"]["outcome"];
            outcome["optionId"].as_str().or_else(|| outcome["outcome"].as_str()).map(str::to_owned)
        })
        .collect()
}

async fn guarded(
    launcher: &Path,
    dir: &Path,
    approve: Approve,
    emit: Option<Emit>,
    cancel: CancellationToken,
) -> Result<WorkerResult, WorkerError> {
    let worker = AntigravityAcpWorker::new(launcher.to_str().unwrap(), Some(&environ(dir))).unwrap();
    worker
        .run(AcpRun {
            prompt: "assignment",
            model: MODEL,
            workspace: dir.into(),
            approve: Some(approve),
            emit,
            cancel,
            ..AcpRun::default()
        })
        .await
}

#[tokio::test]
async fn an_answer_after_the_prompt_ended_allows_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = logged_agy(dir.path(), "permission-abandoned", "");
    let approve: Approve = Arc::new(|_, _| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok(Some(true))
        })
    });
    // A slow consumer keeps the run open after the prompt's answer, when the approval arrives.
    let emit: Emit = Arc::new(|event| {
        Box::pin(async move {
            if event.kind != "wire" && event.data.to_string().contains("ended") {
                tokio::time::sleep(Duration::from_millis(900)).await;
            }
            Ok(())
        })
    });
    let result = guarded(&launcher, dir.path(), approve, Some(emit), CancellationToken::new()).await.unwrap();
    assert_eq!(result.status, "needs_attention", "{:?}", result.error);
    assert!(chosen(dir.path()).iter().all(|c| c == "cancelled"), "{:?}", chosen(dir.path()));
}

#[tokio::test]
async fn an_answer_after_cancel_allows_nothing() {
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let launcher = logged_agy(dir.path(), "permission", "");
        let cancel = CancellationToken::new();
        let asked = CancellationToken::new();
        let (seen, stopped) = (asked.clone(), cancel.clone());
        let approve: Approve = Arc::new(move |_, _| {
            let (seen, stopped) = (seen.clone(), stopped.clone());
            Box::pin(async move {
                seen.cancel();
                stopped.cancelled().await;
                Ok(Some(true))
            })
        });
        let (result, ()) = tokio::join!(guarded(&launcher, dir.path(), approve, None, cancel.clone()), async {
            asked.cancelled().await;
            cancel.cancel();
        });
        assert_eq!(result.unwrap_err(), WorkerError::Cancelled);
        assert!(chosen(dir.path()).iter().all(|c| c == "cancelled"), "{:?}", chosen(dir.path()));
    }
}

const ASK_TWICE: &str = concat!(
    "def twice(message):\n",
    " for _ in range(2):\n",
    "  m.send({'jsonrpc': '2.0', 'id': 100, 'method': 'session/request_permission', 'params': {",
    "'sessionId': m.SESSION, 'toolCall': {'toolCallId': 't1', 'title': 'Read', 'kind': 'read'},",
    "'options': [{'optionId': 'allow-once', 'kind': 'allow_once'}, {'optionId': 'reject-once', 'kind': 'reject_once'}]}})\n",
    "  m.read()\n",
    " m.reply(message['id'], {'stopReason': 'end_turn'})\n",
    "m.prompt_result = twice",
);

#[tokio::test]
async fn one_approval_answers_one_request_and_a_broken_approval_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = logged_agy(dir.path(), "text", ASK_TWICE);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let approve: Approve = Arc::new(move |_, _| {
        let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move { if first { Ok(Some(true)) } else { Err("RuntimeError".to_owned()) } })
    });
    let result = guarded(&launcher, dir.path(), approve, None, CancellationToken::new()).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the same request is asked again, never remembered");
    assert_eq!(chosen(dir.path()), ["allow-once", "reject-once"]);
    assert_eq!(result.status, "needs_attention", "{:?}", result.error);

    // No decision at all rejects too.
    let dir = tempfile::tempdir().unwrap();
    let launcher = logged_agy(dir.path(), "permission", "");
    let approve: Approve = Arc::new(|_, _| Box::pin(async { Ok(None) }));
    let result = guarded(&launcher, dir.path(), approve, None, CancellationToken::new()).await.unwrap();
    assert_eq!(chosen(dir.path()), ["reject-once"]);
    assert_eq!(result.status, "needs_attention", "{:?}", result.error);
}

#[tokio::test]
async fn interleaved_permission_and_nested_requests_do_not_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let limit = Some(Duration::from_secs(8));
    let client: Arc<OnceLock<Arc<AcpClient>>> = Arc::default();
    let pongs: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (handle, seen) = (client.clone(), pongs.clone());
    let permission: PermissionHandler = Arc::new(move |_| {
        let (client, seen) = (handle.get().unwrap().clone(), seen.clone());
        Box::pin(async move {
            let pong = client.request("client/ping", json!({"n": 1}), None).await;
            let pong = pong.map_err(|e| HandlerError::Failed(e.to_string()))?;
            seen.lock().unwrap().push(pong);
            Ok(Some(permission_outcome(Some("allow-once"))))
        })
    });
    let mut options = client_options(dir.path(), "interleaved");
    options.on_permission = Some(permission);
    let agent = client.get_or_init(|| Arc::new(AcpClient::start(options).unwrap())).clone();
    agent.initialize(json!({}), limit).await.unwrap();
    let prompt = json!({"sessionId": "s1", "prompt": []});
    let result = agent.request("session/prompt", prompt.clone(), limit).await.unwrap();
    assert_eq!(result, json!({"stopReason": "end_turn", "handled": ["client/ping"]}));
    assert_eq!(*pongs.lock().unwrap(), [json!({"method": "client/ping"})]);
    agent.close().await;

    let agent = AcpClient::start(client_options(dir.path(), "interleaved")).unwrap();
    agent.initialize(json!({}), limit).await.unwrap();
    let result = agent.request("session/prompt", prompt, limit).await.unwrap();
    assert_eq!(result["handled"], json!([]));
    assert!(agent.notes().iter().any(|n| n.contains("no permission callback")), "{:?}", agent.notes());
    agent.close().await;
}

#[tokio::test]
async fn oversized_messages_and_stderr_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let limit = Some(Duration::from_secs(8));
    let mut options = client_options(dir.path(), "hold");
    options.message_limit = 512;
    let client = AcpClient::start(options).unwrap();
    client.initialize(json!({}), limit).await.unwrap();
    let error = client.request("huge", json!({"blob": "x".repeat(1000)}), limit).await.unwrap_err();
    assert!(error.to_string().contains("exceeds 512 bytes"), "{error}");
    client.close().await;

    let noisy = dir.path().join("noisy");
    script(&noisy, "import sys\nsys.stderr.write('y' * 300000 + 'the end')\nsys.stderr.flush()\n");
    let mut options = AcpOptions::new(noisy.to_str().unwrap(), &[], dir.path());
    options.environ = Some(environ(dir.path()));
    let client = AcpClient::start(options).unwrap();
    assert!(client.initialize(json!({}), limit).await.is_err());
    client.close().await;
    let diagnostics = client.diagnostics();
    assert!(diagnostics.chars().count() <= MAX_DIAGNOSTIC_CHARS + 100, "{}", diagnostics.len());
    assert!(client.notes().iter().any(|n| n.contains("stderr clipped")), "{:?}", client.notes());

    for (body, expected) in [
        ("sys.stderr.write('y' * 300000); sys.exit(5)", "without a terminal"),
        ("init(); print('x' * (5 * 1024 * 1024), flush=True); time.sleep(60)", "limit"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let result = fake_agy(dir.path(), body).run(legacy_run(dir.path())).await.unwrap();
        let error = result.error.unwrap();
        assert!(error.contains(expected), "{}", &error[..error.len().min(400)]);
        assert!(error.len() < 8 * 1024 && result.text.len() < 128 * 1024, "{}", error.len());
    }
}
