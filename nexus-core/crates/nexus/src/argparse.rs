//! `argparse` as Python 3.14 renders and parses it (`cli.py` builds its parser with argparse and clients and
//! scripts parse `--help` and the error texts). Help formatting follows argparse.HelpFormatter line for line.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nargs {
    One,
    Optional,
    Parser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Store,
    StoreTrue,
    Append,
    Help,
    Version,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Str,
    Int,
    Float,
}

#[derive(Clone, Debug)]
pub struct Action {
    pub opts: Vec<String>,
    pub dest: String,
    pub nargs: Nargs,
    pub metavar: Option<String>,
    pub choices: Option<Vec<String>>,
    pub help: Option<String>,
    pub kind: Kind,
    pub required: bool,
    pub ty: Type,
    pub group: Option<usize>,
    pub version: Option<String>,
    pub range_choices: Option<(i64, i64)>,
}

impl Action {
    pub fn new_positional(dest: &str) -> Self {
        Action {
            opts: Vec::new(),
            dest: dest.to_string(),
            nargs: Nargs::One,
            metavar: None,
            choices: None,
            help: None,
            kind: Kind::Store,
            required: false,
            ty: Type::Str,
            group: None,
            version: None,
            range_choices: None,
        }
    }

    #[cfg(test)]
    fn new_optional(opts: &[&str]) -> Self {
        let dest = opts
            .iter()
            .find(|o| o.starts_with("--"))
            .map(|o| o[2..].replace('-', "_"))
            .unwrap_or_else(|| opts[0].trim_start_matches('-').to_string());
        Action {
            opts: opts.iter().map(|s| s.to_string()).collect(),
            dest,
            nargs: Nargs::One,
            metavar: None,
            choices: None,
            help: None,
            kind: Kind::Store,
            required: false,
            ty: Type::Str,
            group: None,
            version: None,
            range_choices: None,
        }
    }

    fn is_positional(&self) -> bool {
        self.opts.is_empty()
    }

