//! First-party Claude thinking compatibility, separate from request serialization
//! (`llmhub/anthropic_policy.py`).

use std::sync::LazyLock;

use regex::Regex;

#[derive(Clone, Debug, PartialEq)]
pub struct ThinkingPolicy {
    pub mode: &'static str,
    pub efforts: &'static [&'static str],
    pub display: bool,
    pub off: &'static str,
    pub prefix_binding: bool,
}

const BASIC: &[&str] = &["low", "medium", "high"];
const WIDE: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const MAX: &[&str] = &["low", "medium", "high", "max"];
const BUDGET: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

fn policy(mode: &'static str, efforts: &'static [&'static str]) -> ThinkingPolicy {
    ThinkingPolicy { mode, efforts, display: false, off: "disabled", prefix_binding: false }
}

static NEW_NAMES: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^claude-(haiku|sonnet|opus|fable|mythos)-([0-9]+)").ok());
static MINOR: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[.-]([0-9]{1,2})(-|$)").ok());
static OLD_NAMES: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^claude-([0-9]+)(?:[.-]([0-9]{1,2}))?-(haiku|sonnet|opus)(?:-|$)").ok());
static DATE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[0-9]{8}(?:-|$)").ok());

/// `(family, (major, minor))` of a Claude model id.
pub fn model_version(model: &str) -> Option<(&str, (u64, u64))> {
    let new = NEW_NAMES.as_ref()?.captures(model).and_then(|found| {
        let mut end = found.get(0)?.end();
        // The optional minor version, then `-` or the end.
        let mut minor = None;
        if let Some(part) = MINOR.as_ref()?.captures(&model[end..]) {
            let digits = part.get(1)?;
            minor = Some(digits.as_str());
            end += digits.end();
        }
        let rest = &model[end..];
        if !rest.is_empty() && !rest.starts_with('-') {
            return None;
        }
        Some((found.get(1)?.as_str(), found.get(2)?.as_str(), minor, rest.strip_prefix('-').unwrap_or("")))
    });
    let (family, mut major, mut minor) = match new {
        Some((family, major, minor, suffix)) => {
            let digit = suffix.starts_with(|c: char| c.is_ascii_digit());
            if minor.is_none() && digit && !DATE.as_ref()?.is_match(suffix) {
                return None;
            }
            (family, major, minor)
        }
        None => {
            let found = OLD_NAMES.as_ref()?.captures(model)?;
            (found.get(3)?.as_str(), found.get(1)?.as_str(), found.get(2).map(|m| m.as_str()))
        }
    };
    if minor.is_none() && major.len() == 2 {
        (major, minor) = (&major[..1], Some(&major[1..]));
    }
    Some((family, (major.parse().ok()?, minor.unwrap_or("0").parse().ok()?)))
}

pub fn thinking_policy(model: &str) -> ThinkingPolicy {
    let none = policy("none", &[]);
    let Some((family, version)) = model_version(model) else { return none };
    let adaptive = |efforts, display, off, prefix_binding| ThinkingPolicy {
        mode: "adaptive",
        efforts,
        display,
        off,
        prefix_binding,
    };
    if matches!(family, "fable" | "mythos") && ((5, 0)..(6, 0)).contains(&version) {
        return adaptive(WIDE, true, "low", version >= (5, 1));
    }
    if family == "haiku" {
        if ((5, 5)..(6, 0)).contains(&version) {
            return adaptive(WIDE, true, "disabled", true);
        }
        if ((4, 5)..(5, 5)).contains(&version) {
            return policy("budget", BUDGET);
        }
        return none;
    }
    if ((5, 5)..(6, 0)).contains(&version) {
        return adaptive(WIDE, true, if family == "sonnet" { "between_tools" } else { "low" }, true);
    }
    if ((4, 6)..(5, 5)).contains(&version) {
        let efforts = if version >= (4, 7) {
            WIDE
        } else if family == "opus" {
            MAX
        } else {
            BASIC
        };
        return adaptive(efforts, family == "opus" && version >= (4, 7), "low", false);
    }
    if family == "opus" && version == (4, 5) {
        return policy("budget-effort", MAX);
    }
    let oldest = if family == "sonnet" { (3, 7) } else { (4, 0) };
    if (oldest..(4, 6)).contains(&version) {
        return policy("budget", BUDGET);
    }
    none
}

pub fn image_limit(model: &str) -> usize {
    if model_version(model).is_some_and(|(_, v)| v >= (4, 6)) { 600 } else { 100 }
}
