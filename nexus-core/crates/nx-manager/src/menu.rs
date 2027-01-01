//! Tier 1: the candidate actions Core could run itself, and the deterministic matcher that picks one.
//!
//! Core never sends this list to the LFM server. For each `delegate` it matches the heard transcript against the
//! candidate bindings (session, request, option, decision) and acts only when exactly one action matches.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use crate::context::{WorldRow, columns};
use crate::redact::redact;
use crate::retrieval::{fold, token_similarity};
use crate::stage;

pub const MAX_RELAY: usize = 5;
pub const FIXED: [(&str, &str); 4] = [
    ("start a new session", "luna"),
    ("what's up / status update", "status"),
    ("something else: find, summarise, open, web, weather, multi-step", "luna"),
    ("just chatting, no action", "chat"),
];
pub const ORDINALS: [(&str, &str); 9] = [
    ("one", "first"),
    ("two", "second"),
    ("three", "third"),
    ("four", "fourth"),
    ("five", "fifth"),
    ("six", "sixth"),
    ("seven", "seventh"),
    ("eight", "eighth"),
    ("nine", "ninth"),
];
pub const SIMILARITY: f64 = 0.8;
pub const LABEL_SIMILARITY: f64 = 0.7;
pub const GENERIC: [&str; 8] = ["session", "sessions", "for", "with", "use", "new", "fix", "add"];

pub const AFFIRMATIVE: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "sure",
    "ok",
    "okay",
    "approve",
    "approved",
    "allow",
    "accept",
    "proceed",
    "fine",
    "ahead",
    "confirm",
    "affirmative",
    "ja",
    "jawohl",
    "klar",
    "gerne",
    "einverstanden",
    "si",
    "vale",
    "claro",
    "seguro",
    "adelante",
    "hecho",
    "oui",
    "ouais",
    "accord",
    "bien",
    "entendu",
    "parfait",
    "certo",
    "bene",
    "sim",
    "pode",
    "beleza",
    "ta",
    "graag",
    "akkoord",
    "prima",
    "zeker",
    "garna",
    "absolut",
    "gjerne",
    "tak",
    "jasne",
    "dobrze",
    "ano",
    "jiste",
    "da",
    "да",
    "хорошо",
    "ладно",
    "добре",
    "hai",
    "はい",
    "ええ",
    "好",
    "好的",
    "是",
    "可以",
    "行",
    "네",
    "예",
    "좋아",
    "نعم",
    "evet",
    "tamam",
    "olur",
    "כן",
    "ναι",
    "ενταξει",
    "vang",
    "duoc",
];
pub const NEGATIVE: &[&str] = &[
    "no",
    "nope",
    "not",
    "dont",
    "don",
    "never",
    "deny",
    "denied",
    "stop",
    "cancel",
    "wait",
    "refuse",
    "reject",
    "nein",
    "nicht",
    "kein",
    "keine",
    "abbrechen",
    "stopp",
    "warte",
    "nunca",
    "cancela",
    "espera",
    "non",
    "jamais",
    "annule",
    "attends",
    "mai",
    "annulla",
    "aspetta",
    "nao",
    "nee",
    "niet",
    "annuleer",
    "wacht",
    "nie",
    "anuluj",
    "czekaj",
    "ne",
    "zrus",
    "pockej",
    "нет",
    "не",
    "отмена",
    "стоп",
    "ni",
    "ні",
    "iie",
    "いいえ",
    "だめ",
    "不",
    "不要",
    "不行",
    "取消",
    "아니",
    "아니요",
    "취소",
    "لا",
    "hayir",
    "iptal",
    "לא",
    "οχι",
    "nej",
    "ikke",
    "avbryt",
];
pub const FILLER: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "sure",
    "ok",
    "okay",
    "approve",
    "approved",
    "allow",
    "accept",
    "proceed",
    "fine",
    "ahead",
    "confirm",
    "affirmative",
    "no",
    "nope",
    "not",
    "dont",
    "don",
    "never",
    "deny",
    "denied",
    "stop",
    "cancel",
    "wait",
    "refuse",
    "reject",
    "do",
    "it",
    "that",
    "one",
    "the",
    "this",
    "and",
    "then",
    "just",
    "i",
    "say",
    "said",
    "so",
    "well",
    "uh",
    "um",
    "thanks",
    "thank",
    "you",
    "can",
    "a",
    "go",
    "please",
    "t",
];

