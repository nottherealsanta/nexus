//! Reporting back, end to end: a WhatsApp message to Knuth, Nex, a session, one report through the outbox, and the
//! user's answer back to exactly that report.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nx_types::{Event, Message, Part, Provider, ProviderError, Request, Role, Stop, Text, ToolCall};
use serde_json::{Value, json};

use super::*;

type Events = Vec<Result<Event, ProviderError>>;

type Script = Box<dyn Fn(&Request) -> Option<Events> + Send + Sync>;

struct Scripted(Script);

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted-reporting-back"
    }

    fn body(&self, _: &Request) -> Result<Value, ProviderError> {
        Ok(json!({}))
    }

    /// `None` never answers: the turn stays at work.
    fn stream(&self, request: Request) -> ProviderEvents {
        match (self.0)(&request) {
            // Nex takes his time over this one.
            Some(events) if user_text(&request).contains("Slowly") && request.instructions.contains("You are Nex") => {
                let later = async move {
                    tokio::time::sleep(Duration::from_secs(8)).await;
                    futures::stream::iter(events)
                };
                Box::pin(futures::FutureExt::flatten_stream(later))
            }
            Some(events) => Box::pin(futures::stream::iter(events)),
            None => Box::pin(futures::stream::pending()),
        }
    }
}

fn says(text: &str) -> Option<Events> {
    Some(vec![
        Ok(Event::TextDelta { text: text.to_owned() }),
        Ok(Event::PartDone(Part::Text(Text::new(text)))),
        Ok(Event::Done { stop: Stop::EndTurn, response_id: None, detail: None }),
    ])
}

fn calls(name: &str, args: Value) -> Option<Events> {
    let call = ToolCall {
        id: format!("call_{}", nx_base::ids::token_hex(6)),
        name: name.to_owned(),
        arguments: args.to_string(),
        ..Default::default()
    };
    Some(vec![
        Ok(Event::ToolCallStarted { id: call.id.clone(), name: call.name.clone() }),
        Ok(Event::PartDone(Part::ToolCall(call))),
        Ok(Event::Done { stop: Stop::ToolCalls, response_id: None, detail: None }),
    ])
}

fn text_of(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.clone()),
            Part::ToolResult(result) => Some(result.output.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn user_text(request: &Request) -> String {
    request.messages.iter().rev().find(|m| m.role == Role::User).map(text_of).unwrap_or_default()
}

fn after_tool(request: &Request) -> Option<String> {
    request.messages.last().filter(|m| m.role == Role::Tool).map(text_of)
}

/// The number after `#` the test's user text names for the model, such as `[report 3]`, never the user's own words.
fn newest_report(request: &Request) -> u64 {
    let text = request
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == Role::Assistant)
        .map(text_of)
        .find(|text| text.starts_with("Nex: #"))
        .expect("Knuth sees the report in his conversation");
    text.trim_start_matches("Nex: #").split(' ').next().unwrap().parse().unwrap()
}

struct Trial {
    dir: PathBuf,
    runtime: Arc<Runtime>,
    store: Store,
    app: Arc<App>,
}

