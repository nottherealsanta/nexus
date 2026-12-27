//! The `ask` tool's question/reply contract (`questions.py`): tool arguments and HTTP replies are validated
//! the same way.

use std::collections::HashSet;

use nx_base::compat::{py_repr, py_strip};
use nx_base::json::{PyOptions, py_dumps};
use serde_json::{Map, Value, json};

pub const MAX_QUESTIONS: usize = 5;
pub const MAX_OPTIONS: usize = 10;
pub const MAX_QUESTION_CHARS: usize = 2_000;
pub const MAX_OPTION_LABEL_CHARS: usize = 100;
pub const MAX_OPTION_PREVIEW_CHARS: usize = 1_000;
pub const MAX_ANSWER_CHARS: usize = 2_000;
pub const MAX_ID_CHARS: usize = 64;

/// A malformed question request or answer: a 400 or a tool error.
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionError(pub String);

impl std::fmt::Display for QuestionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for QuestionError {}

type Result<T> = std::result::Result<T, QuestionError>;

fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(QuestionError(message.into()))
}

/// One published `question.asked` request waiting for a reply. The runtime keeps the reply channel.
#[derive(Clone, Debug)]
pub struct PendingQuestion {
    pub id: String,
    pub session_id: String,
    pub call_id: Option<String>,
    pub questions: Vec<Value>,
    pub created: f64,
    pub closed: bool,
}

impl PendingQuestion {
    pub fn json(&self) -> Value {
        json!({"id": self.id, "session_id": self.session_id, "call_id": self.call_id,
               "questions": self.questions, "created": self.created})
    }
}

fn string<'a>(value: &'a Value, field: &str, limit: usize, blank: bool) -> Result<&'a str> {
    let Some(text) = value.as_str() else { return fail(format!("{field} must be a string")) };
    if text.contains('\0') {
        return fail(format!("{field} must not contain NUL characters"));
    }
    if !blank && py_strip(text).is_empty() {
        return fail(format!("{field} must be a non-empty string"));
    }
    if text.chars().count() > limit {
        return fail(format!("{field} is limited to {limit} characters"));
    }
    Ok(text)
}

fn identifier<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    let valid = |s: &&str| {
        s.len() <= MAX_ID_CHARS
            && s.starts_with(|c: char| c.is_ascii_alphanumeric())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
    };
    match value.as_str().filter(valid) {
        Some(s) => Ok(s),
        None => fail(format!(
            "{field} must be 1-{MAX_ID_CHARS} characters of letters, digits, '.', '_', ':' or '-', \
             starting with a letter or digit"
        )),
    }
}

/// The sorted, comma-joined keys of `map` outside `known`, if any.
fn unknown(map: &Map<String, Value>, known: &[&str]) -> Option<String> {
    let mut extra: Vec<&str> = map.keys().map(String::as_str).filter(|k| !known.contains(k)).collect();
    extra.sort_unstable();
    (!extra.is_empty()).then(|| extra.join(", "))
}

fn option(raw: &Value, question_id: &str, index: usize) -> Result<Value> {
    let at = format!("questions[{question_id}].options[{index}]");
    let Some(map) = raw.as_object() else { return fail(format!("{at} must be an object")) };
    if let Some(keys) = unknown(map, &["id", "label", "preview"]) {
        return fail(format!("{at} has unknown keys: {keys}"));
    }
    for key in ["id", "label"] {
        if !map.contains_key(key) {
            return fail(format!("{at}.{key} is required"));
        }
    }
    let preview = match &raw["preview"] {
        Value::Null => None,
        v => Some(string(v, &format!("{at}.preview"), MAX_OPTION_PREVIEW_CHARS, true)?),
    };
    let id = identifier(&raw["id"], &format!("{at}.id"))?;
    let label = string(&raw["label"], &format!("{at}.label"), MAX_OPTION_LABEL_CHARS, false)?;
    Ok(json!({"id": id, "label": label, "preview": preview.filter(|p| !p.is_empty())}))
}

