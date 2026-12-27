//! Bounded, offline conversion of untrusted HTML into Markdown. It only converts already-fetched text.

use std::sync::LazyLock;

use regex::Regex;
use reqwest::Url;

use crate::py;

const MAX_INPUT_CHARS: usize = 2_000_000;
const MAX_NODES: usize = 20_000;
const MAX_DEPTH: usize = 80;
const MAX_OUTPUT_CHARS: usize = 250_000;
const TRUNCATION_MARKER: &str = "\n\n[Content truncated]";

fn is_void(tag: &str) -> bool {
    "area base br col embed hr img input link meta param source track wbr".split(' ').any(|t| t == tag)
}
fn is_dropped(tag: &str) -> bool {
    "script style noscript iframe form nav header footer aside svg canvas template".split(' ').any(|t| t == tag)
}
fn is_block(tag: &str) -> bool {
    "address article blockquote dd div dl dt figcaption figure h1 h2 h3 h4 h5 h6 hr li main ol p pre section table ul"
        .split(' ')
        .any(|t| t == tag)
}

enum Child {
    Text(String),
    Node(usize),
}

struct Node {
    tag: String,
    href: Option<String>,
    start: Option<String>,
    children: Vec<Child>,
}

struct Parser {
    nodes: Vec<Node>,
    stack: Vec<usize>,
    count: usize,
    truncated: bool,
    drop: Vec<String>,
    skip: Vec<String>,
    title_depth: usize,
    title: String,
    title_chars: usize,
}

/// Remove NUL and control characters while keeping normal Unicode text.
fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|&c| matches!(c, '\t' | '\n' | '\r') || (u32::from(c) >= 32 && !(0x7f..=0x9f).contains(&u32::from(c))))
        .collect()
}

fn regex(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

fn collapse(text: &str) -> String {
    static WS: LazyLock<Option<Regex>> = LazyLock::new(|| regex(r"[\s\x1c-\x1f]+"));
    WS.as_ref().map_or_else(|| text.to_owned(), |ws| ws.replace_all(text, " ").into_owned())
}

fn trim(text: &str) -> &str {
    nx_base::compat::py_strip(text)
}

fn is_hidden(attrs: &[(String, String)]) -> bool {
    static STYLE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        regex(r"(?:^|;)(?:display:none|visibility:hidden|visibility:collapse|opacity:0(?:\.0+)?)(?:!important)?(?:;|$)")
    });
    static CHROME: LazyLock<Option<Regex>> = LazyLock::new(|| {
        regex(
            r"(?i)(?:^|[-_\s])(nav|navigation|navbar|breadcrumb|breadcrumbs|cookie|cookie-banner|header|footer|sidebar|hidden)(?:$|[-_\s])",
        )
    });
    let get = |key: &str| attrs.iter().find(|a| a.0 == key).map(|a| a.1.as_str());
    let lower = |key: &str| trim(get(key).unwrap_or("")).to_lowercase();
    if get("hidden").is_some() || lower("aria-hidden") == "true" {
        return true;
    }
    let style: String = get("style").unwrap_or("").to_lowercase().split_whitespace().collect();
    if STYLE.as_ref().is_some_and(|r| r.is_match(&style)) {
        return true;
    }
    if matches!(lower("role").as_str(), "banner" | "navigation" | "contentinfo" | "complementary") {
        return true;
    }
    let identifiers = format!("{} {}", get("id").unwrap_or(""), get("class").unwrap_or(""));
    CHROME.as_ref().is_some_and(|r| r.is_match(&identifiers))
}

impl Parser {
    fn add(&mut self, child: Child) -> bool {
        if self.count >= MAX_NODES {
            self.truncated = true;
            return false;
        }
        self.count += 1;
        let top = self.stack.last().copied().unwrap_or(0);
        self.nodes[top].children.push(child);
        true
    }