/// Words that may follow an affirmative in a plain yes answer ("ja, mach das", "si, por favor",
/// "ok do it") without turning it into a different answer like "Yes, London".
pub const YES_TRAILERS: &[&str] = &[
    "mach",
    "machen",
    "das",
    "es",
    "jetzt",
    "mal",
    "bitte",
    "los",
    "tun",
    "haz",
    "hazlo",
    "lo",
    "la",
    "por",
    "favor",
    "eso",
    "ahora",
    "fais",
    "le",
    "les",
    "vas",
    "y",
    "plait",
    "d",
    "fallo",
    "fai",
    "per",
    "favore",
    "ora",
    "faca",
    "faz",
    "isso",
    "doe",
    "het",
    "maar",
    "nu",
    "alsjeblieft",
    "zrob",
    "to",
    "prosze",
    "teraz",
    "сделай",
    "сделаи",
    "это",
    "пожалуйста",
    "пожалуиста",
    "давай",
    "даваи",
    "сейчас",
    "сеичас",
    "yap",
    "lutfen",
    "simdi",
    "请",
    "吧",
    "现在",
    "해",
    "주세요",
    "요",
    "onegaishimasu",
    "kudasai",
];
pub const DENY_WORDS: &[&str] = &[
    "no", "nope", "not", "dont", "don", "never", "deny", "denied", "stop", "cancel", "wait", "refuse", "reject",
    "block",
];