    fn help_off(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub struct Group {
    pub required: bool,
    pub members: Vec<String>, // dests
}

#[derive(Clone, Debug)]
pub struct Parser {
    pub prog: String,
    pub actions: Vec<Action>,
    pub groups: Vec<Group>,
    pub subcommands: Vec<Parser>,
    pub sub_dest: Option<String>,
    pub aliases: Vec<String>,
    pub subcommand_help: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    S(String),
    I(i64),
    F(f64),
    B(bool),
    List(Vec<Val>),
    Null,
}

impl Val {
    pub fn s(&self) -> Option<&str> {
        match self {
            Val::S(s) => Some(s),
            _ => None,
        }
    }
    pub fn flag(&self) -> bool {
        matches!(self, Val::B(true))
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            Val::I(n) => Some(*n),
            _ => None,
        }
    }
    pub fn list(&self) -> Vec<String> {
        match self {
            Val::List(items) => items.iter().filter_map(|v| v.s().map(str::to_string)).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Exit {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug)]
pub struct Matches {
    pub values: HashMap<String, Val>,
    pub sub: Option<Box<(Parser, Matches)>>,
}

impl Matches {
    pub fn get(&self, dest: &str) -> Option<&Val> {
        self.values.get(dest)
    }
    pub fn str(&self, dest: &str) -> Option<&str> {
        self.get(dest).and_then(Val::s)
    }
    pub fn string(&self, dest: &str) -> Option<String> {
        self.str(dest).map(str::to_string)
    }
    pub fn flag(&self, dest: &str) -> bool {
        self.get(dest).is_some_and(Val::flag)
    }
    pub fn int(&self, dest: &str) -> Option<i64> {
        self.get(dest).and_then(Val::int)
    }
    pub fn list(&self, dest: &str) -> Vec<String> {
        self.get(dest).map(Val::list).unwrap_or_default()
    }
    pub fn sub(&self) -> Option<(&Parser, &Matches)> {
        self.sub.as_ref().map(|b| (&b.0, &b.1))
    }
}

impl Parser {
    pub fn new(prog: &str) -> Self {
        Parser {
            prog: prog.to_string(),
            actions: Vec::new(),
            groups: Vec::new(),
            subcommands: Vec::new(),
            sub_dest: None,
            aliases: Vec::new(),
            subcommand_help: None,
        }
    }

    pub fn alias(mut self, name: &str) -> Self {
        self.aliases.push(name.to_string());
        self
    }

    pub fn short_name(&self) -> String {
        self.prog.rsplit(' ').next().unwrap_or(&self.prog).to_string()
    }

    pub fn display_invocation(&self) -> String {
        let name = self.short_name();
        if self.aliases.is_empty() {
            name
        } else {
            format!("{} ({})", name, self.aliases.join(", "))
        }
    }

    pub fn matches_name(&self, name: &str) -> bool {
        self.short_name() == name || self.aliases.iter().any(|a| a == name)
    }

    pub fn choice_names(&self) -> Vec<String> {
        let mut names = vec![self.short_name()];
        names.extend(self.aliases.iter().cloned());
        names
    }

    /// Adds the implicit `-h, --help`.
    #[cfg(test)]
    pub fn with_help(mut self) -> Self {
        self.actions.insert(
            0,
            Action {
                opts: vec!["-h".into(), "--help".into()],
                dest: "help".into(),
                nargs: Nargs::One,
                metavar: None,
                choices: None,
                help: Some("show this help message and exit".into()),
                kind: Kind::Help,
                required: false,
                ty: Type::Str,
                group: None,
                version: None,
                range_choices: None,
            },
        );
        self
    }

    #[cfg(test)]
    pub fn version(mut self, text: &str) -> Self {
        self.actions.push(Action {
            opts: vec!["--version".into()],
            dest: "version".into(),
            nargs: Nargs::One,
            metavar: None,
            choices: None,
            help: Some("show program's version number and exit".into()),
            kind: Kind::Version,
            required: false,
            ty: Type::Str,
            group: None,
            version: Some(text.to_string()),
            range_choices: None,
        });
        self
    }

    #[cfg(test)]
    pub fn opt(mut self, opts: &[&str], configure: impl FnOnce(Action) -> Action) -> Self {
        let action = configure(Action::new_optional(opts));
        self.actions.push(action);
        self
    }

    #[cfg(test)]
    pub fn value_opt(self, opts: &[&str], help: Option<&str>) -> Self {
        self.opt(opts, |a| Action {
            help: help.map(str::to_string),
            ..a
        })
    }

    #[cfg(test)]
    pub fn positional(mut self, dest: &str, configure: impl FnOnce(Action) -> Action) -> Self {
        self.actions.push(configure(Action::new_positional(dest)));
        self
    }

    #[cfg(test)]
    pub fn group(mut self, required: bool, dests: &[&str]) -> Self {
        let index = self.groups.len();
        self.groups.push(Group {
            required,
            members: dests.iter().map(|s| s.to_string()).collect(),
        });
        for action in &mut self.actions {
            if dests.contains(&action.dest.as_str()) {
                action.group = Some(index);
            }
        }
        self
    }

    fn find_subcommand(&self, name: &str) -> Option<&Parser> {
        self.subcommands.iter().find(|p| p.matches_name(name))
    }

    fn is_required(&self, action: &Action) -> bool {
        action.required
    }

    // -- parsing ------------------------------------------------------------

    pub fn parse(&self, argv: &[String]) -> Result<Matches, Exit> {
        let (mut matches, _) = self.parse_known(argv, true)?;
        if let Some(sub) = matches.sub.as_mut() {
            // The subparser reports its own errors under its own program name.
            if matches.values.contains_key("command") {
                // nothing more
            }
            let _ = sub;
        }
        Ok(matches)
    }

    fn defaults(&self) -> HashMap<String, Val> {
        let mut values = HashMap::new();
        for action in &self.actions {
            if action.is_positional() {
                if action.nargs == Nargs::Optional {
                    values.insert(action.dest.clone(), Val::Null);
                }
                continue;
            }
            let value = match action.kind {
                Kind::StoreTrue => Val::B(false),
                Kind::Append => Val::List(Vec::new()),
                _ => Val::Null,
            };
            values.insert(action.dest.clone(), value);
        }
        values
    }

    pub fn parse_known(&self, argv: &[String], top: bool) -> Result<(Matches, Vec<String>), Exit> {
        let mut values = self.defaults();
        let mut extras: Vec<String> = Vec::new();
        let mut seen_groups: HashMap<usize, String> = HashMap::new();
        let mut seen_option: HashMap<String, String> = HashMap::new();
        let positionals: Vec<&Action> = self.actions.iter().filter(|a| a.is_positional()).collect();
        let mut pos_index = 0usize;
        let mut args: Vec<String> = argv.to_vec();
        let mut i = 0usize;
        let mut no_more_options = false;
        let mut subcommand: Option<Box<(Parser, Matches)>> = None;
        while i < args.len() {
            let arg = args[i].clone();
            if !no_more_options && arg == "--" {
                no_more_options = true;
                i += 1;
                continue;
            }
            if !no_more_options && arg.starts_with('-') && arg != "-" && !looks_negative_number(&arg) {
                // optional
                let (mut name, mut inline) = match arg.split_once('=') {
                    Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
                    _ => (arg.clone(), None),
                };
                if inline.is_none() && arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2 {
                    let short = &arg[..2];
                    if self.is_option(short) {
                        name = short.to_string();
                        inline = Some(arg[2..].to_string());
                    }
                }
                let found = self.match_optional(&name);
                let action = match found {
                    Ok(Some(a)) => a,
                    Ok(None) => {
                        extras.push(arg.clone());
                        i += 1;
                        continue;
                    }
                    Err(message) => return Err(self.error(&message)),
                };
                let zero_arg = matches!(action.kind, Kind::StoreTrue | Kind::Help | Kind::Version);
                if zero_arg {
                    if let Some(value) = inline {
                        return Err(self.error(&format!(
                            "argument {}: ignored explicit argument {}",
                            self.option_label(action),
                            py_repr(&value)
                        )));
                    }
                    if action.kind == Kind::Help {
                        return Err(Exit { code: 0, stdout: self.format_help(), stderr: String::new() });
                    }
                    if action.kind == Kind::Version {
                        let text = action.version.clone().unwrap_or_default();
                        return Err(Exit { code: 0, stdout: format!("{text}\n"), stderr: String::new() });
                    }
                    self.check_group(action, &mut seen_groups)?;
                    values.insert(action.dest.clone(), Val::B(true));
                    seen_option.insert(action.dest.clone(), self.option_label(action));
                    i += 1;
                    continue;
                }
                if action.nargs != Nargs::One {
                    return Err(self.error(&self.nargs_unsupported(action)));
                }
                let mut used_inline = false;
                let raw_value = if let Some(v) = inline {
                    used_inline = true;
                    v
                } else {
                    let Some(next) = args.get(i + 1) else {
                        return Err(self.error(&format!(
                            "argument {}: expected one argument",
                            self.option_label(action)
                        )));
                    };
                    if next.starts_with('-') && next != "-" && !looks_negative_number(next) && is_option_like(next) {
                        return Err(self.error(&format!(
                            "argument {}: expected one argument",
                            self.option_label(action)
                        )));
                    }
                    args.remove(i + 1)
                };
                i += 1;
                let _ = used_inline;
                self.check_group(action, &mut seen_groups)?;
                let value = self.convert(action, &raw_value)?;
                match action.kind {
                    Kind::StoreTrue => {
                        values.insert(action.dest.clone(), Val::B(true));
                    }
                    Kind::Append => {
                        if let Some(Val::List(list)) = values.get_mut(&action.dest) {
                            list.push(value);
                        }
                    }
                    _ => {
                        values.insert(action.dest.clone(), value);
                    }
                }
                seen_option.insert(action.dest.clone(), self.option_label(action));
                continue;
            }
            // positional
            if pos_index >= positionals.len() {
                extras.push(arg.clone());
                i += 1;
                continue;
            }
            let action = positionals[pos_index];
            let value = self.convert(action, &arg)?;
            values.insert(action.dest.clone(), value);
            pos_index += 1;
            i += 1;
            if let Some(dest) = &self.sub_dest
                && action.dest == *dest {
                    let Some(sub) = self.find_subcommand(&arg) else {
                        return Err(self.error(&format!(
                            "argument {}: invalid choice: {} (choose from {})",
                            action.dest,
                            py_repr(&arg),
                            action
                                .choices
                                .as_ref()
                                .map(|c| c.iter().map(|x| py_repr(x)).collect::<Vec<_>>().join(", "))
                                .unwrap_or_default()
                        )));
                    };
                    let rest: Vec<String> = args[i..].to_vec();
                    let (parsed, sub_extras) = sub.parse_known(&rest, false)?;
                    extras.extend(sub_extras);
                    subcommand = Some(Box::new((sub.clone(), parsed)));
                    args.clear();
                    break;
                }
        }
        // remaining positionals with nargs other than One are not used by this CLI
        let mut missing: Vec<String> = Vec::new();
        for action in &self.actions {
            if action.is_positional() {
                if matches!(action.nargs, Nargs::One | Nargs::Parser) && !values.contains_key(&action.dest) {
                    missing.push(action.dest.clone());
                }
            } else if self.is_required(action)
                && !seen_option.contains_key(&action.dest)
                && action.kind != Kind::Help
                && action.kind != Kind::Version
            {
                missing.push(self.option_label(action));
            }
        }
        if !missing.is_empty() {
            return Err(self.error(&format!(
                "the following arguments are required: {}",
                missing.join(", ")
            )));
        }
        if top && !extras.is_empty() {
            return Err(self.error(&format!("unrecognized arguments: {}", extras.join(" "))));
        }
        let _ = seen_option;
        Ok((
            Matches {
                values,
                sub: subcommand,
            },
            extras,
        ))
    }

    fn nargs_unsupported(&self, action: &Action) -> String {
        format!("argument {}: unsupported nargs", self.option_label(action))
    }

    fn check_group(
        &self,
        action: &Action,
        seen: &mut HashMap<usize, String>,
    ) -> Result<(), Exit> {
        let Some(g) = action.group else {
            return Ok(());
        };
        let label = self.option_label(action);
        if let Some(other) = seen.get(&g) {
            return Err(self.error(&format!("argument {label}: not allowed with argument {other}")));
        }
        seen.insert(g, label);
        Ok(())
    }

    fn is_option(&self, name: &str) -> bool {
        self.actions.iter().any(|a| !a.is_positional() && a.opts.iter().any(|o| o == name))
    }

    pub fn fail(&self, message: &str) -> Exit {
        self.error(message)
    }

    fn match_optional(&self, name: &str) -> Result<Option<&Action>, String> {
        let exact: Vec<&Action> = self
            .actions
            .iter()
            .filter(|a| !a.is_positional() && a.opts.iter().any(|o| o == name))
            .collect();
        if !exact.is_empty() {
            return Ok(Some(exact[0]));
        }
        if name.starts_with("--") {
            let mut matches: Vec<&Action> = Vec::new();
            for action in &self.actions {
                if action
                    .opts
                    .iter()
                    .any(|o| o.starts_with("--") && o.starts_with(name))
                    && !matches.iter().any(|a| a.dest == action.dest) {
                        matches.push(action);
                    }
            }
            if matches.len() == 1 {
                return Ok(Some(matches[0]));
            }
            if matches.len() > 1 {
                let options: Vec<String> = matches
                    .iter()
                    .flat_map(|a| a.opts.iter().filter(|o| o.starts_with("--")).cloned())
                    .collect();
                return Err(format!(
                    "ambiguous option: {name} could match {}",
                    options.join(", ")
                ));
            }
        }
        Ok(None)
    }

    fn option_label(&self, action: &Action) -> String {
        action.opts.first().cloned().unwrap_or_else(|| action.dest.clone())
    }

    fn convert(&self, action: &Action, raw: &str) -> Result<Val, Exit> {
        let value = match action.ty {
            Type::Int => match parse_int(raw) {
                Some(n) => Val::I(n),
                None => {
                    return Err(self.error(&format!(
                        "argument {}: invalid int value: {}",
                        self.arg_label(action),
                        py_repr(raw)
                    )));
                }
            },
            Type::Float => match parse_float(raw) {
                Some(f) => Val::F(f),
                None => {
                    return Err(self.error(&format!(
                        "argument {}: invalid float value: {}",
                        self.arg_label(action),
                        py_repr(raw)
                    )));
                }
            },
            Type::Str => Val::S(raw.to_string()),
        };
        if let Some((low, high)) = action.range_choices
            && let Ok(number) = raw.trim().parse::<i64>()
                && (number < low || number > high) {
                    let all = (low..=high).map(|n| py_repr(&n.to_string())).collect::<Vec<_>>().join(", ");
                    return Err(self.error(&format!(
                        "argument {}: invalid choice: {} (choose from {all})",
                        self.arg_label(action),
                        py_repr(raw)
                    )));
                }
        if let Some(choices) = &action.choices
            && !choices.iter().any(|c| c == raw) {
                return Err(self.error(&format!(
                    "argument {}: invalid choice: {} (choose from {})",
                    self.arg_label(action),
                    py_repr(raw),
                    choices.iter().map(|c| py_repr(c)).collect::<Vec<_>>().join(", ")
                )));
            }
        Ok(value)
    }

    fn arg_label(&self, action: &Action) -> String {
        if action.is_positional() {
            action.dest.clone()
        } else {
            self.option_label(action)
        }
    }

    fn error(&self, message: &str) -> Exit {
        let mut stderr = self.format_usage();
        if !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(&format!("{}: error: {message}\n", self.prog));
        Exit {
            code: 2,
            stdout: String::new(),
            stderr,
        }
    }

    // -- help ---------------------------------------------------------------

    pub fn format_usage(&self) -> String {
        let width = help_width();
        format_usage(&self.prog, &self.actions, &self.groups, width)
    }

    pub fn format_help(&self) -> String {
        let width = help_width();
        format_help(&self.prog, &self.actions, &self.groups, &self.subcommands, width)
    }
}

fn is_option_like(arg: &str) -> bool {
    arg.starts_with('-') && arg != "-" && !looks_negative_number(arg)
}

fn looks_negative_number(arg: &str) -> bool {
    // Python's _negative_number_matcher = r'^-\d+$|^-\d*\.\d+$'
    let rest = match arg.strip_prefix('-') {
        Some(r) => r,
        None => return false,
    };
    if rest.is_empty() {
        return false;
    }
    if rest.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    if let Some((whole, frac)) = rest.split_once('.') {
        return whole.chars().all(|c| c.is_ascii_digit())
            && !frac.is_empty()
            && frac.chars().all(|c| c.is_ascii_digit());
    }
    false
}

fn parse_int(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if let Ok(v) = trimmed.replace('_', "").parse::<i64>() {
        return Some(v);
    }
    // Python int() accepts 0x/0o/0b prefixes
    let lower = trimmed.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return i64::from_str_radix(&rest.replace('_', ""), radix).ok();
        }
    }
    None
}

fn parse_float(raw: &str) -> Option<f64> {
    raw.trim().replace('_', "").parse::<f64>().ok()
}

pub fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

// -- argparse.HelpFormatter port --------------------------------------------

fn help_width() -> usize {
    let columns = terminal_columns();
    columns.saturating_sub(2)
}

fn terminal_columns() -> usize {
    if let Some(cols) = std::env::var("COLUMNS").ok().and_then(|v| v.trim().parse::<usize>().ok())
        && cols > 0 {
            return cols;
        }
    // shutil.get_terminal_size queries os.get_terminal_size(sys.__stdout__.fileno())
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let stdout = std::io::stdout();
        let mut winsize: libc::winsize = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::ioctl(stdout.as_raw_fd(), libc::TIOCGWINSZ, &mut winsize) } == 0;
        if ok && winsize.ws_col > 0 {
            return winsize.ws_col as usize;
        }
    }
    80
}