    fn start(&mut self, tag: &str, raw: &[(String, String)]) {
        // Event handlers and all unrelated attributes are ignored.
        let mut attrs: Vec<(String, String)> = Vec::new();
        for (key, value) in raw {
            if "href role hidden aria-hidden style id class start".split(' ').any(|k| k == key)
                && !attrs.iter().any(|a| a.0 == *key)
            {
                attrs.push((key.clone(), py::head(&clean(value), 2000).to_owned()));
            }
        }
        let open = !is_void(tag);
        if self.title_depth > 0 {
            self.title_depth += usize::from(open);
            return;
        }
        for stack in [&mut self.drop, &mut self.skip] {
            if !stack.is_empty() {
                if open {
                    stack.push(tag.to_owned());
                }
                return;
            }
        }
        if tag == "title" {
            self.title_depth = 1;
            return;
        }
        if is_dropped(tag) || is_hidden(&attrs) {
            if open {
                self.drop.push(tag.to_owned());
            }
            return;
        }
        if matches!(tag, "html" | "head" | "body" | "meta" | "link" | "base") {
            return;
        }
        if self.stack.len() >= MAX_DEPTH {
            self.truncated = true;
            if open {
                self.skip.push(tag.to_owned());
            }
            return;
        }
        let take = |key: &str| attrs.iter().find(|a| a.0 == key).map(|a| a.1.clone());
        let id = self.nodes.len();
        let node = Node { tag: tag.to_owned(), href: take("href"), start: take("start"), children: Vec::new() };
        if !self.add(Child::Node(id)) {
            return;
        }
        self.nodes.push(node);
        if open {
            self.stack.push(id);
        }
    }

    fn end(&mut self, tag: &str) {
        if self.title_depth > 0 {
            self.title_depth -= 1;
            return;
        }
        for stack in [&mut self.drop, &mut self.skip] {
            if !stack.is_empty() {
                if let Some(at) = stack.iter().position(|t| t == tag) {
                    stack.truncate(at);
                }
                return;
            }
        }
        if matches!(tag, "html" | "head" | "body") {
            return;
        }
        if let Some(at) = (1..self.stack.len()).rev().find(|&i| self.nodes[self.stack[i]].tag == tag) {
            self.stack.truncate(at);
        }
    }

    fn data(&mut self, data: &str) {
        let data = clean(data);
        if data.is_empty() {
            return;
        }
        if self.title_depth > 0 {
            let part = py::head(&data, 4000usize.saturating_sub(self.title_chars));
            self.title.push_str(part);
            self.title_chars += py::len(part);
            return;
        }
        if !self.drop.is_empty() || !self.skip.is_empty() {
            return;
        }
        if self.count >= MAX_NODES {
            self.truncated = true;
            return;
        }
        // Coalesce parser chunks to keep both node count and tree size bounded.
        let top = self.stack.last().copied().unwrap_or(0);
        if let Some(Child::Text(last)) = self.nodes[top].children.last_mut() {
            last.push_str(&data);
        } else {
            self.add(Child::Text(data));
        }
    }