#[derive(Clone, Debug)]
pub struct Binding {
    /// `answer`, `decide` or `relay`.
    pub action: String,
    pub session_id: String,
    pub handle: String,
    pub request_id: Option<String>,
    pub question_id: Option<String>,
    pub option_id: Option<String>,
    pub option_number: Option<usize>,
    pub label: String,
    pub allow: Option<bool>,
    pub summary: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct MenuLine {
    pub n: usize,
    pub text: String,
    pub kind: String,
    pub binding: Option<Binding>,
}

#[derive(Clone, Debug, Default)]
pub struct Menu {
    pub lines: Vec<MenuLine>,
}

/// A pending question or approval request on a session, as `build_menu` needs it.
pub struct PendingItem {
    pub approve: bool,
    pub request: Value,
}

fn flat(text: &str, limit: usize) -> String {
    let out = redact(text).split(nx_base::compat::is_py_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if out.chars().count() <= limit {
        out
    } else {
        let cut: String = out.chars().take(limit - 1).collect();
        format!("{}…", nx_base::compat::py_strip(&cut))
    }
}

/// Build the menu from non-archived world rows and their pending approvals and questions.
pub fn build_menu(rows: &[WorldRow], pending: impl Fn(&str) -> Vec<PendingItem>) -> Menu {
    let ordered_rows: Vec<WorldRow> = rows.iter().filter(|r| !r.archived).cloned().collect();
    let by_column = columns(&ordered_rows);
    let mut ordered: Vec<WorldRow> = Vec::new();
    for name in ["needs_you", "running", "finished"] {
        ordered.extend(by_column.get(name).cloned().unwrap_or_default());
    }
    let mut entries: Vec<(String, String, Option<Binding>)> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for row in &ordered {
        let handle = row.handle.clone();
        let items = pending(&row.session_id);
        let questions: Vec<&PendingItem> = items.iter().filter(|i| !i.approve).collect();
        let approvals: Vec<&PendingItem> = items.iter().filter(|i| i.approve).collect();
        for request in questions {
            let list: Vec<&Value> = request
                .request
                .get("questions")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter(|q| q.is_object()).collect())
                .unwrap_or_default();
            if list.len() != 1 {
                continue; // a multi-question request is Luna's
            }
            let request_id = request.request.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
            for question in list {
                let options: Vec<&Value> = question
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter(|o| o.is_object()).collect())
                    .unwrap_or_default();
                let question_id = question.get("id").map(value_str).unwrap_or_default();
                for (index, option) in options.iter().enumerate() {
                    let raw_label = option.get("label").and_then(Value::as_str).unwrap_or("");
                    let label = flat(raw_label, 80);
                    let option_id = option.get("id").map(value_str).unwrap_or_default();
                    if label.is_empty() || !seen.insert((request_id.clone(), option_id.clone())) {
                        continue;
                    }
                    entries.push((
                        format!("answer {handle}'s question: {label}"),
                        "act".into(),
                        Some(Binding {
                            action: "answer".into(),
                            session_id: row.session_id.clone(),
                            handle: handle.clone(),
                            request_id: Some(request_id.clone()),
                            question_id: Some(question_id.clone()),
                            option_id: Some(option_id),
                            option_number: Some(index + 1),
                            label,
                            allow: None,
                            summary: String::new(),
                            title: row.title.clone(),
                        }),
                    ));
                }
            }
        }
        for request in approvals {
            let approval_id = request.request.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
            if approval_id.is_empty() || !seen.insert(("a".into(), approval_id.clone())) {
                continue;
            }
            let session_id = request.request.get("session_id").and_then(Value::as_str).unwrap_or("");
            let card = stage::approval(session_id, "", &approval_id, &request.request);
            let summary = flat(card["summary"].as_str().unwrap_or(""), 80);
            for (allow, verb) in [(true, "allow"), (false, "deny")] {
                entries.push((
                    format!("{verb} {handle} to {summary}"),
                    "act".into(),
                    Some(Binding {
                        action: "decide".into(),
                        session_id: row.session_id.clone(),
                        handle: handle.clone(),
                        request_id: Some(approval_id.clone()),
                        question_id: None,
                        option_id: None,
                        option_number: None,
                        label: String::new(),
                        allow: Some(allow),
                        summary: summary.clone(),
                        title: row.title.clone(),
                    }),
                ));
            }
        }
    }
    let mut relayed = 0;
    for row in &ordered {
        if relayed >= MAX_RELAY {
            break;
        }
        if row.archived {
            continue;
        }
        entries.push((
            format!("send your words to session {}", row.handle),
            "act".into(),
            Some(Binding {
                action: "relay".into(),
                session_id: row.session_id.clone(),
                handle: row.handle.clone(),
                request_id: None,
                question_id: None,
                option_id: None,
                option_number: None,
                label: String::new(),
                allow: None,
                summary: String::new(),
                title: row.title.clone(),
            }),
        ));
        relayed += 1;
    }
    for (text, kind) in FIXED {
        entries.push((text.into(), kind.into(), None));
    }
    Menu {
        lines: entries
            .into_iter()
            .enumerate()
            .map(|(i, (text, kind, binding))| MenuLine { n: i + 1, text, kind, binding })
            .collect(),
    }
}

