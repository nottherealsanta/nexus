//! Server-sent events (`llmhub/sse.py`), with the line splitting of httpx's `aiter_lines`.
//!
//! Yields `(event_name, data_text)` per dispatched event. Bounded: a single event larger than
//! `MAX_EVENT_CHARS` is an error.

use std::collections::VecDeque;

pub const MAX_EVENT_CHARS: usize = 8_000_000;
pub const TOO_LARGE: &str = "server-sent event exceeds size limit";

/// Incremental `str.splitlines()`, as httpx's `LineDecoder`.
#[derive(Default)]
pub struct LineDecoder {
    buffer: String,
    trailing_cr: bool,
    /// Bytes of a UTF-8 character split between chunks.
    partial: Vec<u8>,
}

fn is_newline(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

impl LineDecoder {
    pub fn feed(&mut self, bytes: &[u8], out: &mut VecDeque<String>) {
        self.partial.extend_from_slice(bytes);
        let data = std::mem::take(&mut self.partial);
        let mut text = String::new();
        let mut rest = data.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    text.push_str(valid);
                    break;
                }
                Err(error) => {
                    let (valid, tail) = rest.split_at(error.valid_up_to());
                    text.push_str(&String::from_utf8_lossy(valid));
                    match error.error_len() {
                        Some(len) => {
                            text.push('\u{fffd}');
                            rest = &tail[len..];
                        }
                        None => {
                            self.partial = tail.to_vec();
                            break;
                        }
                    }
                }
            }
        }
        self.text(text, out);
    }

    fn text(&mut self, mut text: String, out: &mut VecDeque<String>) {
        if text.is_empty() {
            return;
        }
        if self.trailing_cr {
            text.insert(0, '\r');
            self.trailing_cr = false;
        }
        if text.ends_with('\r') {
            self.trailing_cr = true;
            text.pop();
        }
        let mut chars = text.char_indices().peekable();
        let mut start = 0;
        while let Some((at, c)) = chars.next() {
            if !is_newline(c) {
                continue;
            }
            let mut end = at + c.len_utf8();
            if c == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
                chars.next();
                end += 1;
            }
            self.buffer.push_str(&text[start..at]);
            out.push_back(std::mem::take(&mut self.buffer));
            start = end;
        }
        self.buffer.push_str(&text[start..]);
    }

    pub fn finish(&mut self, out: &mut VecDeque<String>) {
        if !std::mem::take(&mut self.partial).is_empty() {
            self.text("\u{fffd}".into(), out);
        }
        if !self.buffer.is_empty() || self.trailing_cr {
            self.trailing_cr = false;
            out.push_back(std::mem::take(&mut self.buffer));
        }
    }
}

#[derive(Default)]
pub struct SseParser {
    name: String,
    data: Vec<String>,
    size: usize,
}

impl SseParser {
    pub fn line(&mut self, line: &str) -> Result<Option<(String, String)>, &'static str> {
        if line.is_empty() {
            let event = self.finish();
            *self = Self::default();
            return Ok(event);
        }
        if line.starts_with(':') {
            return Ok(None);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        if field == "event" {
            self.name = value.into();
        } else if field == "data" {
            self.size += value.chars().count();
            if self.size > MAX_EVENT_CHARS {
                return Err(TOO_LARGE);
            }
            self.data.push(value.into());
        }
        Ok(None)
    }

    pub fn finish(&mut self) -> Option<(String, String)> {
        if self.data.is_empty() {
            return None;
        }
        let name = if self.name.is_empty() { "message".into() } else { std::mem::take(&mut self.name) };
        Some((name, std::mem::take(&mut self.data).join("\n")))
    }
}

/// A whole byte stream, chunk by chunk (tests).
pub fn parse_chunks<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Result<Vec<(String, String)>, &'static str> {
    let (mut lines, mut parser, mut queue) = (LineDecoder::default(), SseParser::default(), VecDeque::new());
    let mut out = Vec::new();
    for chunk in chunks {
        lines.feed(chunk, &mut queue);
        while let Some(line) = queue.pop_front() {
            out.extend(parser.line(&line)?);
        }
    }
    lines.finish(&mut queue);
    while let Some(line) = queue.pop_front() {
        out.extend(parser.line(&line)?);
    }
    out.extend(parser.finish());
    Ok(out)
}
