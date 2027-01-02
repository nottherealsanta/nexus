//! Rank sessions for the Manager from Store's existing search data. Everything here blocks on SQLite: call it
//! from a blocking thread.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use nx_base::compat::{py_repr, py_strip, py_sum};
use nx_store::Store;
use nx_types::{Project, Session};
use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

pub const DEFAULT_LIMIT: i64 = 8;
pub const MAX_LIMIT: i64 = 50;
pub const DEFAULT_WINDOW_DAYS: f64 = 3.0;
pub const DEFAULT_WIDEN_DAYS: [Option<f64>; 2] = [Some(30.0), None];
pub const DEFAULT_HALF_LIFE_DAYS: f64 = 1.0;
/// Recency never takes a match below this share of its score: a tie-breaker between matches that fit about
/// equally well, not a way to bury an exact match from last week under a loose one from today.
pub const DEFAULT_RECENCY_FLOOR: f64 = 0.85;
/// A window whose best text score is under this is "nothing good": the next window is tried.
pub const STRONG_MATCH: f64 = 0.75;
/// Below this text score the best result is shown but never offered as a confident choice.
pub const DEFAULT_CONFIDENCE: f64 = 0.55;
pub const DEFAULT_AMBIGUITY_RATIO: f64 = 0.85;
pub const DEFAULT_FUZZY_THRESHOLD: f64 = 0.66;
const FUZZY_FIELD_COVERAGE: f64 = 0.6;
const SNIPPET_CHARS: usize = 90;
/// Store search matches every word as a prefix; a token that matched only as a much longer word earns this share.
const LOOSE_CREDIT: f64 = 0.35;
const LOOSE_PREFIX_RATIO: f64 = 0.6;
pub const MAX_HANDLE_CHARS: usize = 40;

pub const SESSION_STATES: [&str; 8] =
    ["needs_approval", "needs_answer", "blocked", "failed", "working", "finished_unread", "idle", "archived"];

// A title is the user's own label, a topic line is written for paraphrase, a final answer is the agent's own
// words, and a user message is direct.
fn kind_weight(kind: &str) -> f64 {
    match kind {
        "title" => 1.0,
        "topic" => 0.88,
        "final_answer" => 0.74,
        "user" => 0.62,
        _ => 0.55,
    }
}

fn kind_order(kind: &str) -> i32 {
    match kind {
        "title" => 4,
        "topic" => 3,
        "final_answer" => 2,
        "user" => 1,
        _ => 0,
    }
}

pub const BOOST_NEEDS_ATTENTION: f64 = 0.50;
pub const BOOST_ON_SCREEN_SESSION: f64 = 0.35;
pub const BOOST_ON_SCREEN_PROJECT: f64 = 0.10;
pub const BOOST_RECENTLY_DISCUSSED: f64 = 0.20;
pub const BOOST_PROJECT_IN_FOCUS: f64 = 0.15;
pub const BOOST_PROJECT_NAMED: f64 = 0.5;

// Spoken queries are sentences, while the store requires every word to match as a prefix. These words are dropped
// before the FTS pass; if a query is only stop words, the original tokens are used instead.
pub(crate) static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "a an the this that these those my me i we you your our it its one ones something thing session sessions chat \
     chats conversation conversations about regarding around of in on at for to from by with without via and or but \
     not no yes is are was were be been being am do does did have has had can could should would will shall may \
     might must what which who whom where when why how please just also still yesterday today tomorrow last next \
     recent recently week too got made make making some any all there here then than into over up out as if so \
     stuff friday monday tuesday wednesday thursday saturday sunday"
        .split_whitespace()
        .collect()
});

const COMMAND_WORDS: [&str; 10] = ["find", "show", "tell", "look", "search", "get", "give", "open", "bring", "pull"];
const COMMAND_FOLLOWERS: [&str; 7] = ["for", "me", "up", "us", "about", "out", "back"];

#[derive(Debug, Clone)]
pub enum RetrievalError {
    /// A bad argument (`ValueError`).
    Value(String),
    /// A request that cannot be honoured without more information.
    Retrieval(String),
    /// The `project` argument matched no project, or more than one.
    ProjectNotFound(String),
    Store(String),
}