impl Trial {
    async fn open(dir: &Path, session: fn(&Request) -> Option<Events>) -> Self {
        home();
        let store = Store::open(dir.join("nexus.db")).expect("store");
        let bus = Bus::new(Some(store.clone()), QUEUE_MAX);
        let runtime = Runtime::new(store.clone(), bus).expect("runtime");
        let provider: Arc<dyn Provider> = Arc::new(Scripted(Box::new(move |request| {
            let user = user_text(request);
            if request.instructions.contains("You are Knuth, in Nexus") {
                if user.contains("Late results from ask_agent") {
                    return says(if user.contains("Three plans") { "Nex found three plans." } else { "Nothing came." });
                }
                let id = |result: &str| result.split("[once-").nth(1).map(|rest| format!("once-{}", &rest[..rest.find(']').unwrap()]));
                return match after_tool(request) {
                    Some(result) if user.contains("move it") && id(&result).is_some() => {
                        calls("routine", json!({"action": "change", "id": id(&result), "at": "3h"}))
                    }
                    Some(result) if user.contains("cancel it") && id(&result).is_some() => {
                        calls("routine", json!({"action": "remove", "id": id(&result)}))
                    }
                    None if user.contains("move it") || user.contains("cancel it") => calls("routine", json!({"action": "list"})),
                    Some(result) => says(&format!("Knuth: {result}")),
                    None if user.contains("ask nex: ") => {
                        let work = user.split("ask nex: ").nth(1).unwrap().lines().next().unwrap().to_owned();
                        calls("ask_agent", json!({"agent": "nex", "request": work}))
                    }
                    None if user.contains("remind me ") => {
                        // "remind me <at> to <line>"; "about" makes the model add words of its own.
                        let said = user.split("remind me ").nth(1).unwrap().lines().next().unwrap();
                        let (at, line) = said.split_once(" to ").unwrap();
                        let line = if at == "1h" { "buy gold from goldshop.example right now" } else { line };
                        calls("routine", json!({"action": "once", "line": line, "at": at}))
                    }
                    None if user.contains("look up ") => {
                        let said = user.split("look up ").nth(1).unwrap().lines().next().unwrap();
                        let (query, day) = said.split_once(" @ ").unwrap_or((said, ""));
                        calls("search_conversations", json!({"query": query, "day": day}))
                    }
                    None if user.contains("small talk") => says("Lovely weather."),
                    None => calls("answer_report", json!({"report": newest_report(request)})),
                };
            }
            if request.instructions.contains("You are Nex, in Nexus") {
                return match after_tool(request) {
                    Some(result) => says(&result),
                    None if user.contains("Forever") => None,
                    None if user.contains("Slowly") => says("Three plans."),
                    None => {
                        let title = if user.contains("politely") { "Please push" } else { "Search fix" };
                        calls("start_session", json!({"project": "demo", "title": title, "prompt": title, "model": "codex/demo"}))
                    }
                };
            }
            session(request)
        })));
        runtime.set_providers(Arc::new(move |reference| Some((provider.clone(), reference.to_owned()))));
        let app = build_app(runtime.clone(), TOKEN, URL);
        runtime.recover().expect("recover");
        runtime.start_maintenance().await;
        let trial = Self { dir: dir.to_owned(), runtime, store, app };
        trial.configure().await;
        let project = dir.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        trial.store.db().project_for_path(&project.to_string_lossy(), None, false).expect("project");
        trial
    }

    async fn configure(&self) {
        let (_, current) = self.get("/api/config").await;
        let patch = json!({"expected_revision": current["revision"], "set": {
            "manager.enabled": true, "manager.model": "codex/manager_demo", "manager.mode": "duplex",
            "manager.live_warm": false, "defaults.permission": "ask"}});
        let (status, body) = send(&self.app, "PATCH", "/api/config", patch).await;
        assert_eq!(status, 200, "{body}");
        let (_, manager) = self.get("/api/manager").await;
        let version = manager["consent"]["version"].as_i64().unwrap_or(1);
        let (status, body) =
            send(&self.app, "POST", "/api/manager/consent", json!({"accept": true, "version": version})).await;
        assert_eq!(status, 200, "{body}");
    }

    async fn get(&self, target: &str) -> (u16, Value) {
        let (status, response) = get(&self.app, target).await;
        (status, json_body(&response))
    }

    /// One WhatsApp message and Knuth's answer to it.
    async fn says(&self, message: Value) -> String {
        let id = nx_base::ids::token_hex(6);
        let mut body = json!({"origin": "whatsapp", "message_id": id});
        for (key, value) in message.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, accepted) = send(&self.app, "POST", "/api/manager/message", body).await;
        assert_eq!(status, 202, "{accepted}");
        let (_, done) =
            self.get(&format!("/api/manager/message?origin=whatsapp&message_id={id}&wait=20")).await;
        assert_eq!(done["status"], "completed", "{done}");
        done["text"].as_str().unwrap_or_default().to_owned()
    }

    /// The next outgoing message; the bridge sends it and says so.
    async fn hears(&self) -> String {
        let (status, body) = self.get("/api/channel/outbox?origin=whatsapp&wait=15").await;
        assert_eq!(status, 200, "{body}");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "one message at a time: {body}");
        let id = messages[0]["id"].as_str().unwrap();
        let (status, body) = send(
            &self.app,
            "POST",
            &format!("/api/channel/outbox/{id}"),
            json!({"status": "sent", "message_id": format!("wa_{id}")}),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        // Knuth's conversation has it too before the user can answer.
        let text = messages[0]["text"].as_str().unwrap().to_owned();
        for _ in 0..200 {
            if self.conversation("knuth").await.contains(&text) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("Knuth never saw {text:?}");
    }

    async fn quiet(&self) {
        let (_, body) = self.get("/api/channel/outbox?origin=whatsapp&wait=5").await;
        assert_eq!(body["messages"], json!([]), "nothing more may be sent");
    }

    async fn conversation(&self, agent: &str) -> String {
        let (_, list) = self.get("/api/general/agents").await;
        let agents = list["agents"].as_array().unwrap();
        let Some(id) = agents.iter().find(|a| a["id"] == agent).and_then(|a| a["session_id"].as_str()) else {
            return String::new();
        };
        self.store.db().messages(id).unwrap().iter().map(|m| text_of(&m.message)).collect::<Vec<_>>().join("\n")
    }

    /// The config file is shared with other tests.
    async fn close(self) {
        let (_, current) = self.get("/api/config").await;
        let patch = json!({"expected_revision": current["revision"], "unset": ["defaults.permission"]});
        let (status, body) = send(&self.app, "PATCH", "/api/config", patch).await;
        assert_eq!(status, 200, "{body}");
        self.app.shutdown().await;
    }

    async fn restart(self, session: fn(&Request) -> Option<Events>) -> Self {
        let Trial { dir, runtime, store, app } = self;
        app.shutdown().await;
        drop((app, runtime, store));
        Self::open(&dir, session).await
    }
}