fn value_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// `re.sub(r"[^\w]+", " ", _fold(text)).split()`.
fn split_words(text: &str) -> Vec<String> {
    let folded = fold(text);
    folded.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

const QUANTIFIERS: [&str; 6] = ["everything", "all", "every", "any", "anything", "each"];
const LEAD: [&[&str]; 7] =
    [&["can", "you"], &["could", "you"], &["would", "you"], &["please"], &["hey"], &["ok"], &["okay"]];
const OPENERS: [&str; 3] = ["ask", "tell", "remind"];

fn like(unit: &str, name: &str) -> bool {
    unit.chars().count() >= 3 && name.chars().count() >= 3 && token_similarity(unit, name, 0.66).0 >= SIMILARITY
}

/// Single words and joins of two or three neighbours ("SQ light" is one word to the model).
fn units(words: &[String]) -> Vec<String> {
    let mut out: Vec<String> = words.to_vec();
    for i in 0..words.len().saturating_sub(1) {
        out.push(format!("{}{}", words[i], words[i + 1]));
    }
    for i in 0..words.len().saturating_sub(2) {
        out.push(format!("{}{}{}", words[i], words[i + 1], words[i + 2]));
    }
    out
}

fn name_tokens(handle: &str, title: &str) -> BTreeSet<String> {
    let spelled = format!("{handle} {title}").replace(['-', '_'], " ");
    split_words(&spelled)
        .into_iter()
        .filter(|t| t.chars().count() >= 3 && !FILLER.contains(&t.as_str()) && !GENERIC.contains(&t.as_str()))
        .collect()
}

/// Sessions the words fuzzily name. A session whose whole name was heard outranks one named by a single word.
pub fn named_sessions(words: &[String], world: &[(String, String, String)], strong_only: bool) -> HashSet<String> {
    let mut strong = HashSet::new();
    let mut weak = HashSet::new();
    for (session_id, handle, title) in world {
        let tokens = name_tokens(handle, title);
        let hit: HashSet<&String> = tokens.iter().filter(|t| words.iter().any(|w| like(w, t))).collect();
        if !hit.is_empty() && hit.len() == tokens.len() {
            strong.insert(session_id.clone());
        } else if !hit.is_empty() {
            weak.insert(session_id.clone());
        }
    }
    if strong_only || !strong.is_empty() { strong } else { weak }
}

fn strip_lead(words: &[String]) -> Vec<String> {
    let mut rest = words.to_vec();
    loop {
        let lead = LEAD.iter().find(|p| rest.len() >= p.len() && p.iter().zip(&rest).all(|(a, b)| a == b));
        match lead {
            None => return rest,
            Some(p) => rest = rest[p.len()..].to_vec(),
        }
    }
}

/// Starts like "ask ...", "tell ...", "say to ...", "let ... know", "check with ...", "remind ...".
pub fn opens_with_request(words: &[String]) -> bool {
    let rest = strip_lead(words);
    let Some(first) = rest.first() else { return false };
    if OPENERS.contains(&first.as_str()) {
        return !matches!(rest.get(1).map(String::as_str), Some("me" | "us" | "myself"));
    }
    if first == "say" && rest.get(1).map(String::as_str) == Some("to") {
        return true;
    }
    if first == "check" && rest.get(1).map(String::as_str) == Some("with") {
        return true;
    }
    first == "let" && rest[1..].iter().any(|w| w == "know")
}

pub fn polarity(words: &[String]) -> Option<&'static str> {
    let heard: HashSet<&str> = words.iter().map(String::as_str).collect();
    let yes = AFFIRMATIVE.iter().any(|w| heard.contains(w));
    let no = DENY_WORDS.iter().any(|w| heard.contains(w));
    if no {
        return if yes { None } else { Some("no") };
    }
    if yes || (heard.contains("do") && heard.contains("it")) { Some("yes") } else { None }
}

fn sound(word: &str) -> String {
    word.replace("gh", "").trim_end_matches('e').to_owned()
}

fn option_matches(binding: &Binding, words: &[String], units: &[String], numbers: bool) -> bool {
    let label: String = split_words(&binding.label).concat();
    // ASR garbles a long option word: looser than for a session name
    let floor = if label.chars().count() >= 6 { LABEL_SIMILARITY } else { SIMILARITY };
    if !label.is_empty()
        && units.iter().any(|u| u.chars().count() >= 3 && token_similarity(&sound(u), &sound(&label), floor).0 >= floor)
    {
        return true;
    }
    if !numbers {
        return false;
    }
    let number = binding.option_number.unwrap_or(0);
    let (cardinal, ordinal) = if (1..=9).contains(&number) { ORDINALS[number - 1] } else { ("", "") };
    let after_option: Vec<&String> = words.windows(2).filter(|w| w[0] == "option").map(|w| &w[1]).collect();
    words.iter().any(|w| w == &number.to_string())
        || (!ordinal.is_empty() && words.iter().any(|w| w == ordinal))
        || (!cardinal.is_empty() && after_option.iter().any(|w| *w == cardinal))
        || (number != 1 && !cardinal.is_empty() && words.iter().any(|w| w == cardinal))
}

/// Everything `match` needs from the service at the moment it is called.
pub struct Snapshot {
    pub bindings: Vec<Binding>,
    pub world: Vec<(String, String, String)>,
    pub presented: HashSet<String>,
}