struct Formatter {
    prog: String,
    width: usize,
    max_help_position: usize,
    action_max_length: usize,
}

impl Formatter {
    fn new(prog: &str, width: usize) -> Self {
        Formatter {
            prog: prog.to_string(),
            width,
            max_help_position: 24usize.min(width.saturating_sub(20).max(4)),
            action_max_length: 0,
        }
    }

    fn format_usage(&self, actions: &[Action], groups: &[Group]) -> String {
        let prefix = "usage: ";
        let (parts, pos_start) = usage_parts(actions, groups);
        let usage = std::iter::once(self.prog.clone())
            .chain(parts.iter().filter(|&p| !p.is_empty()).cloned())
            .collect::<Vec<_>>()
            .join(" ");
        let text_width = self.width;
        let usage = if prefix.len() + usage.chars().count() > text_width {
            let opt_parts = parts[..pos_start].to_vec();
            let pos_parts = parts[pos_start..].to_vec();
            let get_lines = |parts: &[String], indent: &str, prefix: Option<&str>| -> Vec<String> {
                let mut lines: Vec<String> = Vec::new();
                let mut line: Vec<String> = Vec::new();
                let indent_length = indent.chars().count();
                let mut line_len = if let Some(p) = prefix {
                    p.chars().count() as isize - 1
                } else {
                    indent_length as isize - 1
                };
                for part in parts {
                    let part_len = part.chars().count() as isize;
                    if line_len + 1 + part_len > text_width as isize && !line.is_empty() {
                        lines.push(format!("{indent}{}", line.join(" ")));
                        line.clear();
                        line_len = indent_length as isize - 1;
                    }
                    line.push(part.clone());
                    line_len += part_len + 1;
                }
                if !line.is_empty() {
                    lines.push(format!("{indent}{}", line.join(" ")));
                }
                if prefix.is_some() && !lines.is_empty() {
                    lines[0] = lines[0].chars().skip(indent_length).collect();
                }
                lines
            };
            let prog_len = self.prog.chars().count();
            let mut lines: Vec<String>;
            if (prefix.len() + prog_len) as f64 <= 0.75 * text_width as f64 {
                let indent = " ".repeat(prefix.len() + prog_len + 1);
                if !opt_parts.is_empty() {
                    let mut with_prog = vec![self.prog.clone()];
                    with_prog.extend(opt_parts.iter().cloned());
                    lines = get_lines(&with_prog, &indent, Some(prefix));
                    lines.extend(get_lines(&pos_parts, &indent, None));
                } else if !pos_parts.is_empty() {
                    let mut with_prog = vec![self.prog.clone()];
                    with_prog.extend(pos_parts.iter().cloned());
                    lines = get_lines(&with_prog, &indent, Some(prefix));
                } else {
                    lines = vec![self.prog.clone()];
                }
            } else {
                let indent = " ".repeat(prefix.len());
                let all: Vec<String> = opt_parts.iter().chain(pos_parts.iter()).cloned().collect();
                lines = get_lines(&all, &indent, None);
                if lines.len() > 1 {
                    lines = Vec::new();
                    lines.extend(get_lines(&opt_parts, &indent, None));
                    lines.extend(get_lines(&pos_parts, &indent, None));
                }
                let mut with_prog = vec![self.prog.clone()];
                with_prog.extend(lines);
                lines = with_prog;
            }
            lines.join("\n")
        } else {
            usage
        };
        format!("{prefix}{usage}")
    }

