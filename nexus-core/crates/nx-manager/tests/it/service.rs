//! The Manager call worker, idle watch, events, episodes, previews and voice glue, with a fake runtime and a
//! scripted model.

use std::sync::Arc;

use nx_manager::service::is_end_phrase;
use nx_manager::service::{Call, Conflict, ManagerService, SayError, StartError, VoiceFront};
use nx_types::{Role, Session};
use serde_json::{Value, json};

use crate::support::*;

struct Harness {
    _dir: tempfile::TempDir,
    store: nx_store::Store,
    runtime: Arc<FakeRuntime>,
    sink: Arc<TestSink>,
    views: Arc<FakeViews>,
    service: Arc<ManagerService>,
    stream: String,
}

fn harness_with(mode: &str, model: &str, enabled: bool, stream: &str) -> Harness {
    test_home();
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("nexus.db")).unwrap();
    if enabled {
        write_config(dir.path(), mode, model);
    }
    let sink = TestSink::new();
    let runtime = FakeRuntime::new(store.clone(), sink.clone());
    let views = FakeViews::new();
    views.attach(stream);
    let service = make_service(runtime.clone(), store.clone(), dir.path(), Some(views.clone()));
    Harness { _dir: dir, store, runtime, sink, views, service, stream: stream.to_owned() }
}

fn harness() -> Harness {
    harness_with("duplex", "mock/manager_demo", true, "stream_tui")
}

async fn settle(service: &Arc<ManagerService>) {
    until(
        || {
            !service.is_working()
                && service.queue_len() == 0
                && service.current_call().is_some_and(|c| c.phase == "idle")
        },
        "the Manager to settle",
    )
    .await;
}

#[tokio::test]
async fn disabled_refuses_to_start_and_says_how_to_turn_it_on() {
    let h = harness_with("duplex", "mock/manager_demo", false, "stream_off");
    let err = h.service.start(&h.stream, "tui", true).await.unwrap_err();
    match err {
        StartError::Conflict(Conflict { code, .. }) => assert_eq!(code, "manager_disabled"),
        other => panic!("unexpected {other:?}"),
    }
    let status = h.service.status();
    assert!(status["call"].is_null());
    assert_eq!(status["enabled"], false);
}

#[tokio::test]
async fn start_returns_a_call_and_status_restores_it_without_secrets() {
    let h = harness();
    let started = h.service.start(&h.stream, "tui", true).await.unwrap();
    assert!(started["call_id"].as_str().unwrap().starts_with("call_"));
    assert_eq!(started["holder"], "tui");
    let status = h.service.status();
    assert_eq!(
        status["call"],
        json!({"call_id": started["call_id"], "holder": "tui", "phase": "idle", "error": null,
               "card": null, "last_card": null, "live": null, "preview": null})
    );
    let states = h.sink.of("manager.state");
    assert_eq!(states.iter().map(|e| e["data"]["active"].clone()).collect::<Vec<_>>(), vec![json!(true)]);
    assert!(!h.sink.events().iter().any(|e| e.to_string().contains(&h.stream)));
    assert!(!h.service.status().to_string().contains(&h.stream));
}

