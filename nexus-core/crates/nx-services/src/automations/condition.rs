//! Deterministic automation conditions: a JSONPath subset to select matches and a small `where` expression to filter
//! them.
//!
//! Paths start at `$` (the tool result) or `@` (the current match) and continue with `.name`, `['name']`, `[n]`
//! (negative counts from the end), `[*]` and `.*` (every item of a list or every value of a mapping). A path that does
//! not resolve selects nothing; it is not an error.
//!
//! `where` is evaluated once per match:
//!
//! ```text
//! @.priority in ['high', 'urgent'] and not (@.status == 'done' or @.labels contains 'wontfix')
//! ```
//!
//! Operators: `==`, `!=`, `<`, `<=`, `>`, `>=`, `in` (left is in a list, or a substring of a string), `contains` (the
//! reverse), `and`, `or`, `not`, parentheses. A bare path is true when it resolves to a truthy value. Literals:
//! single- or double-quoted strings, numbers, `true`, `false`, `null` and `[...]` lists of literals. Comparing values
//! of different types (a string with a number) is false, never an error.

use std::cmp::Ordering;
use std::sync::LazyLock;

use nx_base::compat::{py_repr, py_strip};
use nx_base::json::{PyOptions, py_dumps};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::util::{compare_numbers, py_int, py_value_repr};

pub const MAX_MATCHES: usize = 200;
/// Nesting of parentheses and `not`; Python stops at its recursion limit.
const MAX_DEPTH: usize = 200;

#[derive(Clone, Debug)]
pub struct ConditionError(pub String);

impl std::fmt::Display for ConditionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConditionError {}

fn fail<T>(message: impl Into<String>) -> Result<T, ConditionError> {
    Err(ConditionError(message.into()))
}

// Python's `\s` also covers the four information separators.
const SPACE: &str = r"[\s\x1c-\x1f]";

fn compile(pattern: &str) -> Regex {
    #[allow(clippy::expect_used)] // constant patterns
    Regex::new(&pattern.replace(r"\s", SPACE)).expect("constant pattern")
}

static SEGMENT: LazyLock<Regex> = LazyLock::new(|| {
    compile(r#"\A(?:\.(\*|[A-Za-z_][\w-]*)|\[\s*(\*|-?\d+|'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")\s*\])"#)
});

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    compile(concat!(
        r"\A\s*(?:",
        r"(?P<op>==|!=|<=|>=|<|>|\(|\)|\[|\]|,)",
        r#"|(?P<string>'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")"#,
        r"|(?P<number>-?\d+(?:\.\d+)?)",
        r#"|(?P<path>[$@](?:\.(?:\*|[A-Za-z_][\w-]*)|\[\s*(?:\*|-?\d+|'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")\s*\])*)"#,
        r"|(?P<word>[A-Za-z_]+)",
        r")"
    ))
});

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Key(String),
    Index(i64),
    Wildcard,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    root: char,
    steps: Vec<Step>,
    pub text: String,
}

impl Path {
    pub fn parse(text: &str) -> Result<Path, ConditionError> {
        let text = py_strip(text);
        let Some(root) = text.chars().next().filter(|c| matches!(c, '$' | '@')) else {
            return fail(format!("path {} must start with $ or @", py_repr(text)));
        };
        let mut steps = Vec::new();
        let mut rest = &text[1..];
        while !rest.is_empty() {
            let Some(found) = SEGMENT.captures(rest) else {
                return fail(format!("bad path {} at {}", py_repr(text), py_repr(rest)));
            };
            steps.push(match (found.get(1), found.get(2)) {
                (Some(name), _) if name.as_str() == "*" => Step::Wildcard,
                (Some(name), _) => Step::Key(name.as_str().to_owned()),
                (None, Some(bracket)) => {
                    let bracket = bracket.as_str();
                    if bracket == "*" {
                        Step::Wildcard
                    } else if bracket.starts_with(['\'', '"']) {
                        Step::Key(unquote(bracket)?)
                    } else {
                        let out_of_range = if bracket.starts_with('-') { i64::MIN } else { i64::MAX };
                        Step::Index(py_int(bracket).unwrap_or(out_of_range))
                    }
                }
                (None, None) => return fail(format!("bad path {} at {}", py_repr(text), py_repr(rest))),
            });
            rest = &rest[found.get(0).map_or(rest.len(), |m| m.end())..];
        }
        Ok(Path { root, steps, text: text.to_owned() })
    }