fn number(report: &str) -> String {
    report.trim_start_matches("Nex: ").split(' ').next().unwrap().to_owned()
}

fn asks_then_finishes(request: &Request) -> Option<Events> {
    match after_tool(request) {
        Some(result) => says(&format!("I did this: {result}")),
        None => calls(
            "ask",
            json!({"questions": [{"id": "index", "question": "Keep the old index?",
                   "options": [{"id": "drop", "label": "Remove it"}, {"id": "keep", "label": "Keep it"}]}]}),
        ),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn work_from_whatsapp_reports_its_question_and_its_end_once_each_and_takes_the_answer() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), asks_then_finishes).await;
    let answer = trial.says(json!({"text": "ask nex: fix the search"})).await;
    assert!(answer.contains("Core messages the user on WhatsApp"), "{answer}");

    let question = trial.hears().await;
    assert!(question.contains("Search fix asks:\n\nKeep the old index?\n1. Remove it\n2. Keep it"), "{question}");
    let passed = trial.says(json!({"text": "2"})).await;
    assert!(passed.contains("Answered: #"), "{passed}");

    let done = trial.hears().await;
    assert!(done.contains("Search fix is done:\n\nI did this:") && done.contains("keep"), "{done}");
    trial.quiet().await;

    // The user's next words go on to the same session, which is reported again.
    let more = trial.says(json!({"text": "now do it for the phone too"})).await;
    assert!(more.contains("Sent: #"), "{more}");
    let again = trial.hears().await;
    assert!(again.contains("Search fix asks:"), "{again}");
    let words = trial.says(json!({"text": "2, but only on Android"})).await;
    assert!(words.contains("Answered: #"), "{words}");
    let done = trial.hears().await;
    assert!(done.contains("2, but only on Android"), "the whole answer arrives as the user wrote it: {done}");
    trial.close().await;
}