impl std::fmt::Display for RetrievalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Value(m) | Self::Retrieval(m) | Self::ProjectNotFound(m) | Self::Store(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RetrievalError {}

impl From<nx_store::Error> for RetrievalError {
    fn from(error: nx_store::Error) -> Self {
        Self::Store(error.to_string())
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn fold(text: &str) -> String {
    let plain: String = text.nfkd().filter(|c| !is_combining_mark(*c) || !has_combining_class(*c)).collect();
    caseless::default_case_fold_str(&plain)
}

/// `unicodedata.combining(ch) != 0`.
fn has_combining_class(c: char) -> bool {
    unicode_normalization::char::canonical_combining_class(c) != 0
}

pub(crate) fn tokens(text: Option<&str>) -> Vec<String> {
    static WORDS: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").ok());
    let Some(text) = text.filter(|t| !t.is_empty()) else { return Vec::new() };
    // Split camelCase: before an ASCII capital that follows an ASCII lower-case letter or digit.
    let mut split = String::with_capacity(text.len());
    let mut previous = ' ';
    for c in text.chars() {
        if c.is_ascii_uppercase() && (previous.is_ascii_lowercase() || previous.is_ascii_digit()) {
            split.push(' ');
        }
        split.push(c);
        previous = c;
    }
    let folded = fold(&split);
    WORDS.as_ref().map(|w| w.find_iter(&folded).map(|m| m.as_str().to_owned()).collect()).unwrap_or_default()
}

fn unique(values: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    values.iter().filter(|v| seen.insert(v.as_str())).cloned().collect()
}

pub(crate) fn query_tokens(query: &str) -> Vec<String> {
    // Verbs that open a spoken request are dropped only at the start: "search" inside is a word to look for.
    let words = tokens(Some(query));
    let mut start = 0;
    let command =
        |w: &str| COMMAND_WORDS.contains(&w) || matches!(w, "read" | "please" | "can" | "could" | "would" | "you");
    while words.get(start).is_some_and(|w| command(w)) {
        start += 1;
        while words.get(start).is_some_and(|w| COMMAND_FOLLOWERS.contains(&w.as_str())) {
            start += 1;
        }
    }
    let mut picked = unique(words.get(start..).unwrap_or_default());
    if picked.is_empty() {
        picked = unique(&tokens(Some(query)));
    }
    let content: Vec<String> =
        picked.iter().filter(|t| t.chars().count() > 1 && !STOPWORDS.contains(t.as_str())).cloned().collect();
    if content.is_empty() { picked } else { content }
}

fn chars_prefix(text: &str, count: usize) -> &str {
    text.char_indices().nth(count).map_or(text, |(at, _)| text.get(..at).unwrap_or(text))
}

/// One line for speech, without FTS highlight brackets, clipped with an ellipsis.
fn snippet_line(text: Option<&str>) -> Option<String> {
    let text = text.filter(|t| !t.is_empty())?;
    let stripped = text.replace(['[', ']'], "");
    let clean = stripped.split(nx_base::compat::is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    if clean.chars().count() <= SNIPPET_CHARS {
        return Some(clean);
    }
    let cut = chars_prefix(&clean, SNIPPET_CHARS - 1).trim_end_matches(nx_base::compat::is_py_space);
    Some(format!("{cut}…"))
}

pub(crate) fn human_age(seconds: f64) -> String {
    let value = (seconds as i64).max(0);
    match value {
        v if v < 60 => "just now".into(),
        v if v < 3600 => format!("{}m ago", v / 60),
        v if v < 86400 => format!("{}h ago", v / 3600),
        v => format!("{}d ago", v / 86400),
    }
}

fn window_label(days: Option<f64>) -> String {
    let Some(days) = days else { return "all time".into() };
    if (days - days.round_ties_even()).abs() < 1e-9 {
        let whole = days.round_ties_even() as i64;
        return format!("{whole} day{}", if whole == 1 { "" } else { "s" });
    }
    format!("{days:.1} days")
}

fn handle_base(title: &str) -> String {
    let all = tokens(Some(title));
    let mut words: Vec<&String> = all.iter().filter(|t| !STOPWORDS.contains(t.as_str())).collect();
    if words.is_empty() {
        words = all.iter().collect();
    }
    let mut picked: Vec<&str> = Vec::new();
    let mut length = 0;
    for word in words {
        if picked.len() >= 4 {
            break;
        }
        let size = word.chars().count();
        if !picked.is_empty() && length + size + 1 > MAX_HANDLE_CHARS - 8 {
            break;
        }
        picked.push(word);
        length += size + 1;
    }
    let joined = picked.join("-");
    let mut base = joined.trim_matches('-');
    if base.is_empty() {
        base = "session";
    }
    let clipped = chars_prefix(base, MAX_HANDLE_CHARS).trim_matches('-');
    if clipped.is_empty() { "session".into() } else { clipped.into() }
}

pub(crate) fn normalize_handle(handle: &str) -> String {
    static NON: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_\-]+").ok());
    static HYPHENS: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"-+").ok());
    let folded = fold(py_strip(handle).trim_matches(['"', '\''])).replace('_', "-");
    let (Some(non), Some(hyphens)) = (NON.as_ref(), HYPHENS.as_ref()) else { return String::new() };
    hyphens.replace_all(&non.replace_all(&folded, "-"), "-").trim_matches('-').to_owned()
}

fn levenshtein(left: &[char], right: &[char]) -> usize {
    if left == right {
        return 0;
    }
    if left.is_empty() {
        return right.len();
    }
    if right.is_empty() {
        return left.len();
    }
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for (i, source) in left.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, target) in right.iter().enumerate() {
            let value = (current[j] + 1).min(previous[j + 1] + 1).min(previous[j] + usize::from(source != target));
            current.push(value);
        }
        previous = current;
    }
    previous.last().copied().unwrap_or(0)
}

fn trigrams(value: &str) -> HashSet<[char; 3]> {
    let padded: Vec<char> = format!("  {value}  ").chars().collect();
    padded.windows(3).map(|w| [w[0], w[1], w[2]]).collect()
}

fn dice(left: &str, right: &str) -> f64 {
    let (a, b) = (trigrams(left), trigrams(right));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    (2 * a.intersection(&b).count()) as f64 / (a.len() + b.len()) as f64
}

/// A small, deterministic sound-alike key, aimed at STT-mangled identifiers.
fn phonetic(value: &str) -> String {
    let mut text = value.to_owned();
    for (from, to) in [
        ("ph", "f"),
        ("th", "t"),
        ("ck", "k"),
        ("dg", "j"),
        ("tch", "ch"),
        ("oo", "u"),
        ("ou", "u"),
        ("ee", "i"),
        ("ea", "i"),
        ("ie", "i"),
        ("ai", "e"),
        ("ay", "e"),
        ("ey", "i"),
    ] {
        text = text.replace(from, to);
    }
    if text.ends_with('y') {
        text.pop();
        text.push('i');
    }
    let chars: Vec<char> = text.chars().collect();
    let soft: String = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| match c {
            'c' if matches!(chars.get(i + 1), Some('e' | 'i' | 'y')) => 's',
            'c' => 'k',
            other => other,
        })
        .collect();
    let text = soft.replace('q', "k").replace('x', "ks").replace('z', "s").replace("wh", "w");
    let text = text.replace("kn", "n").replace("wr", "r");
    let mut out: Vec<char> = text.chars().collect();
    out.dedup_by(|a, b| a == b && *a != '\n');
    out.into_iter().collect()
}

/// Best score and matching method for one query token against one field token.
pub(crate) fn token_similarity(query: &str, candidate: &str, min_similarity: f64) -> (f64, &'static str) {
    if query == candidate {
        return (1.0, "exact");
    }
    let q: Vec<char> = query.chars().collect();
    let c: Vec<char> = candidate.chars().collect();
    let shortest = q.len().min(c.len());
    let longest = q.len().max(c.len());
    let (mut best, mut method) = (0.0, "");
    if shortest >= 3 && (candidate.starts_with(query) || query.starts_with(candidate)) {
        (best, method) = (0.86 + 0.12 * (shortest as f64 / longest as f64), "prefix");
    } else if shortest >= 3 && (candidate.contains(query) || query.contains(candidate)) {
        (best, method) = (0.86, "substring");
    }
    let edit = 1.0 - levenshtein(&q, &c) as f64 / longest as f64;
    if edit > best {
        (best, method) = (edit, "edit");
    }
    let similar = dice(query, candidate);
    if similar > best {
        (best, method) = (similar, "trigram");
    }
    let (left, right) = (phonetic(query), phonetic(candidate));
    if left.chars().count() >= 2 && left == right && best < 0.84 {
        (best, method) = (0.84, "phonetic");
    }
    if best >= min_similarity { (best, method) } else { (0.0, "") }
}