    /// The part of `html.parser` this needs: tags, attributes, comments, declarations and script/style text.
    fn feed(&mut self, html: &str) {
        let unescape = |s: &str| htmlize::unescape(s).into_owned();
        let mut text_start = 0;
        let mut at = 0;
        while let Some(found) = html[at..].find('<') {
            let open = at + found;
            let rest = &html[open..];
            let next = rest[1..].chars().next();
            let markup = next.is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'));
            if !markup {
                at = open + 1;
                continue;
            }
            self.data(&unescape(&html[text_start..open]));
            let end_after = |from: usize, marker: &str| {
                rest.get(from..).and_then(|r| r.find(marker)).map(|i| from + i + marker.len())
            };
            let consumed = if rest.starts_with("<!--") {
                end_after(4, "-->")
            } else if next == Some('!') || next == Some('?') {
                end_after(2, ">")
            } else if next == Some('/') {
                let close = end_after(2, ">");
                if let Some(close) = close {
                    let name: String = rest[2..close - 1]
                        .chars()
                        .take_while(|c| !c.is_whitespace() && *c != '/')
                        .collect::<String>()
                        .to_lowercase();
                    if name.starts_with(|c: char| c.is_ascii_alphabetic()) {
                        self.end(&name);
                    }
                }
                close
            } else {
                parse_tag(rest).map(|tag| {
                    let attrs: Vec<(String, String)> = tag.attrs.into_iter().map(|(k, v)| (k, unescape(&v))).collect();
                    self.start(&tag.name, &attrs);
                    if tag.closed {
                        if !is_void(&tag.name) {
                            self.end(&tag.name);
                        }
                        return tag.length;
                    }
                    if matches!(tag.name.as_str(), "script" | "style") {
                        let body = &rest[tag.length..];
                        let stop = body.to_ascii_lowercase().find(&format!("</{}", tag.name)).unwrap_or(body.len());
                        self.data(&body[..stop]);
                        return tag.length + stop;
                    }
                    tag.length
                })
            };
            // An unterminated construct at the end of the input is dropped.
            let consumed = consumed.unwrap_or(rest.len());
            at = open + consumed.max(1);
            text_start = at;
        }
        self.data(&unescape(&html[text_start..]));
    }
}

struct Tag {
    name: String,
    attrs: Vec<(String, String)>,
    closed: bool,
    length: usize,
}

fn parse_tag(text: &str) -> Option<Tag> {
    let bytes = text.as_bytes();
    let space = |b: u8| b.is_ascii_whitespace();
    let scan = |mut i: usize, stop: &dyn Fn(u8) -> bool| {
        while i < bytes.len() && !stop(bytes[i]) {
            i += 1;
        }
        i
    };
    let mut i = scan(1, &|b| space(b) || b == b'/' || b == b'>');
    let name = text[1..i].to_lowercase();
    let mut attrs = Vec::new();
    let mut closed = false;
    loop {
        while i < bytes.len() && (space(bytes[i]) || bytes[i] == b'/') {
            closed = bytes[i] == b'/';
            i += 1;
        }
        match bytes.get(i) {
            None => return None,
            Some(b'>') => return Some(Tag { name, attrs, closed, length: i + 1 }),
            Some(_) => {}
        }
        closed = false;
        let end = scan(i + 1, &|b| space(b) || matches!(b, b'/' | b'>' | b'='));
        let key = text[i..end].to_lowercase();
        i = scan(end, &|b| !space(b));
        let mut value = "";
        if bytes.get(i) == Some(&b'=') {
            i = scan(i + 1, &|b| !space(b));
            if let Some(&quote @ (b'"' | b'\'')) = bytes.get(i) {
                let close = scan(i + 1, &|b| b == quote);
                if close == bytes.len() {
                    return None;
                }
                value = &text[i + 1..close];
                i = close + 1;
            } else {
                let close = scan(i, &|b| space(b) || b == b'>');
                value = &text[i..close];
                i = close;
            }
        }
        attrs.push((key, value.to_owned()));
    }
}

struct Writer<'a> {
    nodes: &'a [Node],
    base: Option<Url>,
}