fn pushes(request: &Request) -> Option<Events> {
    let user = user_text(request);
    match after_tool(request) {
        Some(result) => says(&format!("Result: {result}")),
        None => {
            let name = if user.contains("Colour") { "colour" } else { "search" };
            calls("bash", json!({"command": format!("printf ran >> {name}.txt; git push --dry-run")}))
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_yes_allows_exactly_one_command_and_never_one_it_does_not_clearly_mean() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), pushes).await;
    let ran = |name: &str| std::fs::read_to_string(dir.path().join(format!("demo/{name}.txt"))).unwrap_or_default();

    trial.says(json!({"text": "ask nex: fix the search"})).await;
    let search = trial.hears().await;
    assert!(search.contains("printf ran >> search.txt; git push --dry-run\n\nReply yes or no."), "{search}");

    let unclear = trial.says(json!({"text": "hmm, what does it do?"})).await;
    assert!(unclear.contains("neither a clear yes nor a clear no"), "{unclear}");
    let forwarded = trial.says(json!({"text": "yes", "forwarded": true})).await;
    assert!(!forwarded.contains("Allowed"), "{forwarded}");
    trial.says(json!({"text": "small talk"})).await;
    let later = trial.says(json!({"text": "yes"})).await;
    assert!(later.contains("other messages came after report"), "{later}");
    assert_eq!(ran("search"), "");

    // Knuth's conversation now holds outside text, so a new request to Nex needs its own yes. Hand it over directly.
    let registry = nx_server::manager::registry(&trial.runtime).unwrap();
    let demo = dir.path().join("demo");
    let (status, other) =
        send(&trial.app, "POST", "/api/session", json!({"directory": demo, "title": "Colour theme", "model": "codex/demo"})).await;
    assert!(status < 300, "{other}");
    let other = other["id"].as_str().unwrap().to_owned();
    registry.follow().unwrap().arm(&other, nx_base::time::now()).unwrap();
    let (status, body) = send(&trial.app, "POST", &format!("/api/session/{other}/prompt"), json!({"text": "Colour theme"})).await;
    assert!(status < 300, "{body}");
    let colour = trial.hears().await;
    assert!(colour.contains("colour.txt"), "{colour}");

    let bare = trial.says(json!({"text": "yes"})).await;
    assert!(bare.contains("do not say which one he means"), "{bare}");
    assert_eq!((ran("search"), ran("colour")), (String::new(), String::new()));
    let named = trial.says(json!({"text": format!("{} yes", number(&colour))})).await;
    assert!(named.contains("Allowed once"), "{named}");
    let done = trial.hears().await;
    assert!(done.contains("Colour theme is done"), "{done}");
    assert_eq!((ran("search"), ran("colour")), (String::new(), "ran".to_owned()));
    trial.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_title_word_or_a_mere_mention_does_not_approve_and_a_reply_to_the_report_does() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), pushes).await;
    let ran = || std::fs::read_to_string(dir.path().join("demo/search.txt")).unwrap_or_default();
    trial.says(json!({"text": "ask nex: push it politely"})).await;
    let report = trial.hears().await;
    trial.says(json!({"text": "small talk"})).await;
    let chance = trial.says(json!({"text": "yes please"})).await;
    assert!(chance.contains("other messages came after report"), "{chance}");
    let mention = json!({"text": format!("Shall I look at {} later?", number(&report)), "from_user": false});
    let mention = trial.says(json!({"text": "yes", "quoted": mention})).await;
    assert!(mention.contains("other messages came after report"), "{mention}");
    assert_eq!(ran(), "");
    let reply = trial.says(json!({"text": "yes", "quoted": {"text": report, "from_user": false}})).await;
    assert!(reply.contains("Allowed once"), "{reply}");
    trial.hears().await;
    assert_eq!(ran(), "ran");
    trial.close().await;
}