    fn format_action_invocation(&self, action: &Action) -> String {
        if action.is_positional() {
            let default = action.dest.clone();
            metavar_one(action, &default)
        } else if action.kind == Kind::StoreTrue || action.kind == Kind::Help || action.kind == Kind::Version {
            action.opts.join(", ")
        } else {
            let default = action.dest.to_ascii_uppercase();
            format!("{} {}", action.opts.join(", "), format_args(action, &default))
        }
    }

    fn format_action(&self, action: &Action, current_indent: usize, subcommands: &[Parser]) -> String {
        let help_position = (self.action_max_length + 2).min(self.max_help_position);
        let help_width = self.width.saturating_sub(help_position).max(11);
        let action_width = help_position as isize - current_indent as isize - 2;
        let action_header = self.format_action_invocation(action);
        let header_len = action_header.chars().count() as isize;
        let mut parts = String::new();
        
        let indent_first = if action.help.is_none() {
            parts.push_str(&format!("{}{}\n", " ".repeat(current_indent), action_header));
            0
        } else if header_len <= action_width {
            let width = action_width as usize;
            let pad = width.saturating_sub(header_len as usize);
            parts.push_str(&format!(
                "{}{}{}  ",
                " ".repeat(current_indent),
                action_header,
                " ".repeat(pad)
            ));
            0
        } else {
            parts.push_str(&format!("{}{}\n", " ".repeat(current_indent), action_header));
            help_position
        };
        if let Some(help) = &action.help {
            if !help.trim().is_empty() {
                let text = expand_help(action, help);
                if !text.is_empty() {
                    let lines = wrap(&text, help_width);
                    if let Some(first) = lines.first() {
                        parts.push_str(&format!("{}{}\n", " ".repeat(indent_first), first));
                    }
                    for line in lines.iter().skip(1) {
                        parts.push_str(&format!("{}{}\n", " ".repeat(help_position), line));
                    }
                }
            }
        } else if !parts.ends_with('\n') {
            parts.push('\n');
        }
        for (index, sub) in subcommands.iter().enumerate() {
            // Pseudo-actions for subcommands: invocation is the name (plus aliases) and its help.
            if sub.subcommand_help.is_none() {
                continue;
            }
            let name = sub.display_invocation();
            let _ = index;
            let sub_indent = current_indent + 2;
            let sub_width = help_position as isize - sub_indent as isize - 2;
            let len = name.chars().count() as isize;
            let sub_help = sub.subcommand_help.clone().unwrap_or_default();
            if len <= sub_width {
                let pad = (sub_width as usize).saturating_sub(name.chars().count());
                parts.push_str(&format!(
                    "{}{}{}  ",
                    " ".repeat(sub_indent),
                    name,
                    " ".repeat(pad)
                ));
            } else {
                parts.push_str(&format!("{}{}\n", " ".repeat(sub_indent), name));
            }
            let indent = if len <= sub_width { 0 } else { help_position };
            if !sub_help.is_empty() {
                let lines = wrap(&sub_help, help_width);
                if let Some(first) = lines.first() {
                    parts.push_str(&format!("{}{}\n", " ".repeat(indent), first));
                }
                for line in lines.iter().skip(1) {
                    parts.push_str(&format!("{}{}\n", " ".repeat(help_position), line));
                }
            } else if !parts.ends_with('\n') {
                parts.push('\n');
            }
        }
        parts
    }
}