    pub fn select<'a>(&self, root: &'a Value, current: &'a Value) -> Vec<&'a Value> {
        let mut values = vec![if self.root == '$' { root } else { current }];
        for step in &self.steps {
            let mut out = Vec::new();
            for value in values {
                match (step, value) {
                    (Step::Wildcard, Value::Array(items)) => out.extend(items),
                    (Step::Wildcard, Value::Object(map)) => out.extend(map.values()),
                    (Step::Index(index), Value::Array(items)) => {
                        let length = items.len() as i64;
                        if (-length..length).contains(index) {
                            out.extend(items.get(index.rem_euclid(length) as usize));
                        }
                    }
                    (Step::Key(key), Value::Object(map)) => out.extend(map.get(key)),
                    _ => {}
                }
            }
            values = out;
        }
        values
    }

    pub fn first<'a>(&self, root: &'a Value, current: &'a Value) -> Option<&'a Value> {
        self.select(root, current).first().copied()
    }

    fn repr(&self) -> String {
        let steps: Vec<String> = self
            .steps
            .iter()
            .map(|step| match step {
                Step::Key(key) => py_repr(key),
                Step::Index(index) => index.to_string(),
                Step::Wildcard => "None".into(),
            })
            .collect();
        let comma = if steps.len() == 1 { "," } else { "" };
        format!(
            "Path(root='{}', steps=({}{comma}), text={})",
            self.root,
            steps.join(", "),
            py_repr(&self.text)
        )
    }
}

/// `json.loads` of a quoted string, with its error texts.
fn json_string(text: &str) -> Result<String, ConditionError> {
    let chars: Vec<char> = text.chars().collect();
    let error = |message: &str, at: usize| {
        let line = 1 + chars[..at].iter().filter(|c| **c == '\n').count();
        let column = at - chars[..at].iter().rposition(|c| *c == '\n').map_or(0, |p| p + 1) + 1;
        ConditionError(format!("{message}: line {line} column {column} (char {at})"))
    };
    let hex = |at: usize| -> Option<u32> {
        let digits: String = chars.get(at..at + 4)?.iter().collect();
        if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(&digits, 16).ok()
    };
    let mut out = String::new();
    let mut at = 1;
    let end = chars.len().saturating_sub(1);
    while at < end {
        let c = chars[at];
        if c < ' ' {
            return Err(error("Invalid control character at", at));
        }
        if c != '\\' {
            out.push(c);
            at += 1;
            continue;
        }
        let escaped = chars.get(at + 1).copied().unwrap_or_default();
        at += 2;
        out.push(match escaped {
            '"' | '\\' | '/' => escaped,
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let mut code = hex(at).ok_or_else(|| error("Invalid \\uXXXX escape", at - 1))?;
                at += 4;
                if (0xd800..0xdc00).contains(&code)
                    && chars.get(at) == Some(&'\\')
                    && chars.get(at + 1) == Some(&'u')
                    && let Some(low) = hex(at + 2).filter(|low| (0xdc00..0xe000).contains(low))
                {
                    code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                    at += 6;
                }
                // A lone surrogate cannot be a Rust string.
                char::from_u32(code).unwrap_or('\u{fffd}')
            }
            _ => return Err(error("Invalid \\escape", at - 2)),
        });
    }
    Ok(out)
}