/// Score one field: `(strength, matched, fuzzy_used)`. Less than 60% of the query words is no match, which keeps
/// a single incidental word from turning a whole field into a candidate.
fn field_similarity(query: &[String], value: Option<&str>, min_similarity: f64) -> (f64, bool, bool) {
    let none = (0.0, false, false);
    if query.is_empty() || value.is_none_or(str::is_empty) {
        return none;
    }
    let field = tokens(value);
    if field.is_empty() {
        return none;
    }
    if query.len() <= field.len() && field.windows(query.len()).any(|w| w == query) {
        return (1.0, true, false);
    }
    let scores: Vec<(f64, &str)> = query
        .iter()
        .map(|q| {
            let mut best = (-1.0, "");
            for f in &field {
                let item = token_similarity(q, f, min_similarity);
                if item.0 > best.0 {
                    best = item;
                }
            }
            best
        })
        .collect();
    let matched = scores.iter().filter(|s| s.0 > 0.0).count();
    if (matched as f64 / query.len() as f64) < FUZZY_FIELD_COVERAGE {
        return none;
    }
    let strength = py_sum(scores.iter().map(|s| s.0)) / query.len() as f64;
    let fuzzy = scores.iter().any(|s| matches!(s.1, "edit" | "trigram" | "phonetic"));
    (strength, true, fuzzy)
}

/// `round(value, places)`.
pub(crate) fn round(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().unwrap_or(value)
}

/// One line explaining why a session matched, for speech and cards.
#[derive(Clone, Debug)]
pub struct MatchReason {
    pub kind: String,
    pub text: Option<String>,
    pub score: f64,
}

impl MatchReason {
    pub fn line(&self) -> String {
        if self.kind == "recent" {
            return "recent activity".into();
        }
        let label = match self.kind.as_str() {
            "title" => "title",
            "title_fuzzy" => "close to title",
            "project" => "project",
            "project_fuzzy" => "close to project",
            "branch" => "branch",
            "branch_fuzzy" => "close to branch",
            "user" => "you wrote",
            "final_answer" => "an answer said",
            "topic" => "topic",
            "topic_fuzzy" => "close to topic",
            "indexed" => "indexed text",
            other => return self.labelled(&other.replace('_', " ")),
        };
        self.labelled(label)
    }

    fn labelled(&self, label: &str) -> String {
        match self.text.as_deref().filter(|t| !t.is_empty()) {
            Some(text) => format!("{label} \"{text}\""),
            None => label.into(),
        }
    }

    pub fn as_dict(&self) -> Value {
        json!({"kind": self.kind, "text": self.text, "score": round(self.score, 6), "line": self.line()})
    }
}

/// One match, already carrying its handle, why-line and score components.
#[derive(Clone, Debug)]
pub struct RankedSession {
    pub session_id: String,
    pub handle: String,
    pub title: String,
    pub project_id: String,
    pub project_name: String,
    pub branch: Option<String>,
    pub archived: bool,
    pub state: Option<String>,
    pub updated: f64,
    pub age_days: f64,
    pub score: f64,
    pub text_score: f64,
    pub recency: f64,
    pub boost: f64,
    pub boosts: Vec<&'static str>,
    pub reasons: Vec<MatchReason>,
    pub snippet: Option<String>,
}

impl RankedSession {
    pub fn why(&self) -> String {
        self.reasons.first().map_or_else(|| "recent activity".into(), MatchReason::line)
    }

    pub fn describe(&self) -> String {
        let mut flags =
            vec![if self.project_name.is_empty() { "(unknown project)".to_owned() } else { self.project_name.clone() }];
        if self.archived {
            flags.push("archived".into());
        }
        if let Some(state) = self.state.as_deref().filter(|s| !s.is_empty())
            && !(self.archived && state == "archived")
        {
            flags.push(state.replace('_', " "));
        }
        format!(
            "{}: {} ({}) - {}; {}",
            self.handle,
            self.title,
            flags.join(", "),
            self.why(),
            human_age(self.age_days * 86400.0)
        )
    }

    pub fn as_dict(&self, include_ids: bool) -> Value {
        let mut out = json!({
            "handle": self.handle,
            "title": self.title,
            "project_name": self.project_name,
            "branch": self.branch,
            "archived": self.archived,
            "state": self.state,
            "updated": self.updated,
            "age_days": round(self.age_days, 4),
            "score": round(self.score, 6),
            "text_score": round(self.text_score, 6),
            "recency": round(self.recency, 6),
            "boost": round(self.boost, 6),
            "boosts": self.boosts,
            "why": self.why(),
            "reasons": self.reasons.iter().map(MatchReason::as_dict).collect::<Vec<_>>(),
            "snippet": self.snippet,
        });
        if include_ids {
            out["session_id"] = json!(self.session_id);
            out["project_id"] = json!(self.project_id);
        }
        out
    }
}

/// Close candidates that must be put to the user as a question.
#[derive(Clone, Debug)]
pub struct Ambiguity {
    pub candidates: Vec<RankedSession>,
    pub ratio: f64,
    pub question: String,
}

impl Ambiguity {
    pub fn as_dict(&self, include_ids: bool) -> Value {
        json!({
            "ratio": round(self.ratio, 6),
            "question": self.question,
            "candidates": self.candidates.iter().map(|c| c.as_dict(include_ids)).collect::<Vec<_>>(),
        })
    }
}

/// A ranked search result with its window, clipping and ambiguity made explicit.
#[derive(Clone, Debug)]
pub struct RetrievalResult {
    pub query: String,
    pub query_tokens: Vec<String>,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub window_days: Option<f64>,
    pub window_since: Option<f64>,
    pub explicit_since: bool,
    pub widened: bool,
    pub widened_from_days: Option<f64>,
    pub include_archived: bool,
    pub results: Vec<RankedSession>,
    pub ambiguity: Option<Ambiguity>,
    pub total_matched: usize,
    pub clipped: usize,
    pub notes: Vec<String>,
    pub confidence_floor: f64,
    pub project_mismatch: bool,
}