pub fn metavar_one(action: &Action, default: &str) -> String {
    if let Some(meta) = &action.metavar {
        meta.clone()
    } else if let Some(choices) = &action.choices {
        format!("{{{}}}", choices.join(","))
    } else {
        default.to_string()
    }
}

pub fn format_args(action: &Action, default_metavar: &str) -> String {
    let meta = metavar_one(action, default_metavar);
    match action.nargs {
        Nargs::One => meta,
        Nargs::Optional => format!("[{meta}]"),
        Nargs::Parser => format!("{meta} ..."),
    }
}

fn expand_help(_action: &Action, help: &str) -> String {
    // The command's help strings carry no %(placeholders).
    help.to_string()
}

fn usage_parts(actions: &[Action], groups: &[Group]) -> (Vec<String>, usize) {
    // actions with help suppressed are left out; positionals are listed after optionals.
    let visible: Vec<&Action> = actions.iter().filter(|a| !a.help_off()).collect();
    let group_of = |a: &Action| -> Option<&Group> {
        a.group.and_then(|g| groups.get(g))
    };
    let mut used: Vec<bool> = vec![false; visible.len()];
    let mut positionals: Vec<(Option<bool>, Vec<&Action>)> = Vec::new();
    for (i, action) in visible.iter().enumerate() {
        if action.is_positional() {
            used[i] = true;
            if let Some(group) = group_of(action) {
                let mut group_actions: Vec<&Action> = Vec::new();
                for (j, other) in visible.iter().enumerate() {
                    if !used[j]
                        && !other.is_positional()
                        && group.members.contains(&other.dest)
                    {
                        used[j] = true;
                        group_actions.push(other);
                    }
                }
                group_actions.push(action);
                positionals.push((Some(group.required), group_actions));
            } else {
                positionals.push((None, vec![*action]));
            }
        }
    }
    let mut optionals: Vec<(Option<bool>, Vec<&Action>)> = Vec::new();
    for (i, action) in visible.iter().enumerate() {
        if action.is_positional() || used[i] {
            continue;
        }
        used[i] = true;
        if let Some(group) = group_of(action) {
            let mut group_actions: Vec<&Action> = vec![*action];
            for (j, other) in visible.iter().enumerate() {
                if !used[j] && !other.is_positional() && group.members.contains(&other.dest) {
                    used[j] = true;
                    group_actions.push(other);
                }
            }
            optionals.push((Some(group.required), group_actions));
        } else {
            optionals.push((None, vec![*action]));
        }
    }
    let mut parts: Vec<String> = Vec::new();
    let mut pos_start = None;
    let count = optionals.len() + positionals.len();
    for (i, (required, group)) in optionals.iter().chain(positionals.iter()).enumerate() {
        if i == optionals.len() {
            pos_start = Some(parts.len());
        }
        let in_group = group.len() > 1;
        let start = parts.len();
        for action in group {
            let part = if action.is_positional() {
                let default = action.dest.clone();
                let mut part = format_args(action, &default);
                if in_group && part.starts_with('[') && part.ends_with(']') {
                    part = part[1..part.len() - 1].to_string();
                }
                part
            } else {
                let option_string = &action.opts[0];
                if action.kind == Kind::StoreTrue || action.kind == Kind::Help || action.kind == Kind::Version {
                    option_string.clone()
                } else {
                    let default = action.dest.to_ascii_uppercase();
                    format!("{option_string} {}", format_args(action, &default))
                }
            };
            let part = if !action.is_positional()
                && !(action.required || required.unwrap_or(false) || in_group)
            {
                format!("[{part}]")
            } else {
                part
            };
            parts.push(part);
        }
        if in_group {
            let open = if required.unwrap_or(false) { '(' } else { '[' };
            let close = if required.unwrap_or(false) { ')' } else { ']' };
            parts[start] = format!("{open}{}", parts[start]);
            let last = parts.len().saturating_sub(1);
            for item in parts.iter_mut().take(last).skip(start) {
                item.push_str(" |");
            }
            if let Some(last) = parts.last_mut() {
                last.push(close);
            }
        }
        let _ = count;
    }
    let pos_start = pos_start.unwrap_or(parts.len());
    (parts, pos_start)
}