/// The one local action the heard words call for, or None (a normal Luna turn).
pub fn match_heard(snapshot: &Snapshot, heard: &str) -> Option<Binding> {
    let bindings = &snapshot.bindings;
    let world = &snapshot.world;
    let words = split_words(heard);
    if words.is_empty() {
        return None;
    }
    let units = units(&words);
    let named = named_sessions(&words, world, false);
    let opening = opens_with_request(&words);
    let requests = words.iter().filter(|w| OPENERS.contains(&w.as_str())).count();
    let mut found: Vec<&Binding> = Vec::new();
    let heard_set: HashSet<&str> = words.iter().map(String::as_str).collect();

    let answers: Vec<&Binding> = bindings.iter().filter(|b| b.action == "answer").collect();
    let asking: HashSet<&str> = answers.iter().map(|b| b.session_id.as_str()).collect();
    for b in &answers {
        let named_other = named.iter().any(|n| n != &b.session_id);
        let named_excludes = !named.is_empty() && !named.contains(&b.session_id);
        let unnamed_ambiguous = named.is_empty() && asking.len() != 1;
        if named_other || named_excludes || unnamed_ambiguous {
            continue;
        }
        if option_matches(b, &words, &units, !opening) {
            found.push(b);
        }
    }

    let decisions: Vec<&Binding> = bindings.iter().filter(|b| b.action == "decide").collect();
    let pole = polarity(&words);
    let bare = words.iter().all(|w| FILLER.contains(&w.as_str()) || w == "s");
    if let Some(pole) = pole
        && !opening
        && !words.iter().any(|w| QUANTIFIERS.contains(&w.as_str()))
        && (!named.is_empty() || bare)
    {
        let approvals: HashSet<&str> = decisions
            .iter()
            .filter(|b| b.request_id.as_ref().is_some_and(|r| snapshot.presented.contains(r)))
            .map(|b| b.session_id.as_str())
            .collect();
        for b in &decisions {
            if !b.request_id.as_ref().is_some_and(|r| snapshot.presented.contains(r)) || b.allow != Some(pole == "yes")
            {
                continue;
            }
            let named_other = named.iter().any(|n| n != &b.session_id);
            let named_excludes = !named.is_empty() && !named.contains(&b.session_id);
            let unnamed_ambiguous = named.is_empty() && approvals.len() != 1;
            if named_other || named_excludes || unnamed_ambiguous {
                continue;
            }
            found.push(b);
        }
    }

    let strong = named_sessions(&words, world, true); // a relay needs the whole name heard
    if found.is_empty() && opening && requests <= 1 && named.len() == 1 && named.is_subset(&strong) {
        let target = named.iter().next().cloned().unwrap_or_default();
        let pending = answers.iter().chain(&decisions).any(|b| b.session_id == target);
        let asks = strip_lead(&words).first().map(String::as_str) == Some("ask");
        let polar = heard_set.iter().any(|w| AFFIRMATIVE.contains(w) || DENY_WORDS.contains(w));
        for b in bindings {
            if b.action == "relay" && b.session_id == target && !(pending && (!asks || polar)) {
                found.push(b);
            }
        }
    }
    if found.len() == 1 { Some(found.remove(0).clone()) } else { None }
}

/// Pending questions and approvals shown to the user, so a bare "yes" could act on them.
pub fn pending_count(menu: &Menu, presented: &HashSet<String>) -> usize {
    let ids: HashSet<&str> = menu
        .lines
        .iter()
        .filter_map(|l| l.binding.as_ref())
        .filter(|b| {
            (b.action == "answer" || b.action == "decide")
                && b.request_id.as_ref().is_some_and(|r| presented.contains(r))
        })
        .filter_map(|b| b.request_id.as_deref())
        .collect();
    ids.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_matcher_picks_only_a_single_clear_action() {
        assert!(opens_with_request(&split_words("ask the sidebar session to fix it")));
        assert!(!opens_with_request(&split_words("tell me about tests")));
        assert_eq!(polarity(&split_words("yes do it")), Some("yes"));
        assert_eq!(polarity(&split_words("don't do it")), Some("no"));
        assert_eq!(polarity(&split_words("yes and no")), None);
        assert_eq!(polarity(&split_words("don't")), Some("no"));
        let world = vec![("s1".into(), "sidebar-overflow".into(), "Fix the sidebar overflow bug".into())];
        let named = named_sessions(&split_words("the sidebar overflow session"), &world, false);
        assert_eq!(named.len(), 1);
        assert!(named_sessions(&split_words("sidebar"), &world, true).is_empty());
    }
}