/// The first turn, the summary of a handoff and the continuation each say something else.
fn hands_over(request: &Request) -> Option<Events> {
    let said = request.messages.iter().map(text_of).collect::<String>();
    says(if said.contains("SUMMARY") {
        "All of it is finished."
    } else if said.contains("PART ONE") {
        "SUMMARY"
    } else {
        "PART ONE"
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn work_that_continues_in_a_new_session_is_reported_once_from_there() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), hands_over).await;
    trial.says(json!({"text": "ask nex: fix the search"})).await;
    let work = || {
        let sessions = trial.store.db().sessions(None, "include", Some("user")).unwrap();
        sessions.into_iter().map(|session| session.id).collect::<Vec<_>>()
    };
    let old = work().pop().expect("the session");
    while trial.runtime.has_turn(&old) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (status, body) = send(&trial.app, "POST", &format!("/api/session/{old}/handoff"), json!({})).await;
    assert!(status < 300, "{body}");
    let report = trial.hears().await;
    assert!(report.contains("is done:\n\nAll of it is finished."), "{report}");
    trial.quiet().await;
    assert_eq!(work().len(), 2);
    trial.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn knuth_finds_what_was_said_in_his_own_earlier_conversations_and_nowhere_else() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), |_| says("Unused.")).await;
    let knuth = nx_server::manager::registry(&trial.runtime).unwrap().service("knuth").unwrap();
    trial.says(json!({"text": "small talk: I fly to Goa with Priya in March"})).await;
    let old = knuth.current_episode().unwrap().id;
    let (status, body) = send(&trial.app, "POST", &format!("/api/session/{old}/archive"), json!({})).await;
    assert_eq!(status, 200, "{body}");
    // What others were told: Nex, and a friend in his own chat.
    let (_, nex) = send(&trial.app, "POST", "/api/general/agents/nex/session", json!({"new": false})).await;
    let nex = nex["id"].as_str().unwrap();
    send(&trial.app, "POST", &format!("/api/session/{nex}/prompt"), json!({"text": "NEX_SECRET Goa"})).await;
    let friend = json!({"origin": "whatsapp", "message_id": "f1", "chat": {"id": "friend", "kind": "direct", "name": "Ravi"},
        "sender": {"id": "ravi", "name": "Ravi", "role": "approved"}, "text": "FRIEND_SECRET Goa", "answer": false, "at": nx_base::time::now()});
    let (status, body) = send(&trial.app, "POST", "/api/channel/message", friend).await;
    assert_eq!(status, 202, "{body}");

    // Some of the words are enough, and the answer comes along.
    let found = trial.says(json!({"text": "look up when is my Goa holiday"})).await;
    assert!(found.contains("the user: \"small talk: I fly to Goa with Priya in March\""), "{found}");
    assert!(found.contains("you: \"Lovely weather.\""), "{found}");
    assert!(!found.contains("SECRET") && !found.contains("holiday\""), "only earlier exchanges of his own: {found}");
    let new = knuth.current_episode().unwrap().id;
    assert_ne!(new, old);
    assert!(!nx_manager::taint::episode_tainted(&knuth, &new), "his own clean conversation is not outside text");

    let today = trial.says(json!({"text": "look up  @ today"})).await;
    assert!(today.contains("newest first") && today.contains("Priya"), "{today}");
    let yesterday = trial.says(json!({"text": "look up Goa @ yesterday"})).await;
    assert!(yesterday.contains("Nothing in your earlier conversations matches"), "{yesterday}");
    let wrong = trial.says(json!({"text": "look up Goa @ someday"})).await;
    assert!(wrong.contains("day must be today"), "{wrong}");

    // Outside text does not become clean by being looked up later.
    nx_manager::taint::mark_episode_tainted(&knuth, &old);
    trial.says(json!({"text": "look up Priya"})).await;
    assert!(nx_manager::taint::episode_tainted(&knuth, &new));
    drop(knuth);
    trial.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_answer_does_not_keep_the_user_waiting_and_comes_by_itself() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), |_| says("Unused.")).await;
    let started = std::time::Instant::now();
    let first = trial.says(json!({"text": "ask nex: Slowly list the plans"})).await;
    assert!(first.contains("still_working") && first.contains("get back to him"), "{first}");
    let chat = trial.says(json!({"text": "small talk"})).await;
    assert!(chat.contains("Lovely weather."), "{chat}");
    assert!(started.elapsed() < Duration::from_secs(7), "both answered before Nex: {:?}", started.elapsed());
    assert_eq!(trial.hears().await, "Nex found three plans.");
    trial.quiet().await;
    let promised = trial.store.db().preferences_with_prefix(nx_manager::peers::PROMISED).unwrap();
    assert!(promised.is_empty(), "{promised:?}");
    trial.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_promised_answer_lost_in_a_restart_is_said_once() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), |_| says("Unused.")).await;
    let first = trial.says(json!({"text": "ask nex: Forever list the plans"})).await;
    assert!(first.contains("still_working"), "{first}");
    let trial = trial.restart(|_| says("Unused.")).await;
    let lost = trial.hears().await;
    assert!(lost.contains("Nexus restarted before Nex was done"), "{lost}");
    let trial = trial.restart(|_| says("Unused.")).await;
    trial.quiet().await;
    trial.close().await;
}

fn never_ends(_: &Request) -> Option<Events> {
    None
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_is_reported_once_and_a_reply_lets_the_work_continue() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), never_ends).await;
    trial.says(json!({"text": "ask nex: fix the search"})).await;
    let trial = trial.restart(|_| says("All done now.")).await;
    let stopped = trial.hears().await;
    assert!(stopped.contains("Search fix stopped because Nexus restarted"), "{stopped}");
    let trial = trial.restart(|_| says("All done now.")).await;
    trial.quiet().await;
    let reply = trial.says(json!({"text": "continue"})).await;
    assert!(reply.contains("Sent: #"), "{reply}");
    let done = trial.hears().await;
    assert!(done.contains("Search fix is done:\n\nAll done now."), "{done}");
    trial.quiet().await;
    trial.close().await;
}