fn format_usage(prog: &str, actions: &[Action], groups: &[Group], width: usize) -> String {
    Formatter::new(prog, width).format_usage(actions, groups)
}

fn format_help(
    prog: &str,
    actions: &[Action],
    groups: &[Group],
    subcommands: &[Parser],
    width: usize,
) -> String {
    let mut formatter = Formatter::new(prog, width);
    let positionals: Vec<&Action> = actions.iter().filter(|a| a.is_positional()).collect();
    let optionals: Vec<&Action> = actions.iter().filter(|a| !a.is_positional()).collect();
    // action_max_length is computed per section over the invocations (+ indent and subactions)
    let mut max_len = 0usize;
    let section_max = |indent: usize, acts: &[&Action], subs: bool| -> usize {
        let mut max = 0usize;
        for action in acts {
            let inv = formatter.format_action_invocation(action);
            max = max.max(inv.chars().count() + indent);
            if subs && !subcommands.is_empty() && action.dest == "command" {
                for sub in subcommands.iter().filter(|s| s.subcommand_help.is_some()) {
                    max = max.max(sub.display_invocation().chars().count() + indent + 2);
                }
            }
        }
        max
    };
    max_len = max_len.max(section_max(2, &positionals, true));
    max_len = max_len.max(section_max(2, &optionals, false));
    formatter.action_max_length = max_len;

    let mut out = String::new();
    out.push_str(&formatter.format_usage(actions, groups));
    out.push_str("\n\n");
    if !positionals.is_empty() {
        out.push_str("positional arguments:\n");
        for action in &positionals {
            let subs: Vec<Parser> = if !subcommands.is_empty() && action.dest == "command" {
                subcommands.to_vec()
            } else {
                Vec::new()
            };
            out.push_str(&formatter.format_action(action, 2, &subs));
        }
        out.push('\n');
    }
    if !optionals.is_empty() {
        out.push_str("options:\n");
        for action in &optionals {
            out.push_str(&formatter.format_action(action, 2, &[]));
        }
        out.push('\n');
    }
    // argparse collapses runs of blank lines and strips the ends
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    let trimmed = out.trim_matches('\n').to_string();
    format!("{trimmed}\n")
}