impl Writer<'_> {
    fn safe_href(&self, href: &str) -> Option<String> {
        let href = clean(href);
        let href = trim(&href);
        if href.is_empty() || href.chars().any(|c| u32::from(c) < 32) {
            return None;
        }
        let resolved = self.base.as_ref()?.join(href).ok()?;
        if !matches!(resolved.scheme(), "http" | "https") || resolved.host_str().is_none() {
            return None;
        }
        // Quote spaces and Markdown delimiters without changing URL semantics.
        Some(
            resolved
                .as_str()
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b":/?#@!$&'*,;=%+~.-_".contains(&b) {
                        char::from(b).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect(),
        )
    }

    fn inline(&self, children: &[Child]) -> String {
        children.iter().map(|child| self.inline_one(child)).collect()
    }

    fn inline_one(&self, child: &Child) -> String {
        let node = match child {
            Child::Text(text) => return collapse(text),
            Child::Node(id) => &self.nodes[*id],
        };
        let content =
            if node.tag == "img" || is_dropped(&node.tag) { String::new() } else { self.inline(&node.children) };
        let wrapped = |mark: &str| {
            if trim(&content).is_empty() { content.clone() } else { format!("{mark}{}{mark}", trim(&content)) }
        };
        match node.tag.as_str() {
            "strong" | "b" => wrapped("**"),
            "em" | "i" => wrapped("*"),
            "del" => wrapped("~~"),
            "code" if !content.is_empty() => {
                let fence = "`".repeat(backticks(&content) + 1).to_string();
                let fence = if fence.is_empty() { "`".into() } else { fence };
                let pad = if content.starts_with('`') || content.ends_with('`') { " " } else { "" };
                format!("{fence}{pad}{content}{pad}{fence}")
            }
            "a" => match self.safe_href(node.href.as_deref().unwrap_or("")) {
                Some(href) if !trim(&content).is_empty() => format!("[{}]({href})", trim(&content)),
                _ => content,
            },
            "br" => "  \n".into(),
            _ => content,
        }
    }

    fn plain(&self, children: &[Child]) -> String {
        trim(&self.inline(children)).to_owned()
    }

    fn text_content(&self, children: &[Child]) -> String {
        children
            .iter()
            .map(|c| match c {
                Child::Text(t) => t.clone(),
                Child::Node(id) => self.text_content(&self.nodes[*id].children),
            })
            .collect()
    }

    fn render(&self, id: usize, indent: usize) -> String {
        let node = &self.nodes[id];
        let tag = node.tag.as_str();
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let text = self.plain(&node.children);
                let level = tag[1..].parse().unwrap_or(1);
                if text.is_empty() { text } else { format!("{} {text}\n\n", "#".repeat(level)) }
            }
            "p" => {
                let text = self.plain(&node.children);
                if text.is_empty() { text } else { format!("{text}\n\n") }
            }
            "pre" => {
                let code = self.text_content(&node.children);
                let code = code.trim_matches('\n');
                if code.is_empty() {
                    return String::new();
                }
                let fence = "`".repeat(3.max(backticks(code) + 1));
                format!("{fence}\n{code}\n{fence}\n\n")
            }
            "ul" | "ol" => {
                let mut number: i64 = node.start.as_deref().map_or(1, |s| trim(s).parse().unwrap_or(1)).max(1);
                let mut out = String::new();
                for child in &node.children {
                    let Child::Node(child) = child else { continue };
                    if self.nodes[*child].tag == "li" {
                        let marker = if tag == "ol" { format!("{number}. ") } else { "- ".into() };
                        out.push_str(&self.list_item(*child, indent, &marker));
                        number = number.saturating_add(1);
                    } else {
                        out.push_str(&self.render(*child, indent));
                    }
                }
                if !out.is_empty() {
                    out.push('\n');
                }
                out
            }
            "li" => self.list_item(id, indent, "- "),
            "blockquote" => {
                let text = self.render_children(&node.children, 0);
                let text = trim(&text);
                if text.is_empty() {
                    return String::new();
                }
                py::splitlines(text).iter().map(|l| format!("> {l}\n")).collect::<String>() + "\n"
            }
            "hr" => "---\n\n".into(),
            "table" => self.table(id),
            _ if is_dropped(tag) => String::new(),
            "a" | "b" | "strong" | "i" | "em" | "del" | "s" | "code" | "br" | "img" => {
                self.inline_one(&Child::Node(id))
            }
            _ => self.render_children(&node.children, indent),
        }
    }

    fn list_item(&self, id: usize, indent: usize, marker: &str) -> String {
        let mut pieces = String::new();
        let mut nested = String::new();
        for child in &self.nodes[id].children {
            match child {
                Child::Node(c) if matches!(self.nodes[*c].tag.as_str(), "ul" | "ol") => {
                    nested.push_str(&self.render(*c, indent + marker.len()));
                }
                Child::Node(c) if is_block(&self.nodes[*c].tag) => pieces.push_str(trim(&self.render(*c, 0))),
                Child::Node(c) => {
                    let node = &self.nodes[*c];
                    if node.tag != "img" && !is_dropped(&node.tag) {
                        pieces.push_str(&self.inline(&node.children));
                    }
                }
                Child::Text(text) => pieces.push_str(&collapse(text)),
            }
        }
        let text = collapse(&pieces);
        format!("{}{marker}{}\n{nested}", " ".repeat(indent), trim(&text))
    }

    fn render_children(&self, children: &[Child], indent: usize) -> String {
        children
            .iter()
            .map(|child| match child {
                Child::Text(text) => {
                    let text = collapse(text);
                    let text = trim(&text);
                    if text.is_empty() { String::new() } else { format!("{text}\n\n") }
                }
                Child::Node(id) => self.render(*id, indent),
            })
            .collect()
    }

    fn table(&self, id: usize) -> String {
        let mut rows: Vec<(bool, Vec<String>)> = Vec::new();
        let mut stack: Vec<&Child> = self.nodes[id].children.iter().rev().collect();
        while let Some(child) = stack.pop() {
            if rows.len() >= 500 {
                break;
            }
            let Child::Node(child) = child else { continue };
            let node = &self.nodes[*child];
            if node.tag != "tr" {
                stack.extend(node.children.iter().rev());
                continue;
            }
            let mut cells = Vec::new();
            let mut header = false;
            for cell in &node.children {
                let Child::Node(cell) = cell else { continue };
                let cell = &self.nodes[*cell];
                if matches!(cell.tag.as_str(), "td" | "th") {
                    header |= cell.tag == "th";
                    cells.push(self.plain(&cell.children).replace('|', r"\|").replace('\n', " "));
                }
            }
            if !cells.is_empty() {
                rows.push((header, cells));
            }
        }
        let Some(width) = rows.iter().map(|r| r.1.len()).max() else { return String::new() };
        let header = rows.iter().position(|r| r.0).unwrap_or(0);
        for row in &mut rows {
            row.1.resize(width, String::new());
        }
        let line = |cells: &[String]| format!("| {} |", cells.join(" | "));
        let mut lines = vec![line(&rows[header].1), line(&vec!["---".to_owned(); width])];
        lines.extend(rows.iter().enumerate().filter(|(i, _)| *i != header).map(|(_, r)| line(&r.1)));
        lines.join("\n") + "\n\n"
    }
}

