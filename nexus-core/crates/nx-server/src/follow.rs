//! Reporting back (plan 103, step 4): one WhatsApp message when a session the user handed over from his direct
//! chat is done, failed, asks a question or waits for an approval, and his answer back to exactly that.
//!
//! What to report is read from the stored state of the session, not collected from events, so a restart loses
//! nothing: a record per root session (`follow.session.<id>`) says since when it is watched and what was
//! reported. Each report has a number, and is told through the outbox under its own key, so it is sent once.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use nx_manager::follow::{Follow, Reply};
use nx_manager::outbox::OutboxService;
use nx_manager::redact::redact;
use nx_runtime::Runtime;
use nx_services::automations::service::{Tell, Teller};
use nx_services::tickets::service::TicketService;
use nx_store::Store;
use nx_types::{CoreApi, CoreError, Message, Part, PromptOptions, ReplyOptions, Role, Session};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const PREFIX: &str = "follow.session.";
const NUMBER: &str = "follow.number";
const TICK: Duration = Duration::from_secs(1);
/// A turn must stay ended this long: a notice may start the next one at once.
const SETTLE_SECONDS: f64 = 2.0;
/// How long background jobs may hold back the report of an ended turn. Some never end, such as a dev server.
const JOBS_SECONDS: f64 = 120.0;
/// How long a report waits for the bridge, and how long a question in a finished session's last words counts as
/// waiting for an answer.
const DAY_SECONDS: f64 = 24.0 * 3600.0;
const RETRY: Duration = Duration::from_secs(15);
const MAX_RESULT_CHARS: usize = 1200;
const KEEP_REPORTS: usize = 20;

const APPROVAL: &str = "approval";
const QUESTION: &str = "question";
const ENDED: &str = "ended";

#[derive(Clone, Debug)]
struct Report {
    number: u64,
    kind: String,
    /// The approval, question or turn.
    item: String,
    /// The session in the tree that waits.
    session_id: String,
    title: String,
    text: String,
    created: f64,
    /// It asks the user something, so a bare "yes" could be meant for it.
    asks: bool,
    /// Everything that will be done is in the text. A cut command cannot be approved from WhatsApp.
    complete: bool,
    told: bool,
    answered: bool,
}

impl Report {
    fn to_json(&self) -> Value {
        json!({"number": self.number, "kind": self.kind, "item": self.item, "session_id": self.session_id,
               "title": self.title, "text": self.text, "created": self.created, "asks": self.asks,
               "complete": self.complete, "told": self.told, "answered": self.answered})
    }

    fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        Some(Self {
            number: value["number"].as_u64()?,
            kind: text("kind")?,
            item: text("item")?,
            session_id: text("session_id")?,
            title: text("title")?,
            text: text("text")?,
            created: value["created"].as_f64()?,
            asks: value["asks"].as_bool()?,
            complete: value["complete"].as_bool()?,
            told: value["told"].as_bool()?,
            answered: value["answered"].as_bool()?,
        })
    }

    fn key(&self) -> String {
        format!("follow:{}", self.number)
    }
}

#[derive(Clone, Debug)]
struct Followed {
    since: f64,
    watching: bool,
    reports: Vec<Report>,
}

impl Followed {
    fn to_json(&self) -> Value {
        json!({"since": self.since, "watching": self.watching,
               "reports": self.reports.iter().map(Report::to_json).collect::<Vec<_>>()})
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            since: value["since"].as_f64()?,
            watching: value["watching"].as_bool()?,
            reports: value["reports"].as_array()?.iter().filter_map(Report::from_json).collect(),
        })
    }

    fn reported(&self, item: &str) -> bool {
        self.reports.iter().any(|report| report.item == item)
    }
}

struct New {
    kind: &'static str,
    item: String,
    session_id: String,
    title: String,
    body: String,
    asks: bool,
    complete: bool,
}

enum Look {
    Nothing,
    Stop,
    /// The work goes on in this continuation.
    Moved(String),
    Report { new: Vec<New>, keep_watching: bool },
}