impl RetrievalResult {
    pub fn ambiguous(&self) -> bool {
        self.ambiguity.is_some()
    }

    /// The best match is too loose to act on; the Manager says what it found and asks.
    pub fn weak(&self) -> bool {
        self.project_mismatch
            || (!self.query_tokens.is_empty() && self.best().is_some_and(|b| b.text_score < self.confidence_floor))
    }

    pub fn best(&self) -> Option<&RankedSession> {
        self.results.first()
    }

    /// The top result only when there is one safe, unambiguous answer.
    pub fn choice(&self) -> Option<&RankedSession> {
        if self.ambiguity.is_some() || self.weak() { None } else { self.best() }
    }

    pub fn describe_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.results.iter().map(RankedSession::describe).collect();
        lines.extend(self.notes.iter().cloned());
        if let Some(ambiguity) = &self.ambiguity {
            lines.push(ambiguity.question.clone());
        }
        if lines.is_empty() { vec!["No matches.".into()] } else { lines }
    }

    pub fn as_dict(&self, include_ids: bool) -> Value {
        let mut out = json!({
            "query": self.query,
            "query_tokens": self.query_tokens,
            "project_name": self.project_name,
            "window": {
                "days": self.window_days,
                "since": self.window_since,
                "explicit_since": self.explicit_since,
                "widened": self.widened,
                "widened_from_days": self.widened_from_days,
            },
            "archived_included": self.include_archived,
            "results": self.results.iter().map(|r| r.as_dict(include_ids)).collect::<Vec<_>>(),
            "ambiguous": self.ambiguous(),
            "ambiguity": self.ambiguity.as_ref().map(|a| a.as_dict(include_ids)),
            "choice": self.choice().map(|c| &c.handle),
            "weak": self.weak(),
            "total_matched": self.total_matched,
            "shown": self.results.len(),
            "clipped": self.clipped,
            "notes": self.notes,
        });
        if include_ids && let Some(id) = self.project_id.as_deref().filter(|p| !p.is_empty()) {
            out["project_id"] = json!(id);
        }
        out
    }
}

/// Per-turn evidence the ranker may use without computing state. Session values are ids; project values may be an
/// id, a project name or a path.
#[derive(Clone, Debug, Default)]
pub struct RankingContext {
    pub needs_attention: BTreeSet<String>,
    pub on_screen_session: Option<String>,
    pub on_screen_project: Option<String>,
    pub recently_discussed: BTreeSet<String>,
    pub project_in_focus: Option<String>,
}

type OnAssign = Box<dyn Fn(&str, &str) + Send + Sync>;

#[derive(Default)]
struct Handles {
    by_session: HashMap<String, String>,
    by_handle: HashMap<String, String>,
    order: Vec<String>,
}

/// Derive, de-duplicate and resolve spoken session handles. A handle is stable for the life of the registry:
/// changing a session title does not rename it.
#[derive(Default)]
pub struct HandleRegistry {
    inner: Mutex<Handles>,
    on_assign: Option<OnAssign>,
}

impl HandleRegistry {
    pub fn new(
        handles: impl IntoIterator<Item = (String, String)>,
        on_assign: Option<OnAssign>,
    ) -> Result<Self, RetrievalError> {
        let mut inner = Handles::default();
        for (session_id, handle) in handles {
            let normalized = normalize_handle(&handle);
            if normalized.is_empty() {
                continue;
            }
            if let Some(owner) = inner.by_handle.get(&normalized)
                && owner != &session_id
            {
                return Err(RetrievalError::Value(format!(
                    "duplicate handle {} for {} and {}",
                    py_repr(&normalized),
                    py_repr(owner),
                    py_repr(&session_id)
                )));
            }
            if inner.by_session.insert(session_id.clone(), normalized.clone()).is_none() {
                inner.order.push(session_id.clone());
            }
            inner.by_handle.insert(normalized, session_id);
        }
        Ok(Self { inner: Mutex::new(inner), on_assign })
    }

    pub fn assign(&self, session_id: &str, title: &str) -> String {
        let candidate = {
            let mut inner = lock(&self.inner);
            if let Some(existing) = inner.by_session.get(session_id) {
                return existing.clone();
            }
            let base = handle_base(title);
            let mut candidate = base.clone();
            let mut suffix = 2;
            while inner.by_handle.contains_key(&candidate) {
                candidate = format!("{base}-{suffix}");
                suffix += 1;
            }
            inner.by_session.insert(session_id.into(), candidate.clone());
            inner.by_handle.insert(candidate.clone(), session_id.into());
            inner.order.push(session_id.into());
            candidate
        };
        if let Some(on_assign) = &self.on_assign {
            on_assign(session_id, &candidate);
        }
        candidate
    }

    pub fn handle(&self, session_id: &str) -> Option<String> {
        lock(&self.inner).by_session.get(session_id).cloned()
    }

    pub fn resolve(&self, handle: &str) -> Option<String> {
        let normalized = normalize_handle(handle);
        lock(&self.inner).by_handle.get(&normalized).cloned()
    }

    /// Session id to handle, in assignment order.
    pub fn snapshot(&self) -> Map<String, Value> {
        let inner = lock(&self.inner);
        inner
            .order
            .iter()
            .filter_map(|id| inner.by_session.get(id).map(|h| (id.clone(), Value::from(h.clone()))))
            .collect()
    }