fn unquote(text: &str) -> Result<String, ConditionError> {
    if !text.starts_with('\'') {
        return json_string(text);
    }
    let body = text.get(1..text.len() - 1).unwrap_or_default();
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
enum Token {
    Op(String),
    Lit(Value),
    Path(Path),
}

impl Token {
    fn is(&self, op: &str) -> bool {
        matches!(self, Token::Op(o) if o == op)
    }

    fn repr(&self) -> String {
        match self {
            Token::Op(op) => py_repr(op),
            Token::Lit(value) => py_value_repr(value),
            Token::Path(path) => path.repr(),
        }
    }
}

/// `int(text)` or `float(text)` for a number token (ASCII or other decimal digits).
fn number_value(text: &str) -> Value {
    let ascii: String = text
        .chars()
        .map(|c| crate::util::decimal_digit(c).and_then(|d| char::from_digit(d, 10)).unwrap_or(c))
        .collect();
    if ascii.contains('.') {
        let float: f64 = ascii.parse().unwrap_or(f64::INFINITY);
        return serde_json::Number::from_f64(float).map_or(Value::Null, Value::Number);
    }
    let negative = ascii.starts_with('-');
    let digits = ascii.trim_start_matches('-').trim_start_matches('0');
    let normal = match digits {
        "" => "0".to_owned(),
        _ => format!("{}{digits}", if negative { "-" } else { "" }),
    };
    nx_base::json::loads(&normal).unwrap_or(Value::Null)
}

fn tokens(text: &str) -> Result<Vec<Token>, ConditionError> {
    let mut out = Vec::new();
    let mut rest = text;
    while !py_strip(rest).is_empty() {
        let unreadable = || {
            let shown: String = py_strip(rest).chars().take(30).collect();
            ConditionError(format!("cannot read the expression at {}", py_repr(&shown)))
        };
        let found = TOKEN.captures(rest).ok_or_else(unreadable)?;
        let end = found.get(0).map_or(0, |m| m.end());
        if end == 0 {
            return Err(unreadable());
        }
        if let Some(op) = found.name("op") {
            out.push(Token::Op(op.as_str().into()));
        } else if let Some(string) = found.name("string") {
            out.push(Token::Lit(unquote(string.as_str())?.into()));
        } else if let Some(number) = found.name("number") {
            out.push(Token::Lit(number_value(number.as_str())));
        } else if let Some(path) = found.name("path") {
            out.push(Token::Path(Path::parse(path.as_str())?));
        } else if let Some(word) = found.name("word") {
            let word = word.as_str();
            let lowered = word.to_ascii_lowercase();
            out.push(match lowered.as_str() {
                "and" | "or" | "not" | "in" | "contains" => Token::Op(lowered),
                "true" => Token::Lit(true.into()),
                "false" => Token::Lit(false.into()),
                "null" => Token::Lit(Value::Null),
                _ => return fail(format!("unknown word {}; quote strings and start paths with @ or $", py_repr(word))),
            });
        }
        rest = &rest[end..];
    }
    Ok(out)
}

#[derive(Clone, Debug)]
enum Node {
    Or(Vec<Node>),
    And(Vec<Node>),
    Not(Box<Node>),
    Group(Box<Node>),
    Compare(String, Box<Node>, Box<Node>),
    Truthy(Box<Node>),
    Lit(Value),
    Path(Path),
}

struct Parser<'a> {
    text: &'a str,
    items: Vec<Token>,
    at: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.items.get(self.at)
    }

    fn peek_is(&self, op: &str) -> bool {
        self.peek().is_some_and(|t| t.is(op))
    }

    fn take(&mut self, value: Option<&str>) -> Result<Token, ConditionError> {
        match self.peek() {
            Some(item) if value.is_none_or(|v| item.is(v)) => {
                let item = item.clone();
                self.at += 1;
                Ok(item)
            }
            _ => fail(format!("expected {} in {}", value.unwrap_or("more"), py_repr(self.text))),
        }
    }

    fn chain(
        &mut self,
        op: &str,
        next: fn(&mut Self) -> Result<Node, ConditionError>,
        join: fn(Vec<Node>) -> Node,
    ) -> Result<Node, ConditionError> {
        let first = next(self)?;
        if !self.peek_is(op) {
            return Ok(first);
        }
        let mut nodes = vec![first];
        while self.peek_is(op) {
            self.at += 1;
            nodes.push(next(self)?);
        }
        Ok(join(nodes))
    }

    fn disjunction(&mut self) -> Result<Node, ConditionError> {
        self.chain("or", Self::conjunction, Node::Or)
    }

    fn conjunction(&mut self) -> Result<Node, ConditionError> {
        self.chain("and", Self::negation, Node::And)
    }

    fn enter(&mut self) -> Result<(), ConditionError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return fail("the expression is nested too deeply");
        }
        Ok(())
    }

    fn negation(&mut self) -> Result<Node, ConditionError> {
        if self.peek_is("not") {
            self.at += 1;
            self.enter()?;
            let inner = self.negation()?;
            self.depth -= 1;
            return Ok(Node::Not(Box::new(inner)));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Result<Node, ConditionError> {
        let left = self.operand()?;
        if let Some(Token::Op(op)) = self.peek()
            && matches!(op.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" | "contains")
        {
            let op = op.clone();
            self.at += 1;
            let right = self.operand()?;
            return Ok(Node::Compare(op, Box::new(left), Box::new(right)));
        }
        Ok(Node::Truthy(Box::new(left)))
    }

    fn operand(&mut self) -> Result<Node, ConditionError> {
        let item = self.take(None)?;
        if item.is("(") {
            self.enter()?;
            let node = self.disjunction()?;
            self.depth -= 1;
            self.take(Some(")"))?;
            return Ok(Node::Group(Box::new(node)));
        }
        if item.is("[") {
            let mut values = Vec::new();
            while !self.peek_is("]") {
                let Token::Lit(value) = self.take(None)? else { return fail("a list holds only literal values") };
                values.push(value);
                if self.peek_is(",") {
                    self.at += 1;
                }
            }
            self.take(Some("]"))?;
            return Ok(Node::Lit(Value::Array(values)));
        }
        match item {
            Token::Lit(value) => Ok(Node::Lit(value)),
            Token::Path(path) => Ok(Node::Path(path)),
            Token::Op(_) => fail(format!("unexpected {} in {}", item.repr(), py_repr(self.text))),
        }
    }
}

/// Python's `==` over JSON values (`True == 1 == 1.0`, mappings ignore order).
fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| py_eq(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => numeric(a).zip(numeric(b)).is_some_and(|(a, b)| compare_numbers(&a, &b) == Some(Ordering::Equal)),
    }
}

fn numeric(value: &Value) -> Option<serde_json::Number> {
    match value {
        Value::Bool(b) => Some(u8::from(*b).into()),
        Value::Number(n) => Some(n.clone()),
        _ => None,
    }
}

fn same_kind(a: &Value, b: &Value) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

fn compare(op: &str, a: Option<&Value>, b: Option<&Value>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return op == "!=" && (a.is_some() || b.is_some()) };
    match op {
        "in" | "contains" => {
            let (needle, hay) = if op == "in" { (a, b) } else { (b, a) };
            match hay {
                Value::String(hay) => needle.as_str().is_some_and(|n| hay.contains(n)),
                Value::Array(items) => items.iter().any(|item| py_eq(needle, item)),
                Value::Object(map) => needle.as_str().is_some_and(|n| map.contains_key(n)),
                _ => false,
            }
        }
        "==" => same_kind(a, b) && py_eq(a, b),
        "!=" => !(same_kind(a, b) && py_eq(a, b)),
        _ => {
            let order = match (a, b) {
                (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
                (Value::Number(a), Value::Number(b)) => compare_numbers(a, b),
                _ => None,
            };
            order.is_some_and(|order| match op {
                "<" => order.is_lt(),
                "<=" => order.is_le(),
                ">" => order.is_gt(),
                _ => order.is_ge(),
            })
        }
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => compare_numbers(n, &0.into()) != Some(Ordering::Equal),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn operand_value<'a>(node: &'a Node, root: &'a Value, current: &'a Value) -> Option<std::borrow::Cow<'a, Value>> {
    use std::borrow::Cow;
    match node {
        Node::Lit(value) => Some(Cow::Borrowed(value)),
        Node::Path(path) => path.first(root, current).map(Cow::Borrowed),
        Node::Group(inner) => Some(Cow::Owned(truth(inner, root, current).into())),
        other => Some(Cow::Owned(truth(other, root, current).into())),
    }
}

fn truth(node: &Node, root: &Value, current: &Value) -> bool {
    match node {
        Node::Or(nodes) => nodes.iter().any(|n| truth(n, root, current)),
        Node::And(nodes) => nodes.iter().all(|n| truth(n, root, current)),
        Node::Not(inner) => !truth(inner, root, current),
        Node::Group(inner) => truth(inner, root, current),
        Node::Compare(op, a, b) => compare(
            op,
            operand_value(a, root, current).as_deref(),
            operand_value(b, root, current).as_deref(),
        ),
        Node::Truthy(inner) => operand_value(inner, root, current).is_some_and(|v| truthy(&v)),
        Node::Lit(_) | Node::Path(_) => operand_value(node, root, current).is_some_and(|v| truthy(&v)),
    }
}

#[derive(Clone, Debug)]
pub struct Expression {
    pub text: String,
    tree: Node,
}

impl Expression {
    pub fn parse(value: &Value) -> Result<Expression, ConditionError> {
        let Some(text) = value.as_str().filter(|t| !py_strip(t).is_empty()) else {
            return fail("where must be a non-empty expression");
        };
        let mut parser = Parser { text, items: tokens(text)?, at: 0, depth: 0 };
        let tree = parser.disjunction()?;
        if let Some(item) = parser.peek() {
            return fail(format!("unexpected {} in {}", item.repr(), py_repr(text)));
        }
        Ok(Expression { text: text.to_owned(), tree })
    }

    pub fn test(&self, root: &Value, current: &Value) -> bool {
        truth(&self.tree, root, current)
    }
}

#[derive(Clone, Debug)]
pub struct Selector {
    pub matches: Path,
    pub filter: Option<Expression>,
    pub key: Option<Path>,
}

impl Selector {
    /// `match`, `where` and `key` as read from a file; null is absent.
    pub fn parse(matches: &Value, filter: &Value, key: &Value) -> Result<Selector, ConditionError> {
        let Some(matches) = matches.as_str() else { return fail("match must be a path such as $.issues[*]") };
        let key = match key {
            Value::Null => None,
            Value::String(key) => Some(Path::parse(key)?),
            _ => return fail("key must be a path such as @.id"),
        };
        let matches = Path::parse(matches)?;
        let filter = if filter.is_null() { None } else { Some(Expression::parse(filter)?) };
        Ok(Selector { matches, filter, key })
    }

    /// `[{key, value}]` for every selected match that passes `where`, at most [`MAX_MATCHES`].
    pub fn run(&self, result: &Value) -> Vec<Value> {
        self.matches
            .select(result, &Value::Null)
            .into_iter()
            .filter(|item| self.filter.as_ref().is_none_or(|f| f.test(result, item)))
            .take(MAX_MATCHES)
            .map(|item| {
                let mut out = Map::new();
                out.insert("key".into(), json!(match_key(item, self.key.as_ref(), result)));
                out.insert("value".into(), item.clone());
                Value::Object(out)
            })
            .collect()
    }
}

pub fn match_key(item: &Value, key: Option<&Path>, root: &Value) -> String {
    let item = key.and_then(|key| key.first(root, item)).unwrap_or(item);
    match item {
        Value::String(text) => text.clone(),
        other => py_dumps(other, &PyOptions::compact().sorted()),
    }
}
