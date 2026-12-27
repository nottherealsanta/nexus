//! `yaml.safe_load` for agent frontmatter: YAML events resolved with PyYAML's YAML 1.1 rules.

use std::collections::HashMap;

use serde_json::{Map, Number, Value};
use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;

const MAX_NODES: usize = 100_000;

struct Loader<'a> {
    parser: Parser<std::str::Chars<'a>>,
    anchors: HashMap<usize, Value>,
    nodes: usize,
}

fn digits(text: &str, radix: u32) -> Option<i64> {
    let clean: String = text.chars().filter(|c| *c != '_').collect();
    i64::from_str_radix(&clean, radix).ok()
}

/// A plain scalar's implicit type.
fn resolve(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Value::Null,
        "yes" | "Yes" | "YES" | "true" | "True" | "TRUE" | "on" | "On" | "ON" => return true.into(),
        "no" | "No" | "NO" | "false" | "False" | "FALSE" | "off" | "Off" | "OFF" => return false.into(),
        _ => {}
    }
    let (sign, body) = match text.as_bytes().first() {
        Some(b'-') => (-1, &text[1..]),
        Some(b'+') => (1, &text[1..]),
        _ => (1, text),
    };
    if body.starts_with(|c: char| c.is_ascii_digit()) {
        let int = if let Some(rest) = body.strip_prefix("0b") {
            digits(rest, 2)
        } else if let Some(rest) = body.strip_prefix("0x") {
            digits(rest, 16)
        } else if body.len() > 1 && body.starts_with('0') {
            digits(&body[1..], 8)
        } else if body.contains(':') {
            body.split(':').try_fold(0i64, |total, part| total.checked_mul(60)?.checked_add(digits(part, 10)?))
        } else {
            digits(body, 10)
        };
        if let Some(int) = int {
            return (sign * int).into();
        }
    }
    let mantissa = body.split(['e', 'E']).next().unwrap_or("");
    if mantissa.contains('.')
        && mantissa.chars().any(|c| c.is_ascii_digit())
        && let Ok(float) = text.replace('_', "").parse::<f64>()
        && let Some(number) = Number::from_f64(float)
    {
        return number.into();
    }
    text.into()
}

impl Loader<'_> {
    fn next(&mut self) -> Result<Event, String> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err("frontmatter is too large".into());
        }
        self.parser.next_token().map(|(event, _)| event).map_err(|e| e.info().to_string())
    }

    fn node(&mut self, event: Event, depth: usize) -> Result<Value, String> {
        if depth > 64 {
            return Err("frontmatter is nested too deeply".into());
        }
        let (value, anchor) = match event {
            Event::Alias(id) => return self.anchors.get(&id).cloned().ok_or_else(|| "found undefined alias".into()),
            Event::Scalar(text, style, anchor, tag) => (scalar(text, style, tag)?, anchor),
            Event::SequenceStart(anchor, tag) => {
                check_tag(tag.as_ref(), "seq")?;
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        Event::SequenceEnd => break,
                        event => items.push(self.node(event, depth + 1)?),
                    }
                }
                (Value::Array(items), anchor)
            }
            Event::MappingStart(anchor, tag) => {
                check_tag(tag.as_ref(), "map")?;
                let mut map = Map::new();
                let mut merged = Map::new();
                loop {
                    let key = match self.next()? {
                        Event::MappingEnd => break,
                        event => self.node(event, depth + 1)?,
                    };
                    let event = self.next()?;
                    let value = self.node(event, depth + 1)?;
                    match key {
                        Value::String(key) if key == "<<" => {
                            let sources = match value {
                                Value::Array(items) => items,
                                other => vec![other],
                            };
                            for source in sources {
                                let Value::Object(source) = source else {
                                    return Err("expected a mapping for merging".into());
                                };
                                for (k, v) in source {
                                    merged.entry(k).or_insert(v);
                                }
                            }
                        }
                        Value::String(key) => {
                            map.insert(key, value);
                        }
                        Value::Array(_) | Value::Object(_) => return Err("found unhashable key".into()),
                        _ => return Err("frontmatter keys must be strings".into()),
                    }
                }
                for (k, v) in map {
                    merged.insert(k, v);
                }
                (Value::Object(merged), anchor)
            }
            _ => return Err("unexpected YAML event".into()),
        };
        if anchor > 0 {
            self.anchors.insert(anchor, value.clone());
        }
        Ok(value)
    }
}

fn check_tag(tag: Option<&Tag>, expected: &str) -> Result<(), String> {
    match tag {
        Some(tag) if tag.suffix != expected => {
            Err(format!("could not determine a constructor for the tag '{}{}'", tag.handle, tag.suffix))
        }
        _ => Ok(()),
    }
}

fn scalar(text: String, style: TScalarStyle, tag: Option<Tag>) -> Result<Value, String> {
    if let Some(tag) = tag {
        return match tag.suffix.as_str() {
            "str" => Ok(text.into()),
            "int" | "float" | "bool" | "null" => Ok(resolve(&text)),
            _ => Err(format!("could not determine a constructor for the tag '{}{}'", tag.handle, tag.suffix)),
        };
    }
    Ok(if style == TScalarStyle::Plain { resolve(&text) } else { text.into() })
}

pub(crate) fn safe_load(text: &str) -> Result<Value, String> {
    let mut loader = Loader { parser: Parser::new_from_str(text), anchors: HashMap::new(), nodes: 0 };
    loader.next()?; // stream start
    if loader.next()? == Event::StreamEnd {
        return Ok(Value::Null);
    }
    let event = loader.next()?;
    let value = loader.node(event, 0)?;
    loader.next()?; // document end
    if loader.next()? != Event::StreamEnd {
        return Err("expected a single document in the stream".into());
    }
    Ok(value)
}
