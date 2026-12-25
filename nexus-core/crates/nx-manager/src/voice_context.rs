//! Transcript rendering for the voice handoff to the Manager.
//!
//! Every new voice call starts a fresh conversation; no call history is persisted or resumed between calls.

use nx_base::compat::py_strip;

pub const TRANSCRIPT_MAX_CHARS: usize = 4000;

pub enum Line<'a> {
    Said { role: &'a str, text: &'a str },
    Text(&'a str),
}

/// A capped `<voice_transcript>` block, saying when it was clipped.
pub fn transcript_block(lines: &[Line<'_>]) -> String {
    let rendered: Vec<String> = lines
        .iter()
        .map(|line| match line {
            Line::Said { role, text } => {
                let label = if *role == "user" { "User" } else { "Assistant" };
                format!("{label}: {}", py_strip(text))
            }
            Line::Text(text) => py_strip(text).to_owned(),
        })
        .filter(|part| !py_strip(part).is_empty())
        .collect();
    let body = rendered.join("\n");
    if body.is_empty() {
        return String::new();
    }
    let count = body.chars().count();
    let (body, note) = if count > TRANSCRIPT_MAX_CHARS {
        let tail: String = body.chars().skip(count - TRANSCRIPT_MAX_CHARS).collect();
        (tail, "\n[transcript clipped to the last 4000 characters]")
    } else {
        (body, "")
    };
    format!("<voice_transcript>\n{body}{note}\n</voice_transcript>")
}