    pub fn len(&self) -> usize {
        lock(&self.inner).by_session.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

struct FtsHit {
    kind: String,
    snippet: Option<String>,
    credit: HashMap<String, f64>,
}

impl FtsHit {
    fn coverage(&self, tokens: &[String]) -> f64 {
        if tokens.is_empty() {
            return 0.0;
        }
        py_sum(tokens.iter().map(|t| self.credit.get(t).copied().unwrap_or(0.0))) / tokens.len() as f64
    }
}

/// Which query tokens a hit really matched, read from the snippet's highlighted words.
fn credit(row: &Map<String, Value>, wanted: &[String]) -> HashMap<String, f64> {
    static HIGHLIGHT: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").ok());
    let raw = row.get("snippet").and_then(Value::as_str).unwrap_or("");
    let matched: HashSet<String> = HIGHLIGHT
        .as_ref()
        .map(|h| h.captures_iter(raw).flat_map(|c| tokens(c.get(1).map(|m| m.as_str()))).collect())
        .unwrap_or_default();
    if matched.is_empty() {
        // No highlight to judge by: trust the match.
        return wanted.iter().map(|t| (t.clone(), 1.0)).collect();
    }
    let mut out = HashMap::new();
    for token in wanted {
        let size = token.chars().count() as f64;
        if matched.contains(token)
            || matched.iter().any(|w| w.starts_with(token) && size / w.chars().count() as f64 >= LOOSE_PREFIX_RATIO)
        {
            out.insert(token.clone(), 1.0);
        } else if matched.iter().any(|w| w.starts_with(token)) {
            out.insert(token.clone(), LOOSE_CREDIT);
        }
    }
    out
}

fn take_fts(hits: &mut HashMap<String, FtsHit>, row: &Map<String, Value>, wanted: &[String]) {
    let Some(session_id) = row.get("session_id").and_then(Value::as_str) else { return };
    let kind = row.get("kind").and_then(Value::as_str).filter(|k| !k.is_empty()).unwrap_or("user");
    let snippet = snippet_line(row.get("snippet").and_then(Value::as_str));
    let credit = credit(row, wanted);
    match hits.get_mut(session_id) {
        None => {
            hits.insert(session_id.into(), FtsHit { kind: kind.into(), snippet, credit });
        }
        Some(existing) => {
            for (token, value) in credit {
                let entry = existing.credit.entry(token).or_insert(0.0);
                *entry = entry.max(value);
            }
            if kind_weight(kind) > kind_weight(&existing.kind) {
                existing.kind = kind.into();
                existing.snippet = snippet;
            }
        }
    }
}

struct Scored {
    session: Session,
    project_name: String,
    branch: Option<String>,
    state: Option<String>,
    text_score: f64,
    recency: f64,
    boost: f64,
    boosts: Vec<&'static str>,
    score: f64,
    reasons: Vec<MatchReason>,
    snippet: Option<String>,
}

/// Arguments of `find_sessions`.
#[derive(Clone, Debug)]
pub struct Find {
    pub query: String,
    /// A project id, name or path.
    pub project: Option<String>,
    pub state: Option<String>,
    /// The unified state keyed by session id, needed with `state` other than `archived`.
    pub states: Option<HashMap<String, String>>,
    /// Epoch seconds floor; a hard window.
    pub since: Option<f64>,
    pub limit: i64,
    pub context: RankingContext,
    pub include_archived: bool,
    pub widen: bool,
    /// Include restricted WhatsApp chat sessions (`kind == "chat"`).
    pub include_chat: bool,
}

impl Default for Find {
    fn default() -> Self {
        Self {
            query: String::new(),
            project: None,
            state: None,
            states: None,
            since: None,
            limit: DEFAULT_LIMIT,
            context: RankingContext::default(),
            include_archived: true,
            widen: true,
            include_chat: false,
        }
    }
}

struct Search<'a> {
    tokens: &'a [String],
    project: Option<&'a Project>,
    limit: usize,
    find: &'a Find,
    state: Option<&'a str>,
    now: f64,
    named_project: Option<&'a str>,
}

pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

#[derive(Clone)]
pub struct Retriever {
    pub store: Store,
    pub clock: Clock,
    pub handles: Arc<HandleRegistry>,
    pub half_life_days: f64,
    pub recency_floor: f64,
    pub confidence_floor: f64,
    pub default_window_days: f64,
    pub widen_days: Vec<Option<f64>>,
    pub ambiguity_ratio: f64,
    pub fuzzy_threshold: f64,
    pub max_limit: i64,
    /// `Session.branch` when the store supplies a real branch; inert otherwise, as in Python.
    pub branch: Option<BranchResolver>,
}

pub type BranchResolver = Arc<dyn Fn(&Session) -> Option<String> + Send + Sync>;

impl Retriever {
    pub fn new(store: Store, clock: Option<Clock>, handles: Option<Arc<HandleRegistry>>) -> Self {
        Self {
            store,
            clock: clock.unwrap_or_else(|| Arc::new(nx_base::time::now)),
            handles: handles.unwrap_or_default(),
            half_life_days: DEFAULT_HALF_LIFE_DAYS,
            recency_floor: DEFAULT_RECENCY_FLOOR,
            confidence_floor: DEFAULT_CONFIDENCE,
            default_window_days: DEFAULT_WINDOW_DAYS,
            widen_days: DEFAULT_WIDEN_DAYS.to_vec(),
            ambiguity_ratio: DEFAULT_AMBIGUITY_RATIO,
            fuzzy_threshold: DEFAULT_FUZZY_THRESHOLD,
            max_limit: MAX_LIMIT,
            branch: None,
        }
    }

    pub fn with_branch(mut self, branch: BranchResolver) -> Self {
        self.branch = Some(branch);
        self
    }

    pub fn handle_for(&self, session: &Session) -> String {
        self.handles.assign(&session.id, &session.title)
    }

    pub fn resolve_id(&self, handle: &str) -> Option<String> {
        self.handles.resolve(handle)
    }

    pub fn resolve(&self, handle: &str) -> Result<Option<Session>, RetrievalError> {
        match self.resolve_id(handle) {
            Some(id) => Ok(self.store.db().session(&id)?),
            None => Ok(None),
        }
    }