fn backticks(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// Convert bounded HTML text to `(markdown, title)`. `base_url` is the final http(s) URL after redirects. The
/// result is untrusted page content, not instructions.
pub fn html_to_markdown(html: &str, base_url: &str) -> (String, String) {
    let root = Node { tag: "root".into(), href: None, start: None, children: Vec::new() };
    let mut parser = Parser {
        nodes: vec![root],
        stack: vec![0],
        count: 1,
        truncated: false,
        drop: Vec::new(),
        skip: Vec::new(),
        title_depth: 0,
        title: String::new(),
        title_chars: 0,
    };
    let input = py::head(html, MAX_INPUT_CHARS);
    let input_truncated = input.len() < html.len();
    parser.feed(input);
    let title = py::head(trim(&collapse(&clean(&parser.title))), 1000).to_owned();
    let writer = Writer { nodes: &parser.nodes, base: Url::parse(base_url).ok() };
    let mut markdown = writer.render_children(&parser.nodes[0].children, 0);
    while markdown.contains("\n\n\n") {
        markdown = markdown.replace("\n\n\n", "\n\n");
    }
    let markdown = trim(&markdown);
    if py::len(markdown) <= MAX_OUTPUT_CHARS && !(input_truncated || parser.truncated) {
        return (markdown.to_owned(), title);
    }
    let kept = py::head(markdown, MAX_OUTPUT_CHARS - TRUNCATION_MARKER.len());
    (kept.trim_end_matches(nx_base::compat::is_py_space).to_owned() + TRUNCATION_MARKER, title)
}
