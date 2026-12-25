//! Keyword search over the tools of connected MCP servers.
//!
//! The model finds tools with `mcp_search` and calls them with `mcp_call`, so full schemas stay out of
//! every request until one is wanted. Ranking weighs the tool name, its argument names and its
//! description by how rare each word is.

use std::collections::{BTreeMap, HashMap, HashSet};

use nx_base::compat::py_strip;
use serde_json::Value;

pub const MAX_RESULTS: usize = 10;

pub fn tokens(text: &str) -> HashSet<String> {
    let mut spaced = String::new();
    let mut previous = ' ';
    for c in text.chars() {
        if c.is_ascii_uppercase() && (previous.is_ascii_lowercase() || previous.is_ascii_digit()) {
            spaced.push(' ');
        }
        spaced.push(c);
        previous = c;
    }
    spaced
        .to_lowercase()
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub server: String,
    /// The tool as `tools/list` returned it.
    pub tool: Value,
}

impl Entry {
    pub fn tool_name(&self) -> &str {
        self.tool["name"].as_str().unwrap_or("")
    }

    pub fn name(&self) -> String {
        format!("{}/{}", self.server, self.tool_name())
    }
}

#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    pub matches: Vec<Entry>,
    pub total: usize,
    pub errors: Vec<String>,
}

pub struct Index {
    entries: Vec<Entry>,
    fields: Vec<[HashSet<String>; 3]>,
    idf: HashMap<String, f64>,
}

/// Matching characters of `difflib.SequenceMatcher`: the longest block, then both sides of it.
fn matching(a: &[char], b: &[char]) -> usize {
    let (mut best, mut at_a, mut at_b) = (0, 0, 0);
    let mut previous = vec![0usize; b.len() + 1];
    for (i, x) in a.iter().enumerate() {
        let mut row = vec![0usize; b.len() + 1];
        for (j, y) in b.iter().enumerate() {
            if x == y {
                row[j + 1] = previous[j] + 1;
                if row[j + 1] > best {
                    (best, at_a, at_b) = (row[j + 1], i + 1 - row[j + 1], j + 1 - row[j + 1]);
                }
            }
        }
        previous = row;
    }
    if best == 0 {
        return 0;
    }
    best + matching(&a[..at_a], &b[..at_b]) + matching(&a[at_a + best..], &b[at_b + best..])
}

/// `difflib.get_close_matches(word, options, n=3)`.
fn close_matches(word: &str, options: &[String]) -> Vec<String> {
    let word: Vec<char> = word.chars().take(200).collect();
    let mut scored: Vec<(f64, &String)> = options
        .iter()
        .filter_map(|option| {
            let chars: Vec<char> = option.chars().take(200).collect();
            let total = chars.len() + word.len();
            let ratio = if total == 0 { 1.0 } else { 2.0 * matching(&chars, &word) as f64 / total as f64 };
            (ratio >= 0.6).then_some((ratio, option))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(a.1)));
    scored.into_iter().take(3).map(|(_, o)| o.clone()).collect()
}

impl Index {
    pub fn new(tools: &BTreeMap<String, Vec<Value>>) -> Self {
        let mut entries = Vec::new();
        for (server, tools) in tools {
            let mut tools: Vec<Entry> =
                tools.iter().map(|tool| Entry { server: server.clone(), tool: tool.clone() }).collect();
            tools.sort_by(|a, b| a.tool_name().cmp(b.tool_name()));
            entries.extend(tools);
        }
        let fields: Vec<[HashSet<String>; 3]> = entries
            .iter()
            .map(|e| {
                let properties: Vec<&str> = e.tool["inputSchema"]["properties"]
                    .as_object()
                    .map(|p| p.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                [
                    tokens(e.tool_name()),
                    tokens(&properties.join(" ")),
                    tokens(e.tool["description"].as_str().unwrap_or("")),
                ]
            })
            .collect();
        let mut counts: HashMap<&String, usize> = HashMap::new();
        for field in &fields {
            for word in field.iter().flatten().collect::<HashSet<_>>() {
                *counts.entry(word).or_default() += 1;
            }
        }
        let idf = counts
            .into_iter()
            .map(|(word, n)| (word.clone(), 1.0 + ((1 + entries.len()) as f64 / (1 + n) as f64).ln()))
            .collect();
        Self { entries, fields, idf }
    }

    pub fn search(&self, query: &str, server: Option<&str>, limit: i64) -> SearchResult {
        let pool: Vec<(&Entry, &[HashSet<String>; 3])> = self
            .entries
            .iter()
            .zip(&self.fields)
            .filter(|(e, _)| server.is_none_or(|s| s == e.server))
            .collect();
        let total = pool.len();
        if let Some(wanted) = query.strip_prefix("select:") {
            let mut errors = Vec::new();
            let mut found: Vec<Entry> = Vec::new();
            for wanted in wanted.split(',').map(py_strip).take(100) {
                let hits: Vec<&Entry> = pool
                    .iter()
                    .map(|(e, _)| *e)
                    .filter(|e| wanted == e.name() || wanted == e.tool_name())
                    .collect();
                for hit in &hits {
                    if !found.contains(hit) {
                        found.push((*hit).clone());
                    }
                }
                if hits.is_empty() {
                    let options: Vec<String> = pool
                        .iter()
                        .map(|(e, _)| if wanted.contains('/') { e.name() } else { e.tool_name().to_string() })
                        .collect();
                    let close = close_matches(wanted, &options);
                    let hint =
                        if close.is_empty() { String::new() } else { format!(" (closest: {})", close.join(", ")) };
                    errors.push(format!("not found: {wanted}{hint}"));
                }
            }
            return SearchResult { matches: found, total, errors };
        }
        let words = tokens(query);
        let folded = query.to_lowercase();
        let mut ranked: Vec<(f64, String, &Entry)> = Vec::new();
        for (entry, fields) in pool {
            let exact = folded == entry.name().to_lowercase() || folded == entry.tool_name().to_lowercase();
            let mut score = if exact { 10_000.0 } else { 0.0 };
            for word in &words {
                let weight: u32 =
                    fields.iter().zip([12, 5, 1]).filter(|(f, _)| f.contains(word)).map(|(_, w)| w).sum();
                score += self.idf.get(word).copied().unwrap_or(1.0) * f64::from(weight);
                score += if fields[0].iter().any(|p| p.starts_with(word.as_str())) { 0.5 } else { 0.0 };
            }
            if score > 0.0 {
                ranked.push((score, entry.name(), entry));
            }
        }
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let limit = limit.clamp(1, MAX_RESULTS as i64) as usize;
        SearchResult { matches: ranked.into_iter().take(limit).map(|r| r.2.clone()).collect(), total, errors: vec![] }
    }
}