struct Inner {
    runtime: Weak<Runtime>,
    store: Store,
    outbox: Arc<OutboxService>,
    tickets: TicketService,
    sessions: Mutex<HashMap<String, Followed>>,
    telling: Mutex<HashSet<u64>>,
    /// When this Core started.
    started: f64,
    wake: Notify,
    cancel: Mutex<Option<CancellationToken>>,
}

#[derive(Clone)]
pub(crate) struct FollowService(Arc<Inner>);

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::Internal(error.to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lower-case words; `#` stays with its number.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '#' || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn names_number(text: &str, number: u64) -> bool {
    words(text).contains(&format!("#{number}"))
}

/// Whether the message he replied to on WhatsApp is this report. Another message that only mentions its number is not.
fn quotes(quoted: &str, report: &Report) -> bool {
    let header = report.text.lines().next().unwrap_or_default();
    // The agent's name comes before the number. WhatsApp may shorten a long quote.
    quoted.find('#').is_some_and(|at| {
        let shown = quoted[at..].trim().trim_end_matches('…').trim_end();
        !quoted[..at].contains('\n') && shown.len() >= header.len() && report.text.trim().starts_with(shown)
    })
}

/// The user's words without the `#n` that only says which report he means.
fn without_tag(heard: &str, number: u64) -> String {
    let tag = format!("#{number}");
    heard
        .split_whitespace()
        .filter(|word| word.trim_end_matches([':', ',', '.']) != tag)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The option whose number or label is the whole answer. Anything more is passed on as the user wrote it.
fn chosen(labels: &[String], heard: &str) -> Option<usize> {
    let said = words(heard).join(" ");
    if said.is_empty() {
        return None;
    }
    if said.chars().all(|c| c.is_ascii_digit()) {
        return said.parse::<usize>().ok().filter(|n| (1..=labels.len()).contains(n)).map(|n| n - 1);
    }
    let mut same = labels.iter().enumerate().filter(|(_, label)| words(label).join(" ") == said);
    match (same.next(), same.next()) {
        (Some((index, _)), None) => Some(index),
        _ => None,
    }
}

fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{}…\n(Cut here; the rest is in Nexus.)", kept.trim_end())
}

fn message_text(message: &Message) -> String {
    let texts: Vec<&str> = message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n").trim().to_owned()
}

fn numbered(labels: &[String]) -> String {
    labels.iter().enumerate().map(|(index, label)| format!("\n{}. {label}", index + 1)).collect()
}

fn option_labels(question: &Value) -> Vec<String> {
    question["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|option| option["label"].as_str().or(option["id"].as_str()).unwrap_or_default().to_owned())
        .collect()
}

fn ticket_options(needs: &Value) -> Vec<String> {
    needs["options"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

impl FollowService {
    pub(crate) fn new(runtime: &Arc<Runtime>, outbox: Arc<OutboxService>, tickets: TicketService) -> Self {
        Self(Arc::new(Inner {
            runtime: Arc::downgrade(runtime),
            store: runtime.store.clone(),
            outbox,
            tickets,
            sessions: Mutex::default(),
            telling: Mutex::default(),
            started: nx_base::time::now(),
            wake: Notify::new(),
            cancel: Mutex::new(None),
        }))
    }

    pub(crate) fn start(&self) {
        let mut running = lock(&self.0.cancel);
        if running.is_some() {
            return;
        }
        match self.0.store.db().preferences_with_prefix(PREFIX) {
            Ok(rows) => {
                let mut sessions = lock(&self.0.sessions);
                for (name, raw) in rows {
                    let id = name.trim_start_matches(PREFIX).to_owned();
                    match serde_json::from_str::<Value>(&raw).ok().as_ref().and_then(Followed::from_json) {
                        Some(followed) => {
                            sessions.entry(id).or_insert(followed);
                        }
                        None => tracing::warn!("the follow record of session {id} could not be read"),
                    }
                }
            }
            Err(error) => tracing::error!("the sessions to report on could not be read: {error}"),
        }
        let cancel = CancellationToken::new();
        *running = Some(cancel.clone());
        self.break_promises(&cancel);
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                let idle = this.idle();
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = this.0.wake.notified() => {}
                    () = tokio::time::sleep(TICK), if !idle => {}
                }
                let pass = this.clone();
                if let Err(error) = tokio::task::spawn_blocking(move || pass.pass()).await {
                    tracing::error!("a pass over the sessions to report on failed: {error}");
                }
                this.tell_waiting(&cancel);
            }
        });
        self.0.wake.notify_one();
    }

    /// Knuth said he would get back to the user, and the answer was lost with the last Core: say so.
    fn break_promises(&self, cancel: &CancellationToken) {
        let promised = self.0.store.db().preferences_with_prefix(nx_manager::peers::PROMISED).unwrap_or_default();
        for (name, asked) in promised {
            let this = self.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move {
                let tell = Tell {
                    key: name.clone(),
                    agent_id: "knuth".into(),
                    text: format!("Nexus restarted before {asked} was done, so that answer is lost. Shall I ask again?"),
                    whatsapp: true,
                    tainted: false,
                    expire_seconds: DAY_SECONDS,
                };
                let told = tokio::select! {
                    () = cancel.cancelled() => return,
                    told = this.0.outbox.tell_once(tell) => told,
                };
                let cleared = told.and_then(|()| this.0.store.db().set_preference(&name, None).map_err(internal));
                if let Err(error) = cleared {
                    tracing::warn!("a lost answer could not be told: {error}");
                }
            });
        }
    }

    pub(crate) fn stop(&self) {
        if let Some(cancel) = lock(&self.0.cancel).take() {
            cancel.cancel();
        }
    }

    fn idle(&self) -> bool {
        lock(&self.0.sessions)
            .values()
            .all(|followed| !followed.watching && followed.reports.iter().all(|report| report.told))
    }

    fn save(&self, id: &str, followed: &Followed) -> Result<(), CoreError> {
        self.0
            .store
            .db()
            .set_preference(&format!("{PREFIX}{id}"), Some(&followed.to_json().to_string()))
            .map_err(internal)
    }

    /// Change one record; it is stored before it takes effect.
    fn change(&self, id: &str, change: impl FnOnce(&mut Followed)) -> Result<(), CoreError> {
        let mut sessions = lock(&self.0.sessions);
        let Some(current) = sessions.get(id) else { return Ok(()) };
        let mut next = current.clone();
        change(&mut next);
        self.save(id, &next)?;
        sessions.insert(id.to_owned(), next);
        Ok(())
    }

    fn next_number(&self) -> Result<u64, CoreError> {
        let db = self.0.store.db();
        let next = db.preference(NUMBER).map_err(internal)?.and_then(|raw| raw.parse::<u64>().ok()).unwrap_or(0) + 1;
        db.set_preference(NUMBER, Some(&next.to_string())).map_err(internal)?;
        Ok(next)
    }

    /// Look once at every watched session.
    fn pass(&self) {
        let watched: Vec<(String, Followed)> = lock(&self.0.sessions)
            .iter()
            .filter(|(_, followed)| followed.watching)
            .map(|(id, followed)| (id.clone(), followed.clone()))
            .collect();
        for (id, followed) in watched {
            let result = self.look(&id, &followed).and_then(|look| self.record(&id, followed.since, look));
            if let Err(error) = result {
                tracing::warn!("session {id} could not be checked for a report: {error}");
            }
        }
    }

    fn record(&self, id: &str, since: f64, look: Look) -> Result<(), CoreError> {
        let (new, keep_watching) = match look {
            Look::Nothing => return Ok(()),
            Look::Moved(to) => return self.move_to(id, &to),
            Look::Stop => (Vec::new(), false),
            Look::Report { new, keep_watching } => (new, keep_watching),
        };
        let mut reports = Vec::new();
        for new in new {
            let number = self.next_number()?;
            reports.push(Report {
                number,
                kind: new.kind.to_owned(),
                item: new.item,
                session_id: new.session_id,
                text: format!("#{number} {}", new.body),
                title: new.title,
                created: nx_base::time::now(),
                asks: new.asks,
                complete: new.complete,
                told: false,
                answered: false,
            });
        }
        self.change(id, |followed| {
            followed.reports.extend(reports);
            let mut extra = followed.reports.len().saturating_sub(KEEP_REPORTS);
            followed.reports.retain(|report| {
                let drop = extra > 0 && report.told;
                extra -= usize::from(drop);
                !drop
            });
            // The user may have handed over more work meanwhile.
            if followed.since == since {
                followed.watching = keep_watching;
            }
        })
    }

    /// A long session handed its work over to a new one: what was asked for is reported from there.
    fn move_to(&self, id: &str, to: &str) -> Result<(), CoreError> {
        let mut sessions = lock(&self.0.sessions);
        let Some(mut moved) = sessions.get(id).cloned() else { return Ok(()) };
        if let Some(there) = sessions.get(to) {
            moved.reports.extend(there.reports.iter().cloned());
        }
        self.save(to, &moved)?;
        self.0.store.db().set_preference(&format!("{PREFIX}{id}"), None).map_err(internal)?;
        sessions.remove(id);
        sessions.insert(to.to_owned(), moved);
        Ok(())
    }

    fn look(&self, root_id: &str, followed: &Followed) -> Result<Look, CoreError> {
        let Some(runtime) = self.0.runtime.upgrade() else { return Ok(Look::Nothing) };
        let db = self.0.store.db();
        let Some(root) = db.session(root_id).map_err(internal)? else { return Ok(Look::Stop) };
        if runtime.handing_off(root_id) {
            return Ok(Look::Nothing);
        }
        if let Some(head) = runtime.continuation_head(root_id)?.filter(|head| head.id != root_id) {
            return Ok(Look::Moved(head.id));
        }
        if root.archived != 0 {
            return Ok(Look::Stop);
        }
        let tree: HashSet<String> = db.tree_ids(root_id).map_err(internal)?.into_iter().collect();
        let approvals: Vec<_> =
            runtime.all_approvals().into_iter().filter(|approval| tree.contains(&approval.session_id)).collect();
        let questions: Vec<Value> = runtime
            .pending_questions(None)
            .into_iter()
            .filter(|question| question["session_id"].as_str().is_some_and(|id| tree.contains(id)))
            .collect();
        if !approvals.is_empty() || !questions.is_empty() {
            let mut new = Vec::new();
            for approval in approvals.iter().filter(|approval| !followed.reported(&approval.id)) {
                new.push(approval_report(&root, &approval.session_id, &approval.id, &approval.request));
            }
            for question in &questions {
                let id = question["id"].as_str().unwrap_or_default();
                if !followed.reported(id) {
                    new.push(question_report(&root, id, question));
                }
            }
            return Ok(if new.is_empty() { Look::Nothing } else { Look::Report { new, keep_watching: true } });
        }
        if tree.iter().any(|id| runtime.has_turn(id) || runtime.is_rate_held(id)) {
            return Ok(Look::Nothing);
        }
        let Some(turn) = db.turns_for_session(root_id).map_err(internal)?.pop() else { return Ok(Look::Nothing) };
        let turn_id = turn["id"].as_str().unwrap_or_default().to_owned();
        let finished = turn["finished"].as_f64().unwrap_or(f64::MAX);
        let age = nx_base::time::now() - finished;
        if turn["status"] == "running"
            || turn["recovery"] == "pending"
            || finished < followed.since
            || age < SETTLE_SECONDS
            || followed.reported(&turn_id)
        {
            return Ok(Look::Nothing);
        }
        let held = db.held_sessions().map_err(internal)?.iter().any(|id| id == root_id);
        if !held && db.has_pending_input(root_id, None).map_err(internal)? {
            return Ok(Look::Nothing);
        }
        let mut jobs = 0;
        for id in &tree {
            jobs += db.unfinished_bash_jobs(id).map_err(internal)?.len();
        }
        if jobs > 0 && age < JOBS_SECONDS {
            return Ok(Look::Nothing);
        }
        let error = turn["error"]["message"].as_str().unwrap_or_default();
        let title = root.title.as_str();
        let (mut body, asks) = match turn["status"].as_str() {
            Some("completed") => {
                if let Some(question) = self.ticket_question(root_id) {
                    (format!("{title} needs you:\n\n{question}"), true)
                } else {
                    let text = self.final_text(&turn, root_id)?;
                    if text.is_empty() {
                        (format!("{title} is done."), false)
                    } else {
                        let asks = text.trim_end().ends_with('?');
                        (format!("{title} is done:\n\n{}", clip(&redact(&text), MAX_RESULT_CHARS)), asks)
                    }
                }
            }
            Some("failed") => (format!("{title} failed: {}", clip(&redact(error), 400)), false),
            // A shutdown is stored like a stop by the user, but that Core was not there to report it.
            _ if finished < self.0.started || turn["recovery"] == "done" => (
                format!("{title} stopped because Nexus restarted. Nothing resumes by itself; reply to let it continue."),
                true,
            ),
            // Someone stopped it, so he knows.
            _ => return Ok(Look::Stop),
        };
        if jobs > 0 {
            body.push_str(&match jobs {
                1 => "\n\n1 background job is still running.".to_owned(),
                _ => format!("\n\n{jobs} background jobs are still running."),
            });
        }
        let new = New {
            kind: ENDED,
            item: turn_id,
            session_id: root_id.to_owned(),
            title: root.title.clone(),
            body,
            asks,
            complete: true,
        };
        Ok(Look::Report { new: vec![new], keep_watching: jobs > 0 })
    }

    /// The id and open question of the session's ticket.
    fn ticket_needs(&self, session_id: &str) -> Option<(String, Value)> {
        let ticket = self.0.tickets.ticket_for_session(session_id)?;
        let id = ticket["id"].as_str()?;
        let needs = self.0.tickets.detail(id).ok()?["needs_you"].clone();
        needs.is_object().then(|| (id.to_owned(), needs))
    }

    fn ticket_question(&self, session_id: &str) -> Option<String> {
        let (_, needs) = self.ticket_needs(session_id)?;
        let question = needs["question"].as_str().map(str::trim).filter(|text| !text.is_empty())?;
        Some(redact(&format!("{question}{}", numbered(&ticket_options(&needs)))))
    }

    fn final_text(&self, turn: &Value, session_id: &str) -> Result<String, CoreError> {
        let start = turn["start_seq"].as_i64().unwrap_or(0);
        let messages = self.0.store.db().messages(session_id).map_err(internal)?;
        Ok(messages
            .iter()
            .rev()
            .take_while(|stored| stored.seq >= start)
            .filter(|stored| stored.message.role == Role::Assistant)
            .map(|stored| message_text(&stored.message))
            .find(|text| !text.is_empty())
            .unwrap_or_default())
    }

    /// Send what is recorded but not told yet, each report on its own: a busy conversation holds up only its own.
    fn tell_waiting(&self, cancel: &CancellationToken) {
        let waiting: Vec<(String, Report)> = lock(&self.0.sessions)
            .iter()
            .flat_map(|(id, followed)| {
                followed.reports.iter().filter(|report| !report.told).map(|report| (id.clone(), report.clone()))
            })
            .collect();
        for (id, report) in waiting {
            if !lock(&self.0.telling).insert(report.number) {
                continue;
            }
            let this = self.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move {
                let number = report.number;
                let tell = Tell {
                    key: report.key(),
                    agent_id: "nex".into(),
                    text: report.text,
                    whatsapp: true,
                    tainted: true,
                    expire_seconds: DAY_SECONDS,
                };
                let told = tokio::select! {
                    () = cancel.cancelled() => {
                        lock(&this.0.telling).remove(&number);
                        return;
                    }
                    told = this.0.outbox.tell_once(tell) => told,
                };
                let recorded = told.and_then(|()| {
                    this.change(&id, |followed| {
                        for report in followed.reports.iter_mut().filter(|report| report.number == number) {
                            report.told = true;
                        }
                    })
                });
                if let Err(error) = recorded {
                    tracing::warn!("report #{number} could not be told yet: {error}");
                    tokio::time::sleep(RETRY).await;
                }
                lock(&this.0.telling).remove(&number);
                this.0.wake.notify_one();
            });
        }
    }

    /// Whether the thing a report is about still waits for the user.
    fn live(&self, runtime: &Runtime, root_id: &str, report: &Report) -> Result<bool, CoreError> {
        if report.answered {
            return Ok(false);
        }
        Ok(match report.kind.as_str() {
            APPROVAL => runtime.all_approvals().iter().any(|approval| approval.id == report.item),
            QUESTION => runtime.pending_questions(None).iter().any(|question| question["id"] == report.item.as_str()),
            _ => {
                let turns = self.0.store.db().turns_for_session(root_id).map_err(internal)?;
                !runtime.has_turn(root_id) && turns.last().is_some_and(|turn| turn["id"] == report.item.as_str())
            }
        })
    }

    /// Whether the message right before the user's own in this conversation is this report.
    fn directly_follows(&self, episode_id: &str, report: &Report) -> Result<bool, CoreError> {
        let messages = self.0.store.db().messages(episode_id).map_err(internal)?;
        let Some(own) = messages.iter().rposition(|stored| stored.message.role == Role::User) else {
            return Ok(false);
        };
        let Some(before) = own.checked_sub(1).and_then(|index| messages.get(index)) else { return Ok(false) };
        Ok(before.message.role == Role::Assistant && message_text(&before.message).ends_with(report.text.trim()))
    }

    async fn pass_on(&self, reply: Reply) -> Result<String, CoreError> {
        let Some(runtime) = self.0.runtime.upgrade() else {
            return Err(CoreError::conflict("Nexus is stopping"));
        };
        let number = reply.number;
        let all: Vec<(String, Report)> = lock(&self.0.sessions)
            .iter()
            .flat_map(|(id, followed)| followed.reports.iter().map(|report| (id.clone(), report.clone())))
            .collect();
        let Some((root_id, report)) = all.iter().find(|(_, report)| report.number == number).cloned() else {
            return Err(CoreError::NotFound(format!("there is no report #{number}")));
        };
        if !self.live(&runtime, &root_id, &report)? {
            return Err(CoreError::conflict(format!("report #{number} is no longer waiting for an answer")));
        }
        if !self.0.outbox.sent(&report.key())? {
            return Err(CoreError::conflict(format!("report #{number} has not reached the user yet")));
        }
        let now = nx_base::time::now();
        let mut others = Vec::new();
        for (id, other) in &all {
            let recent = other.kind != ENDED || now - other.created < DAY_SECONDS;
            if other.number != number && other.asks && recent && self.live(&runtime, id, other)? {
                others.push(other);
            }
        }
        let heard = words(&reply.heard);
        let titled = words(&report.title).iter().any(|word| {
            word.chars().count() >= 4
                && heard.contains(word)
                && !others.iter().any(|other| words(&other.title).contains(word))
        });
        let quoted = reply.quoted.as_deref().is_some_and(|text| quotes(text, &report));
        // A word of the title can be in an answer by chance ("yes please"), which is not enough to run a command.
        let titled = titled && report.kind != APPROVAL;
        if !(quoted || titled || names_number(&reply.heard, number)) {
            if !others.is_empty() {
                return Err(CoreError::conflict(format!(
                    "{} reports wait for an answer and the user's words do not say which one he means. Ask him which, by its # number",
                    others.len() + 1
                )));
            }
            if report.kind == APPROVAL && !self.directly_follows(&reply.episode_id, &report)? {
                return Err(CoreError::conflict(format!(
                    "other messages came after report #{number}, so it is not clear that the user means it. Ask him to answer with #{number}"
                )));
            }
        }
        let said = without_tag(&reply.heard, number);
        if said.is_empty() {
            return Err(CoreError::conflict("the user named the report but gave no answer; ask for it"));
        }
        let done = match report.kind.as_str() {
            APPROVAL => {
                let allow = nx_base::confirmation::clear_yes(&said);
                if !allow && !nx_base::confirmation::clear_no(&said) {
                    return Err(CoreError::conflict(
                        "that is neither a clear yes nor a clear no; ask whether to allow exactly this",
                    ));
                }
                if allow && !report.complete {
                    return Err(CoreError::conflict(
                        "this action is too long to be shown in full on WhatsApp, so it can only be allowed in Nexus",
                    ));
                }
                let options = ReplyOptions {
                    scope: "once".into(),
                    note: String::new(),
                    via: Some("manager".into()),
                    heard: Some(reply.heard.clone()),
                };
                runtime.reply(&report.session_id, &report.item, allow, options)?;
                if allow { "Allowed once" } else { "Declined" }
            }
            QUESTION => {
                let pending = runtime.pending_questions(Some(&report.session_id));
                let question = pending
                    .iter()
                    .find(|question| question["id"] == report.item.as_str())
                    .ok_or_else(|| CoreError::conflict("the question is no longer waiting"))?;
                let answers: Vec<Value> = question["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|item| match chosen(&option_labels(item), &said) {
                        Some(index) => json!({"question_id": item["id"], "selected": [item["options"][index]["id"]]}),
                        None => json!({"question_id": item["id"], "selected": [], "text": said}),
                    })
                    .collect();
                let answers = Value::Array(answers);
                let via = Some("manager");
                runtime.reply_question(&report.session_id, &report.item, &answers, via, Some(&reply.heard))?;
                "Answered"
            }
            _ => {
                self.continue_session(&runtime, &root_id, &said).await?;
                "Sent"
            }
        };
        self.change(&root_id, |followed| {
            for other in followed.reports.iter_mut().filter(|other| other.number == number) {
                other.answered = true;
            }
            if report.kind == ENDED {
                followed.since = now;
            }
            followed.watching = true;
        })?;
        self.0.wake.notify_one();
        Ok(format!("{done}: #{number} {}. Core tells the user when it is done or needs him again.", report.title))
    }

    /// The user's words go to the question of the session's ticket, or else to the session itself.
    async fn continue_session(&self, runtime: &Arc<Runtime>, root_id: &str, said: &str) -> Result<(), CoreError> {
        if let Some((id, needs)) = self.ticket_needs(root_id) {
            let body = match chosen(&ticket_options(&needs), said) {
                Some(index) => json!({"option": index + 1}),
                None => json!({"text": said}),
            };
            self.0.tickets.answer_ticket(&id, &body).await?;
            return Ok(());
        }
        let core: Arc<dyn CoreApi> = runtime.clone();
        let head = runtime.continuation_head(root_id)?.map_or_else(|| root_id.to_owned(), |head| head.id);
        let root_id = head.as_str();
        if core.session(root_id)?.archived != 0 {
            core.archive_session(root_id, false, false)?;
        }
        core.prompt(root_id, said, PromptOptions { via: Some("manager".into()), ..Default::default() })?;
        Ok(())
    }
}

