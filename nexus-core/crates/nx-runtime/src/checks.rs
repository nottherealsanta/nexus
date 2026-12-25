//! Which checks really ran, how they ended, and on which code.
//!
//! This first section ports the shell command lexer and wrapper stripping. A result is only evidence;
//! command output is never read to decide whether a check succeeded.

const MAX_PARSED: usize = 20_000;

/// One simple shell command and the operator after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simple {
    pub words: Vec<String>,
    /// `&&`, `||`, `;`, `|`, `&`, or empty at end.
    pub op: String,
    /// Subshell depth, so a `cd` inside parentheses does not outlive them.
    pub depth: usize,
}

/// Recognized check metadata; populated by the recognition portion of this module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub kind: String,
    pub name: String,
    /// `None` means the command moved somewhere whose directory cannot be worked out.
    pub directory: Option<String>,
    pub index: usize,
    pub targets: Vec<String>,
    pub widen: Vec<String>,
    /// `all`, `part`, or unknown.
    pub scope: Option<String>,
}

/// Command analysis for the checks module.
pub struct Checks;

impl Checks {
    /// Split into simple commands. The flag is true when the text holds something this lexer does not follow
    /// (a function definition, an unterminated quote), so an exit status of 0 proves nothing.
    pub fn parse(command: &str) -> (Vec<Simple>, bool) {
        let mut out: Vec<Simple> = Vec::new();
        let mut words: Vec<String> = Vec::new();
        let mut word: Option<String> = None;
        let mut heredocs: Vec<String> = Vec::new();
        let chars: Vec<char> = command.chars().collect();
        let mut odd = chars.len() > MAX_PARSED;
        let mut text = String::new();
        let mut at = 0;
        while at < chars.len() && text.chars().count() < MAX_PARSED {
            if chars[at] == '\\' && chars.get(at + 1) == Some(&'\n') {
                at += 2;
            } else {
                text.push(chars[at]);
                at += 1;
            }
        }
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        let mut depth = 0usize;
        let mut skip = 0u8; // 1: redirect; 2: heredoc; the next word is not an argument.

        fn end_word(word: &mut Option<String>, skip: &mut u8, words: &mut Vec<String>, heredocs: &mut Vec<String>) {
            if let Some(value) = word.take() {
                if *skip == 2 {
                    heredocs.push(value);
                } else if *skip == 0 {
                    words.push(value);
                }
                *skip = 0;
            }
        }
        fn end(op: &str, word: &mut Option<String>, skip: &mut u8, words: &mut Vec<String>,
               heredocs: &mut Vec<String>, out: &mut Vec<Simple>, depth: usize) {
            end_word(word, skip, words, heredocs);
            if !words.is_empty() {
                out.push(Simple { words: std::mem::take(words), op: op.to_owned(), depth });
            } else if !op.is_empty() {
                if let Some(last) = out.last_mut() {
                    if last.op.is_empty() || (last.op == ";" && op != ";") { last.op = op.to_owned(); }
                }
            }
        }

        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied().unwrap_or('\0');
            if matches!(c, '\'' | '"' | '`') {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != c {
                    if chars[j] == '\\' && c != '\'' { j += 2; } else { j += 1; }
                }
                odd |= j >= chars.len();
                let content = if c == '`' { "$()".to_owned() } else { chars[i + 1..j.min(chars.len())].iter().collect() };
                word.get_or_insert_with(String::new).push_str(&content);
                i = (j + 1).min(chars.len());
            } else if c == '\\' {
                word.get_or_insert_with(String::new).push(next);
                i += 2;
            } else if c == '$' && next == '(' {
                let mut level = 0isize;
                let mut j = i + 1;
                while j < chars.len() {
                    if chars[j] == '(' { level += 1; }
                    if chars[j] == ')' { level -= 1; if level == 0 { break; } }
                    j += 1;
                }
                word.get_or_insert_with(String::new).push_str("$()");
                i = (j + 1).min(chars.len());
            } else if c == '#' && word.is_none() {
                while i < chars.len() && chars[i] != '\n' { i += 1; }
            } else if matches!(c, ' ' | '\t' | '\r') {
                end_word(&mut word, &mut skip, &mut words, &mut heredocs);
                i += 1;
            } else if c == '\n' {
                end(";", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                i += 1;
                while !heredocs.is_empty() {
                    let marker = heredocs.remove(0);
                    while i < chars.len() {
                        let start = i;
                        while i < chars.len() && chars[i] != '\n' { i += 1; }
                        let line: String = chars[start..i].iter().collect();
                        i = (i + 1).min(chars.len());
                        if line.trim() == marker { break; }
                    }
                }
            } else if c == '<' || c == '>' || (c == '&' && next == '>') {
                if word.as_ref().is_some_and(|s| !s.is_empty() && s.chars().all(|x| x.is_ascii_digit())) { word = None; }
                end_word(&mut word, &mut skip, &mut words, &mut heredocs);
                let candidates = ["<<<", "<<-", "<<", "&>>", "&>", ">>", ">&", "<&", ">|", "<>", ">", "<"];
                let op = candidates.iter().find(|op| chars[i..].starts_with(&op.chars().collect::<Vec<_>>())).copied().unwrap_or("<");
                i += op.chars().count();
                skip = if op == "<<" || op == "<<-" { 2 } else { 1 };
            } else if matches!(c, ';' | '&' | '|') {
                let op = if i + 1 < chars.len() && matches!((c, next), ('&','&') | ('|','|') | ('|','&') | (';',';')) {
                    chars[i..i+2].iter().collect::<String>()
                } else { c.to_string() };
                let normalized = if op == "|&" { "|" } else if op == ";;" { ";" } else { &op };
                end(normalized, &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                i += op.chars().count();
            } else if c == '(' {
                if word.is_some() || !words.is_empty() { odd = true; }
                end("", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                depth += 1;
                i += 1;
            } else if c == ')' {
                end("", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
                odd |= depth == 0;
                depth = depth.saturating_sub(1);
                i += 1;
            } else {
                word.get_or_insert_with(String::new).push(c);
                i += 1;
            }
        }
        end("", &mut word, &mut skip, &mut words, &mut heredocs, &mut out, depth);
        (out, odd)
    }

    /// Look through command wrappers. Returns the real command, a wrapper-provided directory, and `!`.
    pub fn strip(words: &[String]) -> (Vec<String>, Option<String>, bool) {
        const UV_VALUE: &[&str] = &["--extra", "--with", "--project", "--directory", "--group", "--python", "-p", "--package", "--env-file"];
        let mut i = 0usize;
        let mut moved = None;
        let mut negated = false;
        let n = words.len();
        let mut options = |i: &mut usize, value_options: &[&str], moved: &mut Option<String>| {
            while *i < n && words[*i].starts_with('-') {
                let flag = words[*i].as_str();
                if value_options.contains(&flag) && *i + 1 < n {
                    if flag == "--directory" { *moved = Some(words[*i + 1].clone()); }
                    *i += 1;
                }
                *i += 1;
            }
        };
        while i < n {
            let w = words[i].as_str();
            let following = words.get(i + 1).map(String::as_str).unwrap_or("");
            if (w.contains('=') && w.split_once('=').is_some_and(|(k,_)| !k.is_empty() && k.chars().enumerate().all(|(j,c)| if j == 0 { c.is_ascii_alphabetic() || c == '_' } else { c.is_ascii_alphanumeric() || c == '_' })))
                || ["if","then","elif","else","fi","while","until","do","done","esac"].contains(&w) || ["{","}"].contains(&w) { i += 1; }
            else if w == "!" { negated = true; i += 1; }
            else if ["env","nohup","command","exec","time","nice","stdbuf","caffeinate"].contains(&w) {
                if w == "command" && ["-v","-V"].contains(&following) { break; }
                i += 1; options(&mut i, &["-n","-u"], &mut moved);
            } else if ["timeout","gtimeout"].contains(&w) {
                i += 1; options(&mut i, &["-k","-s","--signal","--kill-after"], &mut moved);
                if i < n && words[i].chars().next().is_some_and(|c| c.is_ascii_digit()) { i += 1; }
            } else if w == "rustup" && following == "run" {
                i += 2; options(&mut i, &[], &mut moved); i += usize::from(i < n);
            } else if ["uv","poetry"].contains(&w) && following == "run" {
                i += 2; options(&mut i, UV_VALUE, &mut moved);
            } else if ["npx","bunx"].contains(&w) || (w == "pnpm" && following == "exec") {
                i += if w == "pnpm" { 2 } else { 1 }; options(&mut i, &["-p","--package"], &mut moved);
            } else { break; }
        }
        (words[i..].to_vec(), moved, negated)
    }
}

#[cfg(test)]
mod tests {
    use super::{Checks, Simple};

    #[test]
    fn parse_splits_operators_and_ignores_redirect_targets() {
        let (commands, odd) = Checks::parse("cargo test && echo done > log");
        assert!(!odd);
        assert_eq!(commands, vec![
            Simple { words: vec!["cargo".into(), "test".into()], op: "&&".into(), depth: 0 },
            Simple { words: vec!["echo".into(), "done".into()], op: String::new(), depth: 0 },
        ]);
    }

    #[test]
    fn strip_unwraps_env_and_tracks_negation() {
        let words = ["!", "env", "A=1", "cargo", "test"].map(str::to_owned);
        assert_eq!(Checks::strip(&words), (vec!["cargo".into(), "test".into()], None, true));
    }
}