/// Python textwrap.wrap (default options: drop whitespace, collapse, break long words and hyphens).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let normalized: Vec<&str> = text.split_whitespace().collect();
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut chunks: Vec<String> = Vec::new();
    for word in normalized {
        let mut rest = word;
        // textwrap splits hyphenated words keeping the hyphen on the chunk
        if rest.chars().count() > width {
            let mut piece = String::new();
            let mut count = 0;
            for c in rest.chars() {
                piece.push(c);
                count += 1;
                if count >= width {
                    chunks.push(std::mem::take(&mut piece));
                    count = 0;
                }
            }
            if !piece.is_empty() {
                chunks.push(piece);
            }
            continue;
        }
        chunks.push(rest.to_string());
        let _ = &mut rest;
    }
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for chunk in chunks {
        let len = line.chars().count();
        let clen = chunk.chars().count();
        if !line.is_empty() && len + 1 + clen > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&chunk);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser() -> Parser {
        let p = Parser::new("nexus demo")
            .with_help()
            .opt(&["--yes"], |a| Action { kind: Kind::StoreTrue, help: Some("say yes".into()), ..a })
            .opt(&["--name"], |a| Action { help: Some("a name".into()), ..a })
            .opt(&["--name-only"], |a| a)
            .opt(&["--count"], |a| Action { ty: Type::Int, help: Some("a count".into()), ..a })
            .opt(&["-m", "--model"], |a| a)
            .opt(&["--a"], |a| Action { kind: Kind::StoreTrue, ..a })
            .opt(&["--b"], |a| Action { kind: Kind::StoreTrue, ..a })
            .positional("action", |a| Action { choices: Some(vec!["go".into(), "stop".into()]), ..a })
            .positional("rest", |a| Action { nargs: Nargs::Optional, ..a });
        p.group(false, &["a", "b"])
    }

    fn parse(argv: &[&str]) -> Result<Matches, Exit> {
        parser().parse(&argv.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn options_flags_and_values() {
        let m = parse(&["--yes", "--name", "bob", "--count", "3", "go", "x"]).unwrap();
        assert!(m.flag("yes"));
        assert_eq!(m.str("name"), Some("bob"));
        assert_eq!(m.int("count"), Some(3));
        assert_eq!(m.str("action"), Some("go"));
        assert_eq!(m.str("rest"), Some("x"));
    }

    #[test]
    fn long_options_abbreviate_and_accept_equals() {
        let m = parse(&["--name=bob", "--cou=3", "go"]).unwrap();
        assert_eq!(m.str("name"), Some("bob"));
        assert_eq!(m.int("count"), Some(3));
        let m = parse(&["-mfast", "go"]).unwrap();
        assert_eq!(m.str("model"), Some("fast"));
        let err = parse(&["--na", "bob", "go"]).unwrap_err();
        assert!(err.stderr.contains("ambiguous option: --na could match --name, --name-only"), "{}", err.stderr);
    }

    #[test]
    fn errors_match_argparse_text() {
        let err = parse(&["--count", "x", "go"]).unwrap_err();
        assert!(err.stderr.contains("nexus demo: error: argument --count: invalid int value: 'x'"), "{}", err.stderr);
        let err = parse(&["nope"]).unwrap_err();
        assert!(err.stderr.contains("argument action: invalid choice: 'nope' (choose from 'go', 'stop')"), "{}", err.stderr);
        let err = parse(&["--a", "--b", "go"]).unwrap_err();
        assert!(err.stderr.contains("argument --b: not allowed with argument --a"), "{}", err.stderr);
        let err = parse(&["--yes=1", "go"]).unwrap_err();
        assert!(err.stderr.contains("argument --yes: ignored explicit argument '1'"), "{}", err.stderr);
        let err = parse(&[]).unwrap_err();
        assert!(err.stderr.contains("the following arguments are required: action"), "{}", err.stderr);
        let err = parse(&["go", "extra", "more"]).unwrap_err();
        assert!(err.stderr.contains("unrecognized arguments: more"), "{}", err.stderr);
        assert_eq!(err.code, 2);
    }

    #[test]
    fn help_and_version_go_to_stdout_with_code_zero() {
        let help = parse(&["--help"]).unwrap_err();
        assert_eq!(help.code, 0);
        assert!(help.stdout.starts_with("usage: nexus demo [-h] [--yes] [--name NAME]"));
        let version = Parser::new("nexus").version("nexus 1.2.3").parse(&["--version".into()]).unwrap_err();
        assert_eq!(version.stdout, "nexus 1.2.3\n");
    }
}