fn approval_report(root: &Session, session_id: &str, id: &str, request: &Value) -> New {
    let card = nx_manager::stage::approval(session_id, "", id, request);
    let detail = card["detail"].as_str().unwrap_or_default().trim();
    let complete = card["clipped"] != true && !detail.is_empty();
    let tool = request["tool"].as_str().unwrap_or("a tool");
    let end = if complete {
        "Reply yes or no."
    } else {
        "This is too long to show in full, so it can only be allowed in Nexus. Reply no to decline."
    };
    New {
        kind: APPROVAL,
        item: id.to_owned(),
        session_id: session_id.to_owned(),
        title: root.title.clone(),
        body: format!("{} wants to use {tool}:\n\n{}\n\n{end}", root.title, redact(detail)),
        asks: true,
        complete,
    }
}

fn question_report(root: &Session, id: &str, request: &Value) -> New {
    let items: Vec<&Value> = request["questions"].as_array().into_iter().flatten().collect();
    let parts: Vec<String> = items
        .iter()
        .map(|item| format!("{}{}", item["question"].as_str().unwrap_or_default().trim(), numbered(&option_labels(item))))
        .collect();
    let end = if items.len() == 1 && !option_labels(items[0]).is_empty() {
        "Reply with a number or in your own words."
    } else {
        "Reply in your own words."
    };
    New {
        kind: QUESTION,
        item: id.to_owned(),
        session_id: request["session_id"].as_str().unwrap_or(&root.id).to_owned(),
        title: root.title.clone(),
        body: format!("{} asks:\n\n{}\n\n{end}", root.title, redact(&parts.join("\n\n"))),
        asks: true,
        complete: true,
    }
}