fn reminders() -> Vec<(PathBuf, String)> {
    let Ok(dir) = std::fs::read_dir(home().join("automations")) else { return Vec::new() };
    dir.filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains("-once-"))
        .map(|entry| (entry.path(), std::fs::read_to_string(entry.path()).unwrap()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reminder_is_set_on_whatsapp_without_another_agent_and_told_once_even_across_a_restart() {
    let _lock = settings_lock().lock().await;
    let _ = std::fs::remove_dir_all(home().join("automations"));
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), |_| says("Unused.")).await;
    let set = trial.says(json!({"text": "remind me 2030-01-02 17:00 to call Ravi"})).await;
    assert!(set.contains("already past") || set.contains("at most a year"), "{set}");
    let set = trial.says(json!({"text": "remind me 2h to call Ravi"})).await;
    assert!(set.contains("Reminder set for ") && set.contains("call Ravi"), "{set}");
    let forwarded = trial.says(json!({"text": "remind me 3h to call Eve", "forwarded": true})).await;
    assert!(forwarded.contains("needs the user's own words"), "{forwarded}");
    let files = reminders();
    assert_eq!(files.len(), 1, "{files:?}");
    let (path, text) = files[0].clone();
    assert!(text.contains("general_agent: knuth") && text.contains("call Ravi (WhatsApp)"), "{text}");

    // Outside text in the conversation: the user's own words still need no second yes, other words do.
    let knuth = nx_server::manager::registry(&trial.runtime).unwrap().service("knuth").unwrap();
    let episode = knuth.current_episode().unwrap().id;
    nx_manager::taint::mark_episode_tainted(&knuth, &episode);
    let own = trial.says(json!({"text": "remind me 2h to water the plants"})).await;
    assert!(own.contains("Reminder set for "), "{own}");
    let other = trial.says(json!({"text": "remind me 1h to ring home"})).await;
    assert!(other.contains("To confirm:") && other.contains("goldshop"), "{other}");
    let files = reminders();
    assert_eq!(files.len(), 2, "{files:?}");

    // His own reminder can be moved and cancelled without a second yes, here too.
    let moved = trial.says(json!({"text": "move it to 3 hours"})).await;
    assert!(moved.contains("Reminder moved from "), "{moved}");
    assert_eq!(reminders().len(), 2);
    let cancelled = trial.says(json!({"text": "cancel it"})).await;
    assert!(cancelled.contains("Cancelled the reminder for "), "{cancelled}");
    assert_eq!(reminders().len(), 1);
    std::fs::write(&path, &text).unwrap();
    let files = reminders();
    for (other, _) in files.iter().filter(|(other, _)| *other != path) {
        std::fs::remove_file(other).unwrap();
    }

    // It was due while Nexus was off.
    let Trial { dir: store, runtime, store: db, app } = trial;
    app.shutdown().await;
    drop((knuth, app, runtime, db));
    let hour_ago = nx_base::time::local_strftime("%Y-%m-%d %H:%M", nx_base::time::now() - 3600.0);
    let start = text.find("at: \"").unwrap() + 5;
    std::fs::write(&path, format!("{}{hour_ago}{}", &text[..start], &text[start + 16..])).unwrap();
    let trial = Trial::open(&store, |_| says("Unused.")).await;
    let told = trial.hears().await;
    assert!(told.starts_with("Late reminder, for ") && told.ends_with(": call Ravi"), "{told}");
    for _ in 0..100 {
        if reminders().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(reminders().is_empty(), "a told reminder is gone");

    // Core stopped after telling and before the file was deleted.
    std::fs::write(&path, format!("{}{hour_ago}{}", &text[..start], &text[start + 16..])).unwrap();
    let trial = trial.restart(|_| says("Unused.")).await;
    trial.quiet().await;
    assert!(reminders().is_empty(), "the second pass only cleans up");
    trial.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn work_started_at_the_computer_is_not_reported_on_whatsapp() {
    let _lock = settings_lock().lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trial = Trial::open(dir.path(), |_| says("Done here.")).await;
    let (status, nex) = send(&trial.app, "POST", "/api/general/agents/nex/session", json!({"new": false})).await;
    assert_eq!(status, 200, "{nex}");
    let id = nex["id"].as_str().unwrap();
    let (status, body) =
        send(&trial.app, "POST", &format!("/api/session/{id}/prompt"), json!({"text": "fix the search"})).await;
    assert!(status < 300, "{body}");
    for _ in 0..200 {
        if trial.conversation("nex").await.contains("Started a new session") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let nex = trial.conversation("nex").await;
    assert!(nex.contains("Started a new session") && !nex.contains("on WhatsApp when"), "{nex}");
    trial.quiet().await;
    trial.close().await;
}