/// Validate `ask` arguments and return the normalized questions.
pub fn normalize_request(args: &Value) -> Result<Vec<Value>> {
    let Some(map) = args.as_object() else { return fail("ask arguments must be an object") };
    if let Some(keys) = unknown(map, &["questions"]) {
        return fail(format!("ask arguments have unknown keys: {keys}"));
    }
    let Some(raw_questions) = args["questions"].as_array() else { return fail("questions must be a list") };
    if !(1..=MAX_QUESTIONS).contains(&raw_questions.len()) {
        return fail(format!("questions must contain 1-{MAX_QUESTIONS} items"));
    }
    let mut questions = Vec::new();
    let mut seen = HashSet::new();
    for (index, raw) in raw_questions.iter().enumerate() {
        let Some(map) = raw.as_object() else { return fail(format!("questions[{index}] must be an object")) };
        let missing: Vec<&str> = ["id", "question"].into_iter().filter(|k| !map.contains_key(*k)).collect();
        if !missing.is_empty() {
            return fail(format!("questions[{index}] is missing: {}", missing.join(", ")));
        }
        if let Some(keys) = unknown(map, &["id", "question", "options", "multiple", "allow_free_text"]) {
            return fail(format!("questions[{index}] has unknown keys: {keys}"));
        }
        let id = identifier(&raw["id"], &format!("questions[{index}].id"))?;
        if !seen.insert(id) {
            return fail(format!("duplicate question id {}", py_repr(id)));
        }
        let text = string(&raw["question"], &format!("questions[{id}].question"), MAX_QUESTION_CHARS, false)?;
        let raw_options = match &raw["options"] {
            Value::Null => &[][..],
            Value::Array(a) => a,
            _ => return fail(format!("questions[{id}].options must be a list")),
        };
        if raw_options.len() > MAX_OPTIONS {
            return fail(format!("questions[{id}].options is limited to {MAX_OPTIONS} items"));
        }
        let options: Vec<Value> =
            raw_options.iter().enumerate().map(|(i, o)| option(o, id, i)).collect::<Result<_>>()?;
        if options.iter().map(|o| o["id"].as_str()).collect::<HashSet<_>>().len() != options.len() {
            return fail(format!("questions[{id}] has duplicate option ids"));
        }
        let multiple = match map.get("multiple") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return fail(format!("questions[{id}].multiple must be a boolean")),
        };
        if multiple && options.is_empty() {
            return fail(format!("questions[{id}].multiple requires options"));
        }
        if map.get("allow_free_text").is_some_and(|v| !v.is_boolean()) {
            return fail(format!("questions[{id}].allow_free_text must be a boolean"));
        }
        // Every question has a custom answer field; the flag stays for older clients and is always true.
        questions.push(json!({"id": id, "question": text, "options": options, "multiple": multiple,
                              "allow_free_text": true}));
    }
    Ok(questions)
}