#[tokio::test]
async fn same_stream_is_the_same_call_and_another_client_moves_it() {
    let h = harness();
    let first = h.service.start(&h.stream, "tui", true).await.unwrap();
    assert_eq!(h.service.start(&h.stream, "tui", true).await.unwrap()["call_id"], first["call_id"]);

    h.views.attach("stream_nsh");
    let second = h.service.start("stream_nsh", "nsh", true).await.unwrap();
    assert_ne!(second["call_id"], first["call_id"]);
    assert_eq!(second["holder"], "nsh");
    let states = h.sink.of("manager.state");
    assert_eq!(states.last().unwrap()["data"]["call_id"], second["call_id"]);
    let refused = h.service.say(&h.stream, &json!("hi"), &json!("typed")).unwrap_err();
    match refused {
        SayError::Forbidden(err) => assert_eq!(err.0, "this client does not hold the Manager call"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(!h.service.status().to_string().contains(&h.stream));
}

#[tokio::test]
async fn start_needs_a_connected_stream() {
    let h = harness();
    let err = h.service.start("stream_nope", "tui", true).await.unwrap_err();
    match err {
        StartError::Conflict(c) => {
            assert_eq!(c.code, "stream_closed");
            assert!(c.message.contains("not connected"));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn closing_the_holders_stream_ends_the_call_and_stop_publishes_state() {
    let h = harness();
    let project = project(&h.store, h._dir.path(), "p");
    let mut new = nx_store::NewSession::new("work", "build");
    new.directory = Some(project.path.clone());
    let session = h.store.db().create_session(&project, new).unwrap();

    let started = h.service.start(&h.stream, "tui", true).await.unwrap();
    h.views.detach(&h.stream);
    until(|| h.service.current_call().is_some_and(|c| !c.active), "the closed stream to end the call").await;
    let last = h.sink.of("manager.state").last().unwrap().clone();
    assert_eq!(last["data"]["call_id"], started["call_id"]);
    assert_eq!(last["data"]["active"], false);
    assert!(h.store.db().session(&session.id).unwrap().is_some());
    h.views.attach(&h.stream);

    // A fresh call, then stop; a stale call_id is ignored.
    let second = h.service.start(&h.stream, "tui", true).await.unwrap();
    assert!(h.service.stop(&h.stream, Some("call_stale")).await.unwrap());
    assert!(h.service.current_call().is_some_and(|c| c.active));
    assert!(!h.service.stop(&h.stream, Some(second["call_id"].as_str().unwrap())).await.unwrap());
    assert!(h.service.current_call().is_some_and(|c| !c.active));
}

#[tokio::test]
async fn a_typed_line_is_captioned_and_the_answer_arrives_as_cards_and_speech() {
    let h = harness();
    let project = project(&h.store, h._dir.path(), "nexus");
    let mut new = nx_store::NewSession::new("Auth refactor", "build");
    new.directory = Some(project.path.clone());
    let session = h.store.db().create_session(&project, new).unwrap();
    let msg = nx_types::Message::new(Role::User, vec![nx_types::Part::Text(nx_types::Text::new("refactor"))]);
    h.store.db().append_message(&session.id, &msg, None, &[]).unwrap();
    h.store.db().set_topic(&session.id, "a topic", 1).unwrap();
    h.runtime.state().unread.push(session.id.clone());

    // The scripted model shows a board card and says one sentence.
    let script: Script = Arc::new(|shared, session, _turn| {
        Box::pin(async move {
            let svc = shared.service();
            svc.tools.call(&svc, "show", json!({"type": "board"}), None).await.map_err(|e| json!({"message": e.0}))?;
            shared.emit(&session, "text_delta", json!({"text": "I put it on the screen."}))?;
            shared.message(&session, Role::Assistant, "I put it on the screen.")?;
            Ok(())
        })
    });
    h.runtime.push_script(script);

    h.service.start(&h.stream, "tui", true).await.unwrap();
    let posted = h.service.say(&h.stream, &json!("what's going on?"), &json!("typed")).unwrap();
    settle(&h.service).await;

    let captions = h.sink.of("manager.caption");
    assert_eq!(captions[0]["data"]["role"], "user");
    assert_eq!(captions[0]["data"]["text"], "what's going on?");
    assert_eq!(captions[0]["data"]["turn_id"], posted["turn_id"]);
    let card = h.service.status()["call"]["card"].clone();
    assert_eq!(card["type"], "board");
    assert_eq!(card["focused"], true);
    assert!(card["id"].as_str().unwrap().starts_with("card_"));
    assert_eq!(card["columns"]["finished"][0]["handle"], "auth-refactor");
    let speech: Vec<String> =
        h.sink.of("manager.speech").iter().map(|e| e["data"]["text"].as_str().unwrap().to_owned()).collect();
    assert_eq!(speech, vec!["I put it on the screen."]);
    let first_speech = &h.sink.of("manager.speech")[0]["data"];
    assert_eq!(first_speech["turn_id"], posted["turn_id"]);
    assert_eq!(first_speech["seq"], 0);
    assert_eq!(first_speech["urgent"], false);
    let phases: Vec<String> =
        h.sink.of("manager.state").iter().map(|e| e["data"]["phase"].as_str().unwrap().to_owned()).collect();
    assert_eq!(&phases[..3], &["idle", "thinking", "replying"]);
    assert_eq!(phases.last().unwrap(), "idle");
}

#[tokio::test]
async fn a_spoken_source_is_not_captioned_back_but_is_the_users_words() {
    let h = harness();
    h.runtime.push_script(silent_script());
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.say(&h.stream, &json!("what's going on?"), &json!("speech")).unwrap();
    settle(&h.service).await;
    assert!(h.sink.of("manager.caption").is_empty());
    assert_eq!(h.runtime.state().prompts.len(), 1);
    assert!(h.runtime.state().prompts[0].1.contains("<user_said"));
}

#[tokio::test]
async fn bad_input_is_rejected() {
    let h = harness();
    h.service.start(&h.stream, "tui", true).await.unwrap();
    for (text, source) in [
        (json!(""), json!("typed")),
        (json!("x"), json!("voice")),
        (json!("x".repeat(5000)), json!("typed")),
        (json!("x"), json!("wake")),
    ] {
        assert!(h.service.say(&h.stream, &text, &source).is_err());
    }
    let _ = SayError::Value(String::new());
}

#[tokio::test]
async fn speech_streams_sentence_by_sentence() {
    let h = harness();
    let script: Script = Arc::new(|shared, session, _turn| {
        Box::pin(async move {
            let text = "First sentence. Second one here! And a third?";
            for chunk in text.as_bytes().chunks(7) {
                let chunk = std::str::from_utf8(chunk).unwrap_or("");
                shared.emit(&session, "text_delta", json!({"text": chunk}))?;
            }
            shared.message(&session, Role::Assistant, text)?;
            Ok(())
        })
    });
    h.runtime.push_script(script);
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.say(&h.stream, &json!("hello there"), &json!("typed")).unwrap();
    settle(&h.service).await;
    let speech = h.sink.of("manager.speech");
    let texts: Vec<&str> = speech.iter().map(|e| e["data"]["text"].as_str().unwrap()).collect();
    assert_eq!(texts, vec!["First sentence.", "Second one here!", "And a third?"]);
    let seqs: Vec<i64> = speech.iter().map(|e| e["data"]["seq"].as_i64().unwrap()).collect();
    assert_eq!(seqs, vec![0, 1, 2]);
}

#[tokio::test]
async fn an_unavailable_model_fails_visibly_and_never_falls_back() {
    let h = harness_with("duplex", "mock/manager_demo", true, "stream_bad");
    h.runtime.push_script(fail_script("auth", "not logged in to copilot"));
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.say(&h.stream, &json!("hello"), &json!("typed")).unwrap();
    settle(&h.service).await;
    let state = h.sink.of("manager.state").last().unwrap()["data"].clone();
    assert_eq!(state["error"]["code"], "model_unavailable");
    assert!(state["error"]["message"].as_str().unwrap().contains("not logged in"));
    assert!(!state["error"]["fix"].as_str().unwrap().is_empty());
    let captions: Vec<Value> = h
        .sink
        .of("manager.caption")
        .into_iter()
        .map(|e| e["data"].clone())
        .filter(|d| d["role"] == "manager")
        .collect();
    assert!(!captions.is_empty());
    assert_eq!(captions[0]["final"], true);
    assert!(captions[0]["text"].as_str().unwrap().contains("not logged in"));
    assert!(h.sink.of("manager.speech").is_empty());

    // A later good turn clears the error.
    h.runtime.push_script(silent_script());
    h.service.say(&h.stream, &json!("what's going on?"), &json!("typed")).unwrap();
    settle(&h.service).await;
    assert!(h.sink.of("manager.state").last().unwrap()["data"]["error"].is_null());
}

#[tokio::test]
async fn cancel_after_an_act_mutes_speech_but_lets_the_turn_finish() {
    let h = harness();
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.with_state(|state| {
        let mut turn = nx_manager::turn::TurnState::new("mt_x", "typed", "tell it hi", 9);
        turn.acted = true;
        state.turn = Some(turn);
    });
    let result = h.service.cancel(&h.stream).await.unwrap();
    assert_eq!(result["cancelled"], false);
    assert_eq!(result["muted"], true);
    assert!(result["reason"].as_str().unwrap().contains("keeps going"));
    assert!(h.service.with_state(|state| state.turn.as_ref().unwrap().muted));
    h.service.with_state(|state| state.turn = None);
}

#[tokio::test]
async fn cancel_before_a_side_effect_interrupts_and_stops_speech() {
    let h = harness();
    let gate = Arc::new(tokio::sync::Notify::new());
    h.runtime.push_script(wait_script("Thinking about it. ", gate.clone(), "Never said."));
    let voice = FakeVoice::duplex(false);
    h.service.with_state(|state| state.live = Some(voice.clone()));
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.say(&h.stream, &json!("go on"), &json!("typed")).unwrap();
    until(|| !h.sink.of("manager.speech").is_empty(), "the first spoken words").await;
    let result = h.service.cancel(&h.stream).await.unwrap();
    assert_eq!(result["cancelled"], true);
    assert_eq!(result["muted"], true);
    assert_eq!(*voice.stopped.lock().unwrap(), 1);
    gate.notify_waiters();
    settle(&h.service).await;
    let texts: Vec<String> =
        h.sink.of("manager.speech").iter().map(|e| e["data"]["text"].as_str().unwrap().to_owned()).collect();
    assert_eq!(texts, vec!["Thinking about it."]);
    assert_eq!(h.runtime.state().interrupts.last().unwrap().1, "the turn was interrupted");
}

#[tokio::test]
async fn activity_and_card_dismiss_are_accepted_from_the_holder_and_tell_the_next_delta() {
    let h = harness();
    let script: Script = Arc::new(|shared, session, _turn| {
        Box::pin(async move {
            let svc = shared.service();
            svc.tools.call(&svc, "show", json!({"type": "board"}), None).await.map_err(|e| json!({"message": e.0}))?;
            shared.emit(&session, "text_delta", json!({"text": "Done."}))?;
            Ok(())
        })
    });
    h.runtime.push_script(script);
    h.runtime.push_script(silent_script());
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.say(&h.stream, &json!("what's going on?"), &json!("typed")).unwrap();
    settle(&h.service).await;
    h.service.activity(&h.stream, true, false).unwrap();
    assert!(h.service.current_call().unwrap().listening);
    let card_id = h.service.status()["call"]["card"]["id"].as_str().unwrap().to_owned();
    assert!(!h.service.dismiss_card(Some(&h.stream), "card_old").unwrap());
    assert!(h.service.status()["call"]["card"].is_object());
    assert!(h.service.dismiss_card(Some(&h.stream), &card_id).unwrap());
    assert!(h.service.status()["call"]["card"].is_null());

    h.service.say(&h.stream, &json!("okay"), &json!("typed")).unwrap();
    settle(&h.service).await;
    let prompts = h.runtime.state().prompts.clone();
    assert!(prompts[1].1.contains("The user closed the board card you showed."));
}

#[tokio::test]
async fn first_turn_has_a_snapshot_and_later_turns_only_a_delta() {
    let h = harness();
    let project = project(&h.store, h._dir.path(), "nexus");
    let mut new = nx_store::NewSession::new("Docs pass", "build");
    new.directory = Some(project.path.clone());
    let session = h.store.db().create_session(&project, new).unwrap();
    let msg = nx_types::Message::new(Role::User, vec![nx_types::Part::Text(nx_types::Text::new("x"))]);
    h.store.db().append_message(&session.id, &msg, None, &[]).unwrap();
    h.store.db().set_topic(&session.id, "topic", 1).unwrap();
    h.runtime.push_script(silent_script());
    h.runtime.push_script(silent_script());
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.say(&h.stream, &json!("hello"), &json!("typed")).unwrap();
    settle(&h.service).await;
    h.service.say(&h.stream, &json!("hello again"), &json!("typed")).unwrap();
    settle(&h.service).await;
    let prompts = &h.runtime.state().prompts;
    assert!(prompts[0].1.contains("State of Nexus now"));
    assert!(prompts[0].1.contains("docs-pass"));
    assert!(!prompts[1].1.contains("State of Nexus now"));
    assert!(!prompts[1].1.contains("<nexus_state>"));
    assert!(prompts[1].1.trim_end().ends_with("</user_said>"));
}

#[tokio::test]
async fn preview_is_bounded_redacted_and_a_retired_call_cannot_update_the_new_holder() {
    let h = harness();
    h.service.start(&h.stream, "tui", true).await.unwrap();
    let call = h.service.current_call().unwrap();
    let text = ["earlier", "earlier", "earlier", "earlier", "password = \"hidden\""].join("\n");
    h.service.preview(&call.call_id, &text, "Input", None, true);
    let preview = h.service.status()["call"]["preview"].clone();
    assert!(preview["lines"].as_array().unwrap().len() <= 3);
    assert_eq!(preview["clipped"], true);
    assert!(!preview.to_string().contains("hidden"));
    let long = "x".repeat(13_000);
    h.service.preview(&call.call_id, &long, "Response", None, true);
    let preview = h.service.status()["call"]["preview"].clone();
    assert_eq!(preview["text"].as_str().unwrap().chars().count(), 12000);
    assert_eq!(preview["details_clipped"], true);

    h.views.attach("stream_other");
    h.service.start("stream_other", "nsh", true).await.unwrap();
    assert!(h.service.current_call().unwrap().preview.is_none());
    let before = h.sink.of("manager.preview").len();
    let retired = Call { call_id: call.call_id, ..call };
    h.service.preview(&retired.call_id, "old call output", "Model", None, true);
    assert_eq!(h.sink.of("manager.preview").len(), before);
}

#[tokio::test]
async fn debug_session_is_fixed_without_a_call_or_model_request() {
    let h = harness();
    let first = h.service.debug_session().await;
    assert_eq!(first["kind"], "manager");
    assert_eq!(h.service.debug_session().await["id"], first["id"]);
    assert!(h.service.current_call().is_none());
    assert!(h.runtime.state().prompts.is_empty());
    let tools = first["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|v| v.as_str().unwrap()).collect();
    assert!(names.contains(&"read_soul") && names.contains(&"edit_soul"));
}

#[tokio::test]
async fn build_agent_uses_the_frozen_prompt_and_tool_prefix() {
    let h = harness();
    let episode = h.service.debug_session().await;
    let session_id = episode["id"].as_str().unwrap();
    let session: Session = h.store.db().session(session_id).unwrap().unwrap();
    let provider = ScriptedProvider::new(Vec::new());
    h.service.set_provider_lookup(Arc::new(FixedLookup { provider: provider.clone(), model: "m".into(), error: None }));
    let spec = h.service.build_agent(&session).unwrap();
    assert_eq!(spec.instructions, nx_manager::prompt::PROMPT);
    assert_eq!(spec.max_steps, 500);
    assert_eq!(spec.model_ref, "mock/manager_demo");
    assert_eq!(spec.model, "m");
    assert_eq!(spec.conversation_id, session.id);
    let snapshot = h.store.db().snapshot(&session.id).unwrap().unwrap();
    let frozen: Vec<String> = snapshot["tool_definitions"].as_object().unwrap().keys().cloned().collect();
    let names: Vec<String> = spec.tools.iter().map(|t| t.spec().name.clone()).collect();
    assert_eq!(names, frozen);
    assert_eq!(names[0], "web_search");

    // A second episode keeps the same frozen prefix.
    let second = h.service.new_episode("mock/manager_demo", None).unwrap();
    let spec2 = h.service.build_agent(&second).unwrap();
    assert_eq!(spec2.tools.iter().map(|t| t.spec().name.clone()).collect::<Vec<_>>(), names);
}

#[tokio::test]
async fn audio_stop_preserves_the_manager_control_call_and_debug_session() {
    let h = harness_with("live", "mock/manager_demo", true, "stream_live");
    h.service.consent.set("codex/gpt-live", true).unwrap();
    h.service.start(&h.stream, "tui", false).await.unwrap();
    let session = h.service.debug_session().await;
    let voice = FakeVoice::new(false);
    h.service.with_state(|state| state.live = Some(voice.clone()));
    assert!(!h.service.live_stop(&h.stream, None).await.unwrap());
    assert!(h.service.current_call().unwrap().active);
    assert_eq!(voice.closed.lock().unwrap().as_slice(), ["audio_stopped"]);
    assert_eq!(h.service.debug_session().await["id"], session["id"]);
    assert!(h.service.live_voice(&h.stream).is_err());
}

#[tokio::test]
async fn live_start_checks_consent_mode_and_busy_and_returns_the_audio_format() {
    let h = harness_with("live", "mock/manager_demo", true, "stream_live");
    h.service.start(&h.stream, "tui", false).await.unwrap();
    let err = h.service.live_start(&h.stream).await.unwrap_err();
    match err {
        StartError::Conflict(c) => assert_eq!(c.code, "consent_required"),
        other => panic!("unexpected {other:?}"),
    }
    h.service.consent.set("codex/gpt-live", true).unwrap();
    let voice = FakeVoice::new(false);
    let call_voice = voice.clone();
    h.service.set_live_factory(Arc::new(move |_svc, _call, _settings| call_voice.clone() as Arc<dyn VoiceFront>));
    let started = h.service.live_start(&h.stream).await.unwrap();
    assert_eq!(started["call_id"], h.service.current_call().unwrap().call_id);
    assert_eq!(
        started["audio"],
        json!({"path": "/api/manager/live/audio", "encoding": "pcm_s16le", "rate": 24000, "channels": 1, "frame_samples": 480})
    );
    assert!(voice.opened.lock().unwrap().is_ok());
    let busy = h.service.live_start(&h.stream).await.unwrap_err();
    match busy {
        StartError::Conflict(c) => assert_eq!(c.code, "live_busy"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(h.service.live_voice(&h.stream).is_ok());
    h.service.live_ended(&(voice.clone() as Arc<dyn VoiceFront>));
    assert!(h.service.live_voice(&h.stream).is_err());
}

#[tokio::test]
async fn voice_transcript_live_utterance_and_farewell_end_the_call() {
    let h = harness();
    h.service.start(&h.stream, "tui", true).await.unwrap();
    h.service.set_farewell_timing(0.0, 0.0);
    let call = h.service.current_call().unwrap();
    let voice = FakeVoice::new(false);
    h.service.with_state(|state| state.live = Some(voice.clone()));
    h.service.record_voice(&call, "user", "Good morning");
    h.service.record_voice(&call, "assistant", "Morning!");
    h.service.voice_transcript(&call, "what is the weather");
    let captions = h.sink.of("manager.caption");
    assert_eq!(captions.last().unwrap()["data"]["text"], "what is the weather");
    h.runtime.push_script(silent_script());
    let voice_handle: Arc<dyn VoiceFront> = voice.clone();
    h.service.with_state(|state| state.live = Some(voice_handle));
    h.service.live_utterance(&call, "what is the weather", Some("d1"));
    settle(&h.service).await;
    let prompts = h.runtime.state().prompts.clone();
    assert!(prompts[0].1.contains("<voice_transcript>"));
    assert!(prompts[0].1.contains("Good morning"));
    assert!(prompts[0].1.contains("<user_said"));
    assert_eq!(captions.len(), 1, "the delegation reuses the pending user caption");
    let done = voice.done.lock().unwrap().clone();
    assert_eq!(done[0].0.as_deref(), Some("d1"));
    // A spoken farewell stops input, waits for the reply, and retires the call.
    h.service.voice_transcript(&call, "bye");
    until(|| h.service.current_call().is_some_and(|c| !c.active), "the farewell to end the call").await;
    assert!(voice.closed.lock().unwrap().contains(&"done".to_owned()));
}

#[tokio::test]
async fn cascade_handoff_uses_the_users_words_and_labels_the_voice_hint() {
    let h = harness();
    h.service.start(&h.stream, "tui", true).await.unwrap();
    let call = h.service.current_call().unwrap();
    let voice = FakeVoice::new(false);
    h.service.with_state(|state| state.live = Some(voice.clone() as Arc<dyn VoiceFront>));
    h.service.record_voice(&call, "user", "Good morning");
    h.service.record_voice(&call, "assistant", "Morning!");
    let user = "clone my repo My AI to my repos folder, open it as a project, link my devices, archive, finance";
    let hint = "List the contents of the repos folder";
    h.service.voice_transcript(&call, user);
    let captions = h.sink.of("manager.caption");
    let gate = Arc::new(tokio::sync::Notify::new());
    h.runtime.push_script(wait_script("thinking", gate.clone(), "done"));
    h.service.live_cascade_utterance(&call, user, Some("d1"), Some(hint));
    until(|| h.service.with_state(|state| state.turn.is_some()), "the cascade turn to start").await;
    {
        let turn = h.service.with_state(|state| state.turn.clone().expect("turn"));
        assert_eq!(turn.heard, user);
        assert_eq!(turn.source, "speech");
        assert_eq!(turn.voice_hint.as_deref(), Some(hint));
    }
    gate.notify_one();
    settle(&h.service).await;
    let prompts = h.runtime.state().prompts.clone();
    let prompt = &prompts[0].1;
    assert_eq!(captions.len(), 1, "the caption is published once");
    let hint_at = prompt.find("<voice_hint>").expect("voice_hint block");
    let said_at = prompt.find("<user_said source=\"speech\">").expect("user_said block");
    assert!(hint_at < said_at);
    let hint_block = &prompt[hint_at..prompt.find("</voice_hint>").unwrap()];
    assert!(hint_block.contains("voice assistant's own paraphrase"));
    assert!(hint_block.contains("may be wrong"));
    assert!(hint_block.contains("not the user's words"));
    assert!(hint_block.contains(hint));
    let said_block = &prompt[said_at..prompt.find("</user_said>").unwrap()];
    assert!(said_block.contains(user));
    assert!(!said_block.contains(hint));
    assert_eq!(prompt.matches(hint).count(), 1);
    assert_eq!(prompt.matches(user).count(), 1);
    let transcript_at = prompt.find("<voice_transcript>").expect("earlier transcript");
    let transcript = &prompt[transcript_at..prompt.find("</voice_transcript>").unwrap()];
    assert!(transcript.contains("Good morning"));
    assert!(transcript.contains("Morning!"));
    assert!(!transcript.contains(&format!("User: {user}")));
}

#[tokio::test]
async fn idle_call_ends_and_pending_delegation_blocks_it() {
    let h = harness();
    h.service.set_call_idle_seconds(0.05);
    h.service.start(&h.stream, "tui", true).await.unwrap();
    until(|| h.service.current_call().is_some_and(|c| !c.active), "the idle call to end").await;

    let h = harness();
    h.service.set_call_idle_seconds(0.05);
    h.service.start(&h.stream, "tui", true).await.unwrap();
    let voice = FakeVoice::new(false);
    *voice.pending_delegations.lock().unwrap() = 1;
    h.service.with_state(|state| state.live = Some(voice.clone() as Arc<dyn VoiceFront>));
    until(|| !h.sink.of("manager.state").is_empty(), "the call to start").await;
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(h.service.current_call().is_some_and(|c| c.active));
    *voice.pending_delegations.lock().unwrap() = 0;
    h.service.note_activity(None);
    until(|| h.service.current_call().is_some_and(|c| !c.active), "the idle call to end after delegation").await;
}

#[tokio::test]
async fn digest_watcher_sends_when_only_the_pending_count_changes() {
    let h = harness();
    h.service.start(&h.stream, "tui", true).await.unwrap();
    let sent = Arc::new(std::sync::Mutex::new(Vec::<(String, Option<usize>)>::new()));
    let sink = sent.clone();
    let send: nx_manager::digest::WatcherSend = Arc::new(move |text, count| {
        let sink = sink.clone();
        Box::pin(async move {
            sink.lock().unwrap().push((text, count));
        })
    });
    let watcher = h.service.digest_watcher(send, None, Some(0.0), true);
    watcher.start();
    until(|| sent.lock().unwrap().len() == 1, "the first digest").await;
    assert_eq!(sent.lock().unwrap()[0].1, Some(0));
    // A session with an approval changes the digest.
    let project = project(&h.store, h._dir.path(), "nexus");
    let mut new = nx_store::NewSession::new("docs pass", "build");
    new.directory = Some(project.path.clone());
    let session = h.store.db().create_session(&project, new).unwrap();
    let request = json!({"id": "ap1", "session_id": session.id, "tool": "bash", "args": {"command": "rm -rf build/"}, "grant": null});
    h.runtime.state().approvals.push(nx_types::Approval {
        id: "ap1".into(),
        session_id: session.id.clone(),
        request: request.clone(),
    });
    h.sink.publish_now("session.created", json!({}), nx_types::Publish::session(&session.id)).unwrap();
    until(|| sent.lock().unwrap().len() == 2, "the digest for the new session").await;
    let first: Vec<(String, Option<usize>)> = sent.lock().unwrap().clone();
    assert_eq!(first[1].1, Some(0));
    assert_eq!(first[1].0, "1 session needs you: 'docs pass' is waiting for an approval.");
    // Presenting the approval leaves the text alone but changes the pending count.
    h.service.with_state(|state| {
        let turn = nx_manager::turn::TurnState::new("mt_0", "speech", "show", 0);
        state.turn = Some(turn);
        state.presented.insert("ap1".into(), ("fp".into(), 0));
    });
    h.sink.publish_now("manager.speech", json!({"text": "x"}), nx_types::Publish::default()).unwrap();
    until(|| sent.lock().unwrap().len() == 3, "the digest after the pending count changed").await;
    let sent_text: Vec<(String, Option<usize>)> = sent.lock().unwrap().clone();
    assert_eq!(sent_text[2].1, Some(1));
    assert_eq!(sent_text[1].0, sent_text[2].0);
    watcher.stop().await;
}

#[test]
fn spoken_end_phrases_match_and_reject_longer_text() {
    for text in [
        "bye",
        "Bye.",
        "bye bye",
        "Bye-bye!",
        "okay bye",
        "Okay, bye bye.",
        "alright goodbye",
        "thanks, bye",
        "Thanks! Good night.",
        "see you",
        "That's all.",
        "That is all for now.",
        "end the call",
        "hang up",
        "okay, thanks, that's all for now",
    ] {
        assert!(is_end_phrase(text), "{text:?}");
    }
    for text in [
        "",
        "   ",
        "okay",
        "thanks",
        "what's up?",
        "say bye to the team in the email",
        "can you tell the team goodbye for me",
        "that's all right, keep going",
        "good night and check the weather",
        "bye for now, tell me the weather",
    ] {
        assert!(!is_end_phrase(text), "{text:?}");
    }
}

#[tokio::test]
async fn another_agents_service_has_its_own_prompt_paths_and_never_starts_a_voice_front() {
    test_home();
    let dir = tempfile::tempdir().unwrap();
    let store = nx_store::Store::open(dir.path().join("nexus.db")).unwrap();
    write_config(dir.path(), "duplex", "mock/manager_demo");
    let sink = TestSink::new();
    let runtime = FakeRuntime::new(store.clone(), sink.clone());
    let config = nx_config::ConfigFile::new(dir.path().join("config.toml"));
    let clock: nx_manager::retrieval::Clock = Arc::new(nx_base::time::now);
    let shared = nx_manager::service::SharedManager::new(runtime.clone(), store, config, clock);
    let binding = Arc::new(nx_manager::registry::AgentBinding::new(
        nx_manager::general::builtin_agent("annie").unwrap(),
    ));
    let service = ManagerService::new_with(binding, shared, None).unwrap();
    assert_eq!(service.agent_id(), "annie");
    assert_eq!(service.agent_name(), "Annie");
    assert!(service.prompt().starts_with("You are Annie, in Nexus: "));
    assert!(service.memory_path().ends_with("general/annie/memory.md"));
    assert!(service.character_path().ends_with("general/annie/agent.md"));
    let err = service.start("stream", "tui", true).await.unwrap_err();
    match err {
        StartError::Conflict(Conflict { code, .. }) => assert_eq!(code, "agent_no_voice"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(service.current_call().is_none());
    assert!(service.status()["call"].is_null());
}