    /// Find and rank sessions for the Manager's `find_sessions` tool.
    pub fn find_sessions(&self, find: &Find) -> Result<RetrievalResult, RetrievalError> {
        if find.limit < 1 {
            return Err(RetrievalError::Value("limit must be positive".into()));
        }
        let limit = find.limit.min(self.max_limit) as usize;
        let state =
            find.state.as_deref().filter(|s| !s.is_empty()).map(|s| caseless::default_case_fold_str(py_strip(s)));
        if let Some(state) = state.as_deref().filter(|s| !s.is_empty()) {
            if !SESSION_STATES.contains(&state) {
                return Err(RetrievalError::Retrieval(format!(
                    "unknown session state {}; expected one of: {}",
                    py_repr(state),
                    SESSION_STATES.join(", ")
                )));
            }
            if state != "archived" && find.states.is_none() {
                return Err(RetrievalError::Retrieval(
                    "state filtering needs states= from the unified session_state() result; \
                     only state=\"archived\" can be read from Store alone"
                        .into(),
                ));
            }
        }

        let project = self.resolve_project(find.project.as_deref())?;
        let mut words = query_tokens(&find.query);
        let mut named = None;
        if project.is_none() && !words.is_empty() {
            (named, words) = self.named_project(words)?;
        }
        let now = (self.clock)();
        let search = Search {
            tokens: &words,
            project: project.as_ref(),
            limit,
            find,
            state: state.as_deref().filter(|s| !s.is_empty()),
            now,
            named_project: named.as_ref().map(|p| p.id.as_str()),
        };

        let mut windows: Vec<(Option<f64>, Option<f64>)> = Vec::new();
        if let Some(since) = find.since {
            windows.push((Some(since), Some(((now - since) / 86400.0).max(0.0))));
        } else if !words.is_empty() {
            // A query looks at all of history: a narrow window would hide an equally good older match and let a
            // confident wrong answer through.
            windows.push((None, None));
        } else {
            windows.push((Some(now - self.default_window_days * 86400.0), Some(self.default_window_days)));
            if find.widen {
                for days in &self.widen_days {
                    let Some(previous) = windows.last().and_then(|w| w.1) else { break };
                    if days.is_some_and(|d| d <= previous) {
                        continue;
                    }
                    windows.push((days.map(|d| now - d * 86400.0), *days));
                }
            }
        }

        let mut scored: Vec<Scored> = Vec::new();
        let mut selected = 0;
        let mut best_text = -1.0;
        for (index, (cutoff, _)) in windows.iter().enumerate() {
            let found = self.collect(&search, *cutoff)?;
            let top = found.iter().map(|i| i.text_score).fold(0.0, f64::max);
            let nonempty = !found.is_empty();
            if nonempty && (scored.is_empty() || top > best_text) {
                (scored, selected, best_text) = (found, index, top);
            }
            // A browse or a strong match ends the search; a hard `since` never widens.
            if find.since.is_some() || (nonempty && (words.is_empty() || top >= STRONG_MATCH)) {
                break;
            }
        }
        if scored.is_empty() {
            selected = if find.since.is_none() { windows.len() - 1 } else { 0 };
        }

        let (cutoff, mut days) = windows.get(selected).copied().unwrap_or((None, None));
        if let Some(since) = find.since {
            days = Some(((now - since) / 86400.0).max(0.0));
        }
        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.session.updated.total_cmp(&a.session.updated))
                .then_with(|| {
                    caseless::default_case_fold_str(&a.session.title)
                        .cmp(&caseless::default_case_fold_str(&b.session.title))
                })
                .then_with(|| a.session.id.cmp(&b.session.id))
        });
        let total = scored.len();
        let (close, ratio) = self.close_candidates(&scored, !words.is_empty());

        // Handles are assigned in ascending index order, over the shown and the close ones.
        let mut keep: BTreeSet<usize> = (0..limit.min(total)).collect();
        keep.extend(close.iter().copied());
        let ranked: HashMap<usize, RankedSession> =
            keep.iter().filter_map(|&i| scored.get(i).map(|s| (i, self.ranked(s, now)))).collect();
        let results: Vec<RankedSession> = (0..limit.min(total)).filter_map(|i| ranked.get(&i).cloned()).collect();
        let ambiguity = (close.len() >= 2).then(|| {
            let candidates: Vec<RankedSession> = close.iter().filter_map(|i| ranked.get(i).cloned()).collect();
            let question = match candidates.as_slice() {
                [first, second, ..] => format!(
                    "Which one did you mean: {} ({}) or {} ({})?",
                    first.handle,
                    first.why(),
                    second.handle,
                    second.why()
                ),
                _ => String::new(),
            };
            Ambiguity { candidates, ratio, question }
        });

        let clipped = total.saturating_sub(results.len());
        let mismatch = named.as_ref().is_some_and(|n| results.first().is_some_and(|r| r.project_id != n.id));
        let mut notes = self.notes(find, total, selected, &windows, days, clipped, limit, words.is_empty());
        if mismatch && let Some(named) = &named {
            notes.push(format!("Nothing in {} fits; the best match is in another project.", named.name));
        }
        let widened = find.since.is_none() && selected > 0;
        Ok(RetrievalResult {
            query: find.query.clone(),
            query_tokens: words.clone(),
            project_id: project.as_ref().map(|p| p.id.clone()),
            project_name: project.as_ref().map(|p| p.name.clone()),
            window_days: days,
            window_since: cutoff,
            explicit_since: find.since.is_some(),
            widened,
            widened_from_days: widened.then_some(self.default_window_days),
            include_archived: find.include_archived,
            results,
            ambiguity,
            total_matched: total,
            clipped,
            notes,
            confidence_floor: self.confidence_floor,
            project_mismatch: mismatch,
        })
    }

    /// A project from an id, name or path; `ProjectNotFound` with the known names when unknown or ambiguous.
    pub fn resolve_project(&self, reference: Option<&str>) -> Result<Option<Project>, RetrievalError> {
        let Some(raw) = reference.map(py_strip).filter(|r| !r.is_empty()) else { return Ok(None) };
        let projects = self.store.db().projects(false)?;
        if let Some(project) = projects.iter().find(|p| p.id == raw) {
            return Ok(Some(project.clone()));
        }
        let folded = fold(raw);
        let expanded = resolve_path(raw);
        let matches: Vec<&Project> = projects
            .iter()
            .filter(|p| {
                folded == fold(&p.name)
                    || folded == fold(base_name(&p.path))
                    || folded == fold(&p.path)
                    || expanded.as_deref() == Some(p.path.as_str())
            })
            .collect();
        if let [only] = matches.as_slice() {
            return Ok(Some((*only).clone()));
        }
        let names = |list: Vec<&str>| {
            let mut list = list;
            list.sort_unstable();
            list.join(", ")
        };
        if matches.is_empty() {
            let mut known = names(projects.iter().map(|p| p.name.as_str()).collect());
            if known.is_empty() {
                known = "none".into();
            }
            return Err(RetrievalError::ProjectNotFound(format!(
                "no project matches {}; known projects: {known}",
                py_repr(raw)
            )));
        }
        Err(RetrievalError::ProjectNotFound(format!(
            "project {} is ambiguous ({}); use the project id",
            py_repr(raw),
            names(matches.iter().map(|p| p.name.as_str()).collect())
        )))
    }

    /// A project the words name ("the bug in notebooks"): it boosts that project's sessions, and its word is not
    /// searched for in their text. Only a whole-word match counts, and something must remain.
    fn named_project(&self, words: Vec<String>) -> Result<(Option<Project>, Vec<String>), RetrievalError> {
        let mut by_word: HashMap<String, Vec<Project>> = HashMap::new();
        for project in self.store.db().projects(false)? {
            let both: BTreeSet<String> = [fold(&project.name), fold(base_name(&project.path))].into();
            for word in both {
                if word.chars().count() >= 3 && word.chars().all(char::is_alphanumeric) {
                    by_word.entry(word).or_default().push(project.clone());
                }
            }
        }
        for token in &words {
            if let Some([only]) = by_word.get(token).map(Vec::as_slice) {
                let remaining: Vec<String> = words.iter().filter(|t| *t != token).cloned().collect();
                if !remaining.is_empty() {
                    return Ok((Some(only.clone()), remaining));
                }
            }
        }
        Ok((None, words))
    }

    fn collect(&self, search: &Search<'_>, cutoff: Option<f64>) -> Result<Vec<Scored>, RetrievalError> {
        let find = search.find;
        let projects: HashMap<String, Project> =
            self.store.db().projects(false)?.into_iter().map(|p| (p.id.clone(), p)).collect();
        let archived = if find.include_archived { "include" } else { "exclude" };
        let project_id = search.project.map(|p| p.id.as_str());
        let mut sessions = self.store.db().sessions(project_id, archived, Some("user"))?;
        if find.include_chat && project_id.is_none() {
            sessions.extend(self.store.db().sessions(None, archived, Some("chat"))?);
        }
        let value = |session: &Session| {
            find.states
                .as_ref()
                .and_then(|s| s.get(&session.id))
                .filter(|v| !v.is_empty())
                .map(|v| caseless::default_case_fold_str(v))
        };
        let sessions: Vec<Session> = sessions
            .into_iter()
            .filter(|s| {
                cutoff.is_none_or(|c| s.updated >= c)
                    && search.state.is_none_or(|state| {
                        if state == "archived" { s.archived != 0 } else { value(s).as_deref() == Some(state) }
                    })
            })
            .collect();
        let hits = if search.tokens.is_empty() { HashMap::new() } else { self.fts_hits(search)? };

        let mut scored = Vec::new();
        for session in sessions {
            let project_name = match projects.get(&session.project_id) {
                Some(project) => project.name.clone(),
                None => base_name(&session.directory).to_owned(),
            };
            let branch = self
                .branch
                .as_ref()
                .and_then(|branch| branch(&session))
                .map(|b| py_strip(&b).to_owned())
                .filter(|b| !b.is_empty());
            let (mut evidence, fts_snippet) =
                self.evidence(&session, &project_name, branch.as_deref(), search.tokens, hits.get(&session.id));
            if !search.tokens.is_empty() && evidence.is_empty() {
                continue;
            }
            if search.tokens.is_empty() {
                evidence = vec![(1.0, MatchReason { kind: "recent".into(), text: None, score: 1.0 })];
            }
            evidence.sort_by(|a, b| {
                let order = |r: &MatchReason| kind_order(r.kind.strip_suffix("_fuzzy").unwrap_or(&r.kind));
                b.0.total_cmp(&a.0).then_with(|| order(&b.1).cmp(&order(&a.1)))
            });
            let mut extra: Vec<f64> = evidence.iter().map(|e| e.0).collect();
            extra.sort_by(|a, b| b.total_cmp(a));
            let text_score = match extra.split_first() {
                Some((primary, rest)) => (primary + 0.12 * py_sum(rest.iter().copied())).min(1.0),
                None => 0.0,
            };
            let mut seen = HashSet::new();
            let reasons: Vec<MatchReason> = evidence
                .into_iter()
                .map(|e| e.1)
                .filter(|r| seen.insert((r.kind.strip_suffix("_fuzzy").unwrap_or(&r.kind).to_owned(), r.text.clone())))
                .take(3)
                .collect();
            let snippet = fts_snippet.or_else(|| {
                (!search.tokens.is_empty()).then(|| reasons.first().and_then(|r| r.text.clone())).flatten()
            });
            let decay = 0.5_f64.powf((search.now - session.updated).max(0.0) / 86400.0 / self.half_life_days);
            let recency = self.recency_floor + (1.0 - self.recency_floor) * decay;
            let (mut boost, mut boosts) = boost_for(&session, &project_name, &find.context);
            if search.named_project == Some(session.project_id.as_str()) {
                boost += BOOST_PROJECT_NAMED;
                boosts.push("project named");
            }
            let state = value(&session);
            scored.push(Scored {
                score: text_score * recency * (1.0 + boost),
                session,
                project_name,
                branch,
                state,
                text_score,
                recency,
                boost,
                boosts,
                reasons,
                snippet,
            });
        }
        Ok(scored)
    }

    fn fts_hits(&self, search: &Search<'_>) -> Result<HashMap<String, FtsHit>, RetrievalError> {
        let mut hits = HashMap::new();
        let archived = if search.find.include_archived { "include" } else { "exclude" };
        let project_id = search.project.map(|p| p.id.as_str());
        let row_limit = (search.limit * 6).max(40);
        let kinds: &[&str] =
            if search.find.include_chat && project_id.is_none() { &["user", "chat"] } else { &["user"] };
        let query = |text: &str| -> Result<Vec<serde_json::Map<String, Value>>, RetrievalError> {
            let mut rows = Vec::new();
            for kind in kinds {
                rows.extend(self.store.db().search(text, project_id, archived, row_limit, kind)?);
            }
            Ok(rows)
        };
        for row in query(&search.tokens.join(" "))? {
            take_fts(&mut hits, &row, search.tokens);
        }
        // The store ANDs its words inside one indexed row. Spoken queries spread words across title and messages,
        // so always ask per meaningful word too and let ranking reward coverage across the union.
        if search.tokens.len() > 1 {
            for token in search.tokens {
                for row in query(token)? {
                    take_fts(&mut hits, &row, std::slice::from_ref(token));
                }
            }
        }
        Ok(hits)
    }

    fn evidence(
        &self,
        session: &Session,
        project_name: &str,
        branch: Option<&str>,
        tokens: &[String],
        fts: Option<&FtsHit>,
    ) -> (Vec<(f64, MatchReason)>, Option<String>) {
        let mut evidence = Vec::new();
        for (value, weight, exact, fuzzy) in [
            (Some(session.title.as_str()), 1.0, "title", "title_fuzzy"),
            (session.topic.as_deref(), 0.82, "topic", "topic_fuzzy"),
            (Some(project_name), 0.55, "project", "project_fuzzy"),
            (branch, 0.60, "branch", "branch_fuzzy"),
        ] {
            let (strength, matched, fuzzy_used) = field_similarity(tokens, value, self.fuzzy_threshold);
            if matched && strength != 0.0 {
                let reason = MatchReason {
                    kind: if fuzzy_used { fuzzy } else { exact }.into(),
                    text: snippet_line(value),
                    score: strength * weight,
                };
                evidence.push((strength * weight, reason));
            }
        }
        let mut snippet = None;
        if let Some(fts) = fts {
            let coverage = fts.coverage(tokens);
            if coverage == 0.0 {
                return (evidence, None);
            }
            let strength = kind_weight(&fts.kind) * (0.35 + 0.65 * coverage);
            let kind = if matches!(fts.kind.as_str(), "title" | "topic" | "final_answer" | "user") {
                fts.kind.clone()
            } else {
                "indexed".into()
            };
            evidence.push((strength, MatchReason { kind, text: fts.snippet.clone(), score: strength }));
            snippet = fts.snippet.clone();
        }
        (evidence, snippet)
    }

    fn ranked(&self, scored: &Scored, now: f64) -> RankedSession {
        let session = &scored.session;
        RankedSession {
            session_id: session.id.clone(),
            handle: self.handle_for(session),
            title: session.title.clone(),
            project_id: session.project_id.clone(),
            project_name: scored.project_name.clone(),
            branch: scored.branch.clone(),
            archived: session.archived != 0,
            state: scored.state.clone(),
            updated: session.updated,
            age_days: ((now - session.updated) / 86400.0).max(0.0),
            score: scored.score,
            text_score: scored.text_score,
            recency: scored.recency,
            boost: scored.boost,
            boosts: scored.boosts.clone(),
            reasons: scored.reasons.clone(),
            snippet: scored.snippet.clone(),
        }
    }

    fn close_candidates(&self, scored: &[Scored], has_query: bool) -> (Vec<usize>, f64) {
        let none = (Vec::new(), 1.0);
        if !has_query || scored.len() < 2 || scored.first().is_none_or(|s| s.text_score == 0.0) {
            return none;
        }
        // Closeness is judged on how well the words fit (plus real context boosts), never on recency.
        let fit = |c: &Scored| c.text_score * (1.0 + c.boost);
        let top = scored.iter().map(fit).fold(f64::MIN, f64::max);
        if top <= 0.0 {
            return none;
        }
        let close: Vec<usize> = (0..scored.len()).filter(|&i| fit(&scored[i]) / top >= self.ambiguity_ratio).collect();
        let Some(&second) = close.get(1) else { return none };
        let ratio = fit(&scored[second]) / top;
        (close.into_iter().take(3).collect(), ratio)
    }

    #[allow(clippy::too_many_arguments)]
    fn notes(
        &self,
        find: &Find,
        total: usize,
        selected: usize,
        windows: &[(Option<f64>, Option<f64>)],
        days: Option<f64>,
        clipped: usize,
        limit: usize,
        browse: bool,
    ) -> Vec<String> {
        let mut notes = Vec::new();
        let noun = if browse { "sessions" } else { "matches" };
        let empty = total == 0;
        if let Some(since) = find.since {
            if empty {
                notes.push(format!("No {noun} since {}.", nx_base::time::local_strftime("%Y-%m-%d %H:%M", since)));
            }
        } else if selected > 0 {
            let previous: Vec<String> =
                windows.iter().take(selected).map(|w| format!("the last {}", window_label(w.1))).collect();
            notes.push(format!("No strong {noun} in {}; widened to {}.", previous.join(", "), window_label(days)));
        } else if empty && !find.widen {
            notes.push(format!("No {noun} in the last {}.", window_label(days)));
        } else if empty {
            notes.push(format!("No {noun} found in any window."));
        }
        if clipped > 0 {
            notes.push(format!("Showing {} of {total} {noun}; {clipped} clipped.", total - clipped));
        }
        if find.limit as usize > limit {
            notes.push(format!("Limit capped at {limit}; {} was requested.", find.limit));
        }
        notes
    }
}