#[async_trait]
impl Follow for FollowService {
    fn arm(&self, root_id: &str, since: f64) -> Result<(), String> {
        let mut sessions = lock(&self.0.sessions);
        let reports = sessions.get(root_id).map(|followed| followed.reports.clone()).unwrap_or_default();
        let next = Followed { since, watching: true, reports };
        self.save(root_id, &next).map_err(|error| error.to_string())?;
        sessions.insert(root_id.to_owned(), next);
        drop(sessions);
        self.0.wake.notify_one();
        Ok(())
    }

    fn say(&self, key: &str, text: &str) -> Result<(), String> {
        self.0.outbox.send_once(key, text, DAY_SECONDS).map_err(|error| error.message().to_owned())
    }

    async fn answer(&self, reply: Reply) -> Result<String, String> {
        self.pass_on(reply).await.map_err(|error| error.message().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bare_number_or_label_chooses_an_option() {
        let labels = vec!["Remove it".to_owned(), "Keep it".to_owned()];
        assert_eq!(chosen(&labels, "2"), Some(1));
        assert_eq!(chosen(&labels, "keep it."), Some(1));
        assert_eq!(chosen(&labels, "3"), None);
        assert_eq!(chosen(&labels, "2, but keep the tests"), None);
        assert_eq!(chosen(&labels, ""), None);
    }

    #[test]
    fn a_report_is_named_by_its_whole_number() {
        assert!(names_number("#7 yes", 7));
        assert!(!names_number("#70 yes", 7));
        assert!(!names_number("7", 7));
        assert_eq!(without_tag("#7: yes please", 7), "yes please");
        assert_eq!(without_tag("2", 7), "2");
    }

    #[test]
    fn only_the_report_itself_counts_as_its_quote() {
        let report = Report {
            number: 7,
            kind: APPROVAL.into(),
            item: "a".into(),
            session_id: "s".into(),
            title: "Fix".into(),
            text: "#7 Fix wants to use bash:\n\ngit push\n\nReply yes or no.".into(),
            created: 0.0,
            asks: true,
            complete: true,
            told: true,
            answered: false,
        };
        assert!(quotes("Nex: #7 Fix wants to use bash:\n\ngit push\n\nReply yes or no.", &report));
        assert!(quotes("Nex: #7 Fix wants to use bash:\n\ngit…", &report));
        for other in ["#7", "Shall I look at #7 later?", "Nex: #7 Fix", "Knuth: about Nex\n#7 Fix wants to use bash:", "no number"] {
            assert!(!quotes(other, &report), "{other}");
        }
    }
}