/// Validate a complete reply; return it in question order.
pub fn validate_answers(questions: &[Value], raw_answers: &Value) -> Result<Vec<Value>> {
    let Some(raw_answers) = raw_answers.as_array() else { return fail("answers must be a list") };
    let find = |id: &str| questions.iter().find(|q| q["id"] == id);
    let mut answers: Vec<(&str, Value)> = Vec::new();
    for (index, raw) in raw_answers.iter().enumerate() {
        let Some(map) = raw.as_object() else { return fail(format!("answers[{index}] must be an object")) };
        if let Some(keys) = unknown(map, &["question_id", "selected", "text"]) {
            return fail(format!("answers[{index}] has unknown keys: {keys}"));
        }
        let Some(id) = map.get("question_id") else {
            return fail(format!("answers[{index}].question_id is required"));
        };
        let Some(id) = id.as_str() else { return fail(format!("answers[{index}].question_id must be a string")) };
        let Some(question) = find(id) else { return fail(format!("unknown question id {}", py_repr(id))) };
        if answers.iter().any(|(seen, _)| *seen == id) {
            return fail(format!("duplicate answer for question {}", py_repr(id)));
        }
        let not_ids = || QuestionError(format!("answers[{id}].selected must be a list of option ids"));
        let selected: Vec<&str> = match map.get("selected") {
            None => Vec::new(),
            Some(Value::Array(a)) => a.iter().map(|v| v.as_str().ok_or_else(not_ids)).collect::<Result<_>>()?,
            Some(_) => return Err(not_ids()),
        };
        if selected.iter().collect::<HashSet<_>>().len() != selected.len() {
            return fail(format!("answers[{id}].selected contains duplicate option ids"));
        }
        let options = question["options"].as_array().map(Vec::as_slice).unwrap_or_default();
        let bad: Vec<&str> = selected.iter().copied().filter(|s| !options.iter().any(|o| o["id"] == *s)).collect();
        if !bad.is_empty() {
            return fail(format!("answers[{id}].selected has unknown option ids: {}", bad.join(", ")));
        }
        let text = match &raw["text"] {
            Value::Null => None,
            v => Some(string(v, &format!("answers[{id}].text"), MAX_ANSWER_CHARS, true)?)
                .filter(|t| !py_strip(t).is_empty()),
        };
        let quoted = py_repr(id);
        if options.is_empty() {
            if !selected.is_empty() {
                return fail(format!("question {quoted} has no options to select"));
            }
            if text.is_none() {
                return fail(format!("question {quoted} requires a free-text answer"));
            }
        } else if question["multiple"] == true {
            if selected.is_empty() && text.is_none() {
                return fail(format!("question {quoted} requires at least one selected option"));
            }
        } else {
            if selected.len() > 1 {
                return fail(format!("question {quoted} is single-select; choose at most one option"));
            }
            if selected.is_empty() && text.is_none() {
                return fail(format!("question {quoted} requires one selected option"));
            }
        }
        answers.push((id, json!({"question_id": id, "selected": selected, "text": text})));
    }
    let answer = |q: &Value| answers.iter().find(|(id, _)| q["id"] == *id).map(|(_, a)| a.clone());
    let missing: Vec<&str> =
        questions.iter().filter(|q| answer(q).is_none()).filter_map(|q| q["id"].as_str()).collect();
    if !missing.is_empty() {
        return fail(format!("missing answers for: {}", missing.join(", ")));
    }
    Ok(questions.iter().filter_map(answer).collect())
}

/// The model-visible result: one JSON object keyed by question id. `answers` come from `validate_answers`.
pub fn result_text(questions: &[Value], answers: &[Value]) -> String {
    let mut body = Map::new();
    for answer in answers {
        let id = answer["question_id"].as_str().unwrap_or_default();
        let options = questions.iter().find(|q| q["id"] == id).and_then(|q| q["options"].as_array());
        let label = |item: &Value| {
            options.and_then(|o| o.iter().find(|o| o["id"] == *item)).map_or(Value::Null, |o| o["label"].clone())
        };
        let labels: Vec<Value> = answer["selected"].as_array().into_iter().flatten().map(label).collect();
        body.insert(id.into(), json!({"selected": answer["selected"], "labels": labels, "text": answer["text"]}));
    }
    format!("The user answered the questions:\n{}", py_dumps(&body.into(), &PyOptions::default().indented(2)))
}

/// The `question.replied` data.
pub fn replied_event(question: &PendingQuestion, outcome: &str, answers: Vec<Value>, reason: Option<&str>) -> Value {
    let mut data = json!({"id": question.id, "session_id": question.session_id, "call_id": question.call_id,
                          "outcome": outcome});
    if outcome == "answered" {
        data["answers"] = answers.into();
    } else {
        data["answers"] = json!([]);
        data["reason"] = reason.filter(|r| !r.is_empty()).unwrap_or("cancelled").into();
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_python() {
        let data: Value = serde_json::from_str(include_str!("../tests/fixtures/codec.json")).unwrap();
        for case in data["questions"].as_array().unwrap() {
            let outcome = normalize_request(&case["args"])
                .and_then(|q| validate_answers(&q, &case["answers"]).map(|a| result_text(&q, &a)));
            let got = match outcome {
                Ok(text) => text,
                Err(e) => format!("error: {e}"),
            };
            assert_eq!(got, case["result"].as_str().unwrap(), "{case}");
        }
    }
}