fn base_name(path: &str) -> &str {
    Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// `str(Path(raw).expanduser().resolve())`; `None` when it cannot be worked out.
fn resolve_path(raw: &str) -> Option<String> {
    let expanded = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", std::env::var("HOME").ok()?)
        }
        _ => raw.to_owned(),
    };
    let absolute = std::path::absolute(&expanded).ok()?;
    // Resolve links of the longest existing prefix, as `resolve(strict=False)` does.
    let mut out = std::path::PathBuf::new();
    for part in absolute.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => {
                out.push(other);
                if let Ok(real) = std::fs::canonicalize(&out) {
                    out = real;
                }
            }
        }
    }
    out.to_str().map(str::to_owned)
}

fn boost_for(session: &Session, project_name: &str, context: &RankingContext) -> (f64, Vec<&'static str>) {
    let mut boost = 0.0;
    let mut labels = Vec::new();
    let mut add = |value: f64, label| {
        boost += value;
        labels.push(label);
    };
    let project_matches = |reference: &Option<String>| {
        reference.as_deref().filter(|r| !r.is_empty()).is_some_and(|reference| {
            reference == session.project_id
                || fold(reference) == fold(project_name)
                || fold(base_name(reference)) == fold(project_name)
        })
    };
    if context.needs_attention.contains(&session.id) {
        add(BOOST_NEEDS_ATTENTION, "needs attention");
    }
    if context.on_screen_session.as_deref() == Some(session.id.as_str()) {
        add(BOOST_ON_SCREEN_SESSION, "on screen");
    }
    if project_matches(&context.on_screen_project) {
        add(BOOST_ON_SCREEN_PROJECT, "on-screen project");
    }
    if context.recently_discussed.contains(&session.id) {
        add(BOOST_RECENTLY_DISCUSSED, "discussed this episode");
    }
    if project_matches(&context.project_in_focus) {
        add(BOOST_PROJECT_IN_FOCUS, "project in focus");
    }
    (boost, labels)
}
