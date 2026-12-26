//! Command line for Nexus Core (`cli.py`).
//!
//! Local commands (no daemon): `login`, `logout`, `status`, `models`, `serve`, `daemon start|stop|restart|status`.
//!
//! `manager` is a typed chat with the Manager (docs/manager.md): it holds the call like a client, prints the
//! Manager's sentences and cards, and answers navigation requests as a client with no screen.
//!
//! Daemon clients (they start the daemon if it is not running and talk to it over `/api/*`): `project`,
//! `session`, `workspace`, `run`, `chat`. They render the daemon's event stream.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::argparse::{Action, Kind, Matches, Nargs, Parser, Type, py_repr};
use crate::client::Client;
use crate::error::{Error, Result};
use crate::flows::{self, OpenArgs};
use crate::render::{BOLD, CYAN, DIM, GREEN, RED, RESET, Renderer, YELLOW};

pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

// -- small formatting helpers --------------------------------------------------

fn left(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - len))
    }
}

fn right(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.to_string()
    } else {
        format!("{}{text}", " ".repeat(width - len))
    }
}

fn display(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn field_or_null(value: &Value, key: &str) -> String {
    value.get(key).map(display).unwrap_or_else(|| "None".into())
}

fn repr_value(value: &Value) -> String {
    match value {
        Value::String(s) => py_repr(s),
        other => display(other),
    }
}

/// Python's `format(value, ".{precision}g")`.
fn py_g(value: f64, precision: usize) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let exp = value.abs().log10().floor() as i32;
    let precision = precision.max(1) as i32;
    if exp < -4 || exp >= precision {
        let text = format!("{:.*e}", (precision - 1).max(0) as usize, value);
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let mantissa = trim_zeros(mantissa);
        let exp_value: i32 = exponent.parse().unwrap_or(0);
        let sign = if exp_value < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exp_value.abs())
    } else {
        let decimals = (precision - 1 - exp).max(0) as usize;
        trim_zeros(&format!("{value:.decimals$}"))
    }
}

fn trim_zeros(text: &str) -> String {
    if !text.contains('.') {
        return text.to_string();
    }
    let trimmed = text.trim_end_matches('0');
    let trimmed = trimmed.trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" {
        "0".into()
    } else {
        trimmed.to_string()
    }
}

fn tokens_text(value: Option<i64>) -> String {
    let Some(number) = value else { return "?".into() };
    if number >= 1_000_000 {
        format!("{}M", py_g(number as f64 / 1_000_000.0, 3))
    } else {
        format!("{:.0}k", number as f64 / 1000.0)
    }
}

fn price_text(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("${}", py_g(v, 6)),
        None => "?".into(),
    }
}

fn pretty(value: &Value) -> String {
    nx_base::json::py_dumps(value, &nx_base::json::PyOptions::default().indented(2))
}

fn open_url(url: &str) -> bool {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

// -- parser --------------------------------------------------------------------

fn provider_ids() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let extras: Vec<nx_llm::accounts::Account> = match nx_base::paths::home() {
        Ok(_) => nx_llm::providers::table().iter().flat_map(|p| nx_llm::hub::extras(p.id)).collect(),
        Err(_) => Vec::new(),
    };
    for provider in nx_llm::providers::table() {
        out.push(provider.id.to_string());
        for account in extras.iter().filter(|a| a.base == provider.id) {
            out.push(account.id.clone());
        }
    }
    out
}

fn help_action() -> Action {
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
    }
}

fn sub_parser(prog: &str) -> Parser {
    let mut p = Parser::new(prog);
    p.actions.push(help_action());
    p
}

fn choice_positional(dest: &str, choices: &[&str], help: Option<&str>) -> Action {
    Action {
        opts: Vec::new(),
        dest: dest.into(),
        nargs: Nargs::One,
        metavar: None,
        choices: Some(choices.iter().map(|c| c.to_string()).collect()),
        help: help.map(str::to_string),
        kind: Kind::Store,
        required: false,
        ty: Type::Str,
        group: None,
        version: None,
        range_choices: None,
    }
}

fn optional_positional(dest: &str, choices: Option<&[&str]>, help: Option<&str>) -> Action {
    Action {
        opts: Vec::new(),
        dest: dest.into(),
        nargs: Nargs::Optional,
        metavar: None,
        choices: choices.map(|c| c.iter().map(|s| s.to_string()).collect()),
        help: help.map(str::to_string),
        kind: Kind::Store,
        required: false,
        ty: Type::Str,
        group: None,
        version: None,
        range_choices: None,
    }
}

fn value_opt(opts: &[&str], help: Option<&str>) -> Action {
    Action {
        opts: opts.iter().map(|s| s.to_string()).collect(),
        dest: opts
            .iter()
            .find(|o| o.starts_with("--"))
            .map(|o| o[2..].replace('-', "_"))
            .unwrap_or_else(|| opts[0].trim_start_matches('-').to_string()),
        nargs: Nargs::One,
        metavar: None,
        choices: None,
        help: help.map(str::to_string),
        kind: Kind::Store,
        required: false,
        ty: Type::Str,
        group: None,
        version: None,
        range_choices: None,
    }
}

fn flag_opt(opts: &[&str], help: Option<&str>) -> Action {
    Action {
        opts: opts.iter().map(|s| s.to_string()).collect(),
        dest: opts
            .iter()
            .find(|o| o.starts_with("--"))
            .map(|o| o[2..].replace('-', "_"))
            .unwrap_or_else(|| opts[0].trim_start_matches('-').to_string()),
        nargs: Nargs::One,
        metavar: None,
        choices: None,
        help: help.map(str::to_string),
        kind: Kind::StoreTrue,
        required: false,
        ty: Type::Str,
        group: None,
        version: None,
        range_choices: None,
    }
}

fn with(mut action: Action, f: impl FnOnce(&mut Action)) -> Action {
    f(&mut action);
    action
}

fn choice_list(choices: &[&str]) -> Option<Vec<String>> {
    Some(choices.iter().map(|s| s.to_string()).collect())
}

pub fn build_parser() -> Parser {
    let providers = provider_ids();
    let mut root = sub_parser("nexus");
    root.actions.push(Action {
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
        version: Some(format!("nexus {}", version())),
        range_choices: None,
    });
    root.sub_dest = Some("command".into());

    let mut tui = sub_parser("nexus tui");
    tui.subcommand_help =
        Some("open the terminal client (also what plain `nexus` does); flags go to nexus-tui".into());
    root.subcommands.push(tui);

    let mut web = sub_parser("nexus web");
    web.subcommand_help = Some("serve the installed NSH web client".into());
    web.actions.push(with(value_opt(&["--port"], None), |a| {
        a.ty = Type::Int;
        a.metavar = Some("PORT".into());
        a.range_choices = Some((1, 65535));
    }));
    web.actions.push(with(value_opt(&["--allow-host"], Some("allow an additional Host header (repeatable)")), |a| {
        a.kind = Kind::Append;
        a.metavar = Some("HOST".into());
    }));
    web.actions.push(flag_opt(&["--open"], Some("open the browser")));
    root.subcommands.push(web);

    let mut config = sub_parser("nexus config");
    config.subcommand_help = Some("configuration utilities".into());
    config.actions.push(choice_positional("action", &["import-mcp"], None));
    config.actions.push(optional_positional("path", None, None).required_one());
    root.subcommands.push(config);

    let provider_choices: Vec<&str> = providers.iter().map(String::as_str).collect();
    let mut login = sub_parser("nexus login");
    login.subcommand_help = Some("sign in to a provider".into());
    login.actions.push(with(choice_positional("provider", &provider_choices, None), |a| {
        a.nargs = Nargs::One;
    }));
    login.actions.push(value_opt(&["--method"], Some("browser | device | api_key (default: the provider's first)")));
    login.actions.push(flag_opt(&["--device"], Some("shorthand for --method device")));
    login
        .actions
        .push(flag_opt(&["--new"], Some("add another account of this provider and sign in to it")));
    login
        .actions
        .push(value_opt(&["--label"], Some("with --new: the account's name (default: e.g. \"Claude 2\")")));
    root.subcommands.push(login);

    let mut logout = sub_parser("nexus logout");
    logout.subcommand_help = Some("forget a provider's stored credentials".into());
    logout.actions.push(choice_positional("provider", &provider_choices, None));
    root.subcommands.push(logout);

    let mut status = sub_parser("nexus status");
    status.subcommand_help = Some("which providers are connected".into());
    root.subcommands.push(status);

    let mut migrate = sub_parser("nexus migrate");
    migrate.subcommand_help =
        Some("make ~/.nexus Nexus 0.10's home: move old Nexus aside, adopt ~/.nexus10".into());
    migrate.actions.push(flag_opt(&["--yes"], Some("do not ask for confirmation")));
    root.subcommands.push(migrate);

    let mut models = sub_parser("nexus models");
    models.subcommand_help = Some("models available on connected providers (models.dev)".into());
    models.actions.push(optional_positional("provider", Some(&provider_choices), None));
    models
        .actions
        .push(flag_opt(&["--all"], Some("also list providers that are not connected")));
    models
        .actions
        .push(flag_opt(&["--refresh"], Some("download the catalog now")));
    root.subcommands.push(models);

    let mut doctor = sub_parser("nexus doctor");
    doctor.subcommand_help =
        Some("check the install: daemon code, sign-ins, catalog, config, search, MCP, voice, rg".into());
    doctor.actions.push(flag_opt(&["--json"], Some("print the rows as JSON")));
    root.subcommands.push(doctor);

    let mut perf = sub_parser("nexus perf");
    perf.subcommand_help =
        Some("where time goes: Core request timings, event-loop stalls and the TUI's own timings".into());
    perf.actions
        .push(flag_opt(&["--json"], Some("print Core's report and the TUI lines as JSON")));
    perf.actions.push(with(value_opt(&["--top"], Some("rows per section")), |a| a.ty = Type::Int));
    root.subcommands.push(perf);

    let mut bench = sub_parser("nexus bench");
    bench.subcommand_help = Some(
        "performance benchmark: `fixture` writes a large synthetic database, `run` drives Core against it (plan 50)"
            .into(),
    );
    bench.actions.push(choice_positional("action", &["fixture", "run"], None));
    bench.actions.push(value_opt(&["--out"], Some("fixture: where to write the database (a manifest goes beside it)")));
    bench.actions.push(with(value_opt(&["--scale"], None), |a| a.choices = choice_list(&["small", "large"])));
    bench.actions.push(value_opt(
        &["--fixture"],
        Some("run: use this fixture database (copied; default: generate one in a scratch dir)"),
    ));
    bench.actions.push(with(
        value_opt(&["--seconds"], Some("run: length of the load phase (default 4 small, 20 large)")),
        |a| a.ty = Type::Float,
    ));
    bench.actions.push(with(value_opt(&["--seed"], None), |a| a.ty = Type::Int));
    bench
        .actions
        .push(flag_opt(&["--no-maintenance"], Some("run: leave Core's retention loop off")));
    bench.actions.push(flag_opt(&["--json"], Some("run: print the report as JSON")));
    bench.actions.push(flag_opt(&["--quiet"], Some("no progress on stderr")));
    root.subcommands.push(bench);

    let mut workers = sub_parser("nexus workers");
    workers.subcommand_help = Some("external worker CLI processes that outlived Nexus".into());
    workers.actions.push(choice_positional(
        "action",
        &["list", "clean"],
        Some("`clean` stops listed processes whose pid and start time still match"),
    ));
    root.subcommands.push(workers);

    let mut update = sub_parser("nexus update");
    update.subcommand_help =
        Some("update Nexus (a release, or a checkout from its upstream); --check only reports".into());
    update.actions.push(flag_opt(
        &["--check"],
        Some("report whether an update is available; change nothing"),
    ));
    update.actions.push(flag_opt(&["--json"], Some("print the release check as JSON; change nothing")));
    update
        .actions
        .push(flag_opt(&["--yes"], Some("do not ask for confirmation (for automation)")));
    root.subcommands.push(update);

    let mut serve = sub_parser("nexus serve");
    serve.subcommand_help = Some("run the daemon in the foreground".into());
    serve.actions.push(with(value_opt(&["--port"], None), |a| a.ty = Type::Int));
    serve.actions.push(value_opt(
        &["--host"],
        Some(
            "address to bind (default 0.0.0.0, or $NEXUS_HOST); serves without a token off loopback: trusted \
             networks only; use 127.0.0.1 for local-only access",
        ),
    ));
    root.subcommands.push(serve);

    let mut voice = sub_parser("nexus voice");
    voice.subcommand_help = Some("speech to text and text to speech".into());
    voice.actions.push(choice_positional(
        "action",
        &["init", "status"],
        Some("init installs the voice runtime; status shows the models"),
    ));
    root.subcommands.push(voice);

    let mut fire = sub_parser("nexus firecrawl");
    fire.subcommand_help = Some("the optional local Firecrawl behind the firecrawl tool".into());
    fire.actions.push(choice_positional(
        "action",
        &["init", "status"],
        Some("init builds and installs firecrawl-local with cargo; status shows whether it is installed"),
    ));
    root.subcommands.push(fire);

    let mut browser = sub_parser("nexus browser");
    browser.subcommand_help = Some("Nexus Browser, the browser the agent tools drive".into());
    browser.actions.push(choice_positional(
        "action",
        &["init", "status"],
        Some("init downloads and verifies the pinned browser; status shows whether it is installed"),
    ));
    browser.actions.push(with(
        value_opt(
            &["--engine"],
            Some(
                "init: install only this engine (default: CEF, falling back to Chrome for Testing when no engine \
                 build exists for this platform)",
            ),
        ),
        |a| a.choices = choice_list(&["cef", "chrome-for-testing"]),
    ));
    root.subcommands.push(browser);

    let mut search = sub_parser("nexus search");
    search.subcommand_help = Some("the local SearXNG behind web_search".into());
    search.actions.push(choice_positional("action", &["status", "start"], None));
    root.subcommands.push(search);

    let mut pair = sub_parser("nexus pair");
    pair.subcommand_help =
        Some("print the address, token and a QR code a phone uses to connect to this Core".into());
    pair.actions
        .push(flag_opt(&["--no-qr"], Some("print the link without the QR code")));
    pair.actions
        .push(flag_opt(&["--json"], Some("print the addresses and links as JSON")));
    root.subcommands.push(pair);

    let mut dmn = sub_parser("nexus daemon");
    dmn.subcommand_help = Some("start, stop, restart or check the background daemon".into());
    dmn.actions
        .push(choice_positional("action", &["start", "stop", "restart", "status"], None));
    root.subcommands.push(dmn);

    let mut project = sub_parser("nexus project");
    project.subcommand_help = Some("projects (a project is a directory)".into());
    project.actions.push(choice_positional("action", &["list", "open"], None));
    project.actions.push(optional_positional("path", None, None));
    root.subcommands.push(project);

    let mut mcp = sub_parser("nexus mcp");
    mcp.subcommand_help =
        Some("MCP servers: list, add a remote one, remove, sign in (OAuth), restart".into());
    mcp.actions.push(choice_positional(
        "action",
        &["list", "add", "remove", "login", "logout", "restart"],
        None,
    ));
    mcp.actions.push(optional_positional("name", None, None));
    mcp.actions.push(optional_positional("url", None, Some("add: the server's https:// address")));
    mcp.actions.push(with(
        value_opt(
            &["--header"],
            Some("add: a request header; write secrets as ${env:VAR} (repeatable)"),
        ),
        |a| {
            a.kind = Kind::Append;
            a.metavar = Some("'NAME: VALUE'".into());
        },
    ));
    mcp.actions.push(with(
        value_opt(&["--transport"], Some("add: default is inferred from the address")),
        |a| a.choices = choice_list(&["http", "sse"]),
    ));
    mcp.actions.push(flag_opt(
        &["--no-oauth"],
        Some("add: never sign in through OAuth (use --header for a token)"),
    ));
    mcp.actions.push(value_opt(
        &["--client-id"],
        Some("add: a pre-registered OAuth client, for servers without dynamic registration"),
    ));
    mcp.actions.push(value_opt(&["--client-secret"], Some("add: with --client-id; write it as ${env:VAR}")));
    mcp.actions.push(value_opt(&["--scope"], Some("add: OAuth scopes to ask for")));
    mcp.actions
        .push(flag_opt(&["--project"], Some("the project's .mcp.json instead of ~/.nexus/config.toml")));
    mcp.actions.push(value_opt(&["--workspace"], Some("with --project: the project directory")));
    mcp.actions
        .push(flag_opt(&["--no-open"], Some("login: print the link without opening a browser")));
    root.subcommands.push(mcp);

    let mut agents_cmd = sub_parser("nexus agents");
    agents_cmd.subcommand_help = Some("manage agent files".into());
    agents_cmd.actions.push(choice_positional(
        "action",
        &["reinit"],
        Some("reinit removes global copies of built-in agents from <home>/agents (backed up), so the built-ins apply"),
    ));
    root.subcommands.push(agents_cmd);

    let mut agent = sub_parser("nexus agent");
    agent.subcommand_help = Some("agents available in the current project, or one agent's prompt".into());
    agent.actions.push(optional_positional("name", None, None));
    agent.actions.push(value_opt(&["--workspace"], None));
    root.subcommands.push(agent);

    let mut session = sub_parser("nexus session").alias("sessions");
    session.subcommand_help =
        Some("sessions of the current project; `sessions inspector` opens the web inspector".into());
    session.actions.push(choice_positional(
        "action",
        &["list", "show", "rm", "export", "continue", "archive", "unarchive", "inspector"],
        None,
    ));
    session.actions.push(optional_positional("id", None, None));
    session.actions.push(flag_opt(&["--all"], Some("sessions of every project")));
    // mutually exclusive group
    session.actions.push(flag_opt(&["--archived-only"], Some("list only archived trees")));
    session.actions.push(flag_opt(
        &["--include-archived"],
        Some("include archived and unarchived trees"),
    ));
    let group_index = 0;
    for action in &mut session.actions {
        if action.dest == "archived_only" || action.dest == "include_archived" {
            action.group = Some(group_index);
        }
    }
    session.groups.push(crate::argparse::Group {
        required: false,
        members: vec!["archived_only".into(), "include_archived".into()],
    });
    session.actions.push(value_opt(&["--workspace"], None));
    session.actions.push(flag_opt(
        &["--no-open"],
        Some("inspector: print the URL instead of opening a browser"),
    ));
    session.actions.push(with(
        value_opt(&["--format"], Some("export: markdown transcript or structured JSON")),
        |a| a.choices = choice_list(&["markdown", "json"]),
    ));
    session.actions.push(with(
        value_opt(
            &["--scope"],
            Some("export: just this session (default), or it and its descendants"),
        ),
        |a| a.choices = choice_list(&["session", "tree"]),
    ));
    session.actions.push(value_opt(
        &["--output", "-o"],
        Some("export: write here instead of stdout; '-' means stdout"),
    ));
    session.actions.push(flag_opt(&["--force"], Some("export: overwrite an existing output file")));
    session.actions.push(flag_opt(
        &["--wire"],
        Some("continue: print the raw request and every provider event"),
    ));
    session
        .actions
        .push(value_opt(&["--wire-file"], Some("continue: append wire traffic to this JSONL file")));
    root.subcommands.push(session);

    let mut manager = sub_parser("nexus manager");
    manager.subcommand_help =
        Some("typed chat with the Manager, which sees all sessions (docs/manager.md)".into());
    manager.actions.push(optional_positional(
        "action",
        Some(&["chat", "episodes", "audit"]),
        Some("chat (default), episodes (its past conversations, for the inspector), audit (what it did)"),
    ));
    manager.actions.push(optional_positional(
        "text",
        None,
        Some("chat: send this one line, print the answer, and exit"),
    ));
    manager
        .actions
        .push(with(value_opt(&["--limit"], Some("audit: how many rows")), |a| a.ty = Type::Int));
    root.subcommands.push(manager);

    let mut workspace = sub_parser("nexus workspace");
    workspace.subcommand_help = Some("workspace controls through the API: expose, directory, worktrees".into());
    workspace.actions.push(choice_positional(
        "action",
        &["expose", "directory", "list", "create", "delete"],
        None,
    ));
    workspace.actions.push(optional_positional(
        "argument",
        None,
        Some("directory (directory) or worktree path (create/delete)"),
    ));
    workspace.actions.push(with(
        value_opt(&["--session"], Some("the session to change")),
        |a| a.required = true,
    ));
    workspace.actions.push(value_opt(&["--branch"], Some("create: reuse or create this branch")));
    workspace.actions.push(value_opt(
        &["--base"],
        Some("create: commit or branch to start a new branch from"),
    ));
    workspace.actions.push(flag_opt(&["--json"], Some("print the API JSON")));
    root.subcommands.push(workspace);

    for name in ["chat", "run"] {
        let mut cmd = sub_parser(&format!("nexus {name}"));
        if name == "run" {
            cmd.actions.push(optional_positional("prompt", None, None).required_one());
        }
        cmd.actions
            .push(value_opt(&["--agent"], Some("agent for the session (default: build; see `nexus agent`)")));
        cmd.actions.push(value_opt(
            &["-m", "--model"],
            Some("provider/model; overrides the agent's preference (see `nexus models`)"),
        ));
        cmd.actions.push(value_opt(
            &["--effort"],
            Some("reasoning effort for the session, e.g. low | high (see `nexus models`); '' clears it"),
        ));
        cmd.actions.push(with(
            value_opt(
                &["--disable"],
                Some("comma-separated tools to switch off for the session, e.g. bash,write; '' turns all back on"),
            ),
            |a| a.metavar = Some("TOOLS".into()),
        ));
        cmd.actions.push(value_opt(&["--session"], Some("continue this session id")));
        cmd.actions.push(with(
            flag_opt(&["-c", "--continue"], Some("continue the project's latest session")),
            |a| a.dest = "cont".into(),
        ));
        cmd.actions.push(value_opt(&["--workspace"], Some("the project directory")));
        cmd.actions.push(flag_opt(
            &["--wire"],
            Some("print the raw request and every provider event"),
        ));
        cmd.actions.push(value_opt(&["--wire-file"], Some("append wire traffic to this JSONL file")));
        cmd.actions
            .push(flag_opt(&["--yes"], Some("set the session to run bash/edit/write without asking")));
        root.subcommands.push(cmd);
    }

    let mut db = sub_parser("nexus db");
    db.subcommand_help = Some("offline database maintenance (daemon must be stopped)".into());
    db.actions.push(choice_positional("action", &["compact"], None));
    db.actions.push(flag_opt(
        &["--apply"],
        Some("back up, compact and atomically replace; default is dry-run"),
    ));
    db.actions
        .push(value_opt(&["--path"], Some("database path; defaults to the Nexus home database")));
    root.subcommands.push(db);

    // Register every subcommand as a choice of the root positional "command".
    let mut action = crate::argparse::Action::new_positional("command");
    action.nargs = Nargs::Parser;
    action.choices = Some(root.subcommands.iter().flat_map(|p| p.choice_names()).collect());
    root.actions.push(action);
    root
}

trait RequiredOne {
    fn required_one(self) -> Action;
}

impl RequiredOne for Action {
    fn required_one(mut self) -> Action {
        self.nargs = Nargs::One;
        self
    }
}

// -- main ----------------------------------------------------------------------

pub fn main(argv: Vec<String>) -> i32 {
    if argv.is_empty() || argv[0] == "tui" {
        return crate::entry::launch_tui(&argv[1..]);
    }
    let parser = build_parser();
    let matches = match parser.parse(&argv) {
        Ok(matches) => matches,
        Err(exit) => {
            print_exit(exit.code, &exit.stdout, &exit.stderr);
            return exit.code;
        }
    };
    let command = matches.string("command").unwrap_or_default();
    let Some((sub_parser, args)) = matches.sub() else {
        print_exit(2, "", &parser.fail("the following arguments are required: command").stderr);
        return 2;
    };
    let canonical = sub_parser.short_name();
    let result = dispatch(&canonical, &command, args, &parser, sub_parser);
    match result {
        Ok(code) => code,
        Err(Error::Expected(message)) => {
            eprintln!("{RED}{message}{RESET}");
            1
        }
        Err(Error::Plain(message)) => {
            eprintln!("{message}");
            1
        }
        Err(Error::Exit(code, message)) => {
            if !message.is_empty() {
                eprintln!("{message}");
            }
            code
        }
        Err(Error::ArgExit { code, stdout, stderr }) => {
            print_exit(code, &stdout, &stderr);
            code
        }
    }
}

fn print_exit(code: i32, stdout: &str, stderr: &str) {
    use std::io::Write;
    let _ = code;
    if !stdout.is_empty() {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(stdout.as_bytes());
        let _ = out.flush();
    }
    if !stderr.is_empty() {
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(stderr.as_bytes());
        let _ = err.flush();
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::Expected(e.to_string()))
}

fn dispatch(command: &str, typed: &str, args: &Matches, parser: &Parser, sub_parser: &Parser) -> Result<i32> {
    match command {
        "web" => {
            crate::daemon::ensure()?;
            let port = args.int("port").and_then(|port| u16::try_from(port).ok());
            nx_server::web::run(port, &args.list("allow_host"), args.flag("open")).map_err(Error::Expected)
        }
        "db" => cmd_db(args),
        "config" => cmd_config(args),
        "migrate" => cmd_migrate(args),
        "daemon" => cmd_daemon(args),
        "agents" => cmd_agents(),
        "workers" => cmd_workers(args),
        "pair" => cmd_pair(args),
        "serve" => crate::daemon::serve(
            args.int("port").and_then(|p| u16::try_from(p).ok()),
            args.str("host"),
        )
        .map(|_| 0),
        "login" => runtime()?.block_on(cmd_login(args)),
        "logout" => cmd_logout(args),
        "status" => cmd_status(),
        "models" => runtime()?.block_on(cmd_models(args)),
        "doctor" => runtime()?.block_on(cmd_doctor(args)),
        "perf" => runtime()?.block_on(cmd_perf(args)),
        "bench" => cmd_bench(args, sub_parser),
        "update" => runtime()?.block_on(crate::update::run(
            &version(),
            args.flag("check"),
            args.flag("json"),
            args.flag("yes"),
        )),
        "voice" => runtime()?.block_on(cmd_voice(args)),
        "firecrawl" => runtime()?.block_on(cmd_firecrawl(args)),
        "browser" => runtime()?.block_on(cmd_browser(args)),
        "search" => runtime()?.block_on(cmd_search(args)),
        "agent" => runtime()?.block_on(cmd_agent(args)),
        "project" => runtime()?.block_on(cmd_project(args)),
        "mcp" => runtime()?.block_on(cmd_mcp(args)),
        "session" => {
            let action = args.str("action").unwrap_or("");
            if matches!(action, "show" | "rm" | "export" | "continue" | "archive" | "unarchive")
                && args.str("id").is_none_or(|s| s.is_empty())
            {
                return Err(Error::ArgExit {
                    code: 2,
                    stdout: String::new(),
                    stderr: sub_parser.fail(&format!("session {action} needs an id")).stderr,
                });
            }
            if action == "inspector" {
                return cmd_inspector(args);
            }
            runtime()?.block_on(cmd_session(args))
        }
        "workspace" => runtime()?.block_on(cmd_workspace(args)),
        "manager" => runtime()?.block_on(cmd_manager(args)),
        "chat" | "run" => runtime()?.block_on(cmd_chat(args, command == "chat")),
        _ => {
            let _ = (typed, parser);
            Err(Error::Expected(format!("unknown command {command}")))
        }
    }
}

// -- local commands ------------------------------------------------------------

fn stdin_is_tty() -> bool {
    unsafe { libc::isatty(0) == 1 }
}

fn confirm_prompt(prompt: &str) -> Option<bool> {
    use std::io::Write;
    {
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{prompt}");
        let _ = out.flush();
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok()?;
    let answer = line.trim().to_lowercase();
    Some(answer == "y" || answer == "yes")
}

fn cmd_migrate(args: &Matches) -> Result<i32> {
    let yes = args.flag("yes");
    let mut printed = false;
    let result = crate::migrate::migrate(|plan| {
        println!("{}", crate::migrate::describe(plan));
        printed = true;
        if yes {
            return Ok(true);
        }
        if !stdin_is_tty() {
            return Err(Error::expected("confirmation needs a terminal; pass --yes to proceed"));
        }
        Ok(confirm_prompt("Proceed? [y/N] ").unwrap_or(false))
    });
    let _ = printed;
    let done = result?;
    if !done.needed() {
        println!("{} is already set up for Nexus 0.10.", done.target.display());
        return Ok(0);
    }
    println!("Done. Nexus 0.10 now uses {}.", done.target.display());
    if let Some(aside_to) = &done.aside_to {
        println!("Old Nexus's data is kept at {}.", aside_to.display());
    }
    Ok(0)
}

fn cmd_config(args: &Matches) -> Result<i32> {
    let path = args.str("path").unwrap_or("");
    let names = nx_config::config::import_mcp(Path::new(path), None)?;
    println!("Imported {} MCP server(s): {}", names.len(), names.join(", "));
    Ok(0)
}

fn cmd_db(args: &Matches) -> Result<i32> {
    let home = nx_base::paths::home()?;
    let path = match args.str("path").filter(|s| !s.is_empty()) {
        Some(p) => nx_base::paths::expand_user(p),
        None => home.join("nexus.db"),
    };
    let apply = args.flag("apply");
    let default_path = home.join("nexus.db");
    let resolved = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if apply && resolved(&path) == resolved(&default_path) && crate::daemon::registered_pid().is_some() {
        return Err(Error::expected("stop the daemon before running nexus db compact --apply"));
    }
    let result = nx_store::db_maintenance::compact_database(&path, apply)
        .map_err(|e| Error::expected(e.to_string()))?;
    println!("{}", pretty(&result));
    Ok(0)
}

fn cmd_agents() -> Result<i32> {
    let target = nx_base::paths::home()?.join("agents");
    let (names, backup) = nx_config::agent_overrides::reinit().map_err(|e| Error::expected(e.to_string()))?;
    if names.is_empty() {
        println!(
            "no global copies of built-in agents in {}; the built-ins are in use",
            target.display()
        );
        return Ok(0);
    }
    println!(
        "removed {} global copies of built-in agents ({}); moved to {}",
        names.len(),
        names.join(", "),
        backup.map(|b| b.display().to_string()).unwrap_or_default()
    );
    Ok(0)
}

fn cmd_daemon(args: &Matches) -> Result<i32> {
    let action = args.str("action").unwrap_or("");
    match action {
        "start" => {
            let found = crate::daemon::ensure()?;
            println!("running at {} (pid {})", field(&found, "url"), field_or_null(&found, "pid"));
            let host = crate::daemon::host(None);
            if !crate::daemon::is_loopback(&host) {
                println!(
                    "the network reaches it at http://<this machine>:{} without a token ({host}); only on a trusted \
                     LAN or Tailscale network",
                    crate::daemon::port_value()?
                );
            }
        }
        "stop" => println!("{}", if crate::daemon::stop() { "stopped" } else { "not running" }),
        "restart" => {
            crate::daemon::stop();
            let found = crate::daemon::start()?;
            println!("restarted; running at {} (pid {})", field(&found, "url"), field_or_null(&found, "pid"));
        }
        _ => match crate::daemon::discover() {
            Some(found) => println!(
                "running at {} (pid {}) · logs {}",
                field(&found, "url"),
                field_or_null(&found, "pid"),
                crate::daemon::log_path()?.display()
            ),
            None => match crate::daemon::port_conflict()? {
                Some(conflict) => println!("not running · {conflict}"),
                None => println!("not running"),
            },
        },
    }
    Ok(0)
}

fn cmd_pair(args: &Matches) -> Result<i32> {
    let info = crate::pair::pairing()?;
    if args.flag("json") {
        println!("{}", pretty(&info));
    } else {
        println!("{}", crate::pair::render(&info, !args.flag("no_qr"))?);
    }
    Ok(0)
}

fn cmd_workers(args: &Matches) -> Result<i32> {
    let home = nx_base::paths::home()?;
    let records = nx_workers::records::Records::new(home);
    let found = records.orphans();
    for record_map in &found {
        let record = Value::Object(record_map.clone());
        let stopped = if args.str("action") == Some("clean") {
            Some(nx_workers::records::terminate(record_map))
        } else {
            None
        };
        let directory = record
            .get("directory")
            .map(display)
            .unwrap_or_else(|| "?".into());
        println!(
            "{} pid {} started {} in {directory}{}",
            field_or_null(&record, "provider"),
            field_or_null(&record, "pid"),
            field_or_null(&record, "started"),
            match stopped {
                None => String::new(),
                Some(true) => " stopped".into(),
                Some(false) => " not stopped (identity changed)".into(),
            }
        );
        if stopped == Some(true)
            && let Some(sid) = record.get("session_id").and_then(Value::as_str) {
                records.clear(sid);
            }
    }
    if found.is_empty() {
        println!("no external worker processes are running outside Nexus");
    }
    Ok(0)
}

// -- provider commands ---------------------------------------------------------

fn emit_prompt(message: String) {
    println!("{message}");
}

async fn sign_in(args: &Matches, provider: &str) -> Result<()> {
    let auth = nx_llm::hub::sign_in(provider)?;
    let method = if args.flag("device") {
        "device".to_string()
    } else {
        match args.str("method") {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => auth.methods().first().copied().unwrap_or("").to_string(),
        }
    };
    if !auth.methods().contains(&method.as_str()) {
        return Err(Error::expected(format!(
            "{provider}: sign-in methods are {}",
            auth.methods().join(", ")
        )));
    }
    let notify: nx_llm::auth::Notify = Arc::new(emit_prompt);
    auth.login(&method, notify, None).await.map_err(|e| Error::expected(e.message))?;
    nx_llm::hub::forget(provider);
    if !nx_llm::auth::SIGN_IN_IDS.contains(&provider) {
        nx_llm::accounts::activate(provider)?;
    }
    Ok(())
}

async fn cmd_login(args: &Matches) -> Result<i32> {
    let provider = args.str("provider").unwrap_or("").to_string();
    let new = args.flag("new");
    let label = args.str("label").map(str::to_string);
    if label.is_some() && !new {
        return Err(Error::expected("--label goes with --new"));
    }
    if new {
        if !nx_llm::auth::SIGN_IN_IDS.contains(&provider.as_str()) {
            return Err(Error::expected(format!(
                "--new adds an account to a provider, not to {provider}"
            )));
        }
        let account = nx_llm::accounts::create(&provider, label.as_deref())?;
        println!("Adding {} ({}).", account.label, account.id);
        if let Err(exc) = sign_in(args, &account.id).await {
            let _ = nx_llm::accounts::drop_pending(&account.id);
            return Err(exc);
        }
        println!(
            "Logged in to {} ({}).",
            account.id,
            nx_llm::accounts::label_of(&account.id)?
        );
        return Ok(0);
    }
    sign_in(args, &provider).await?;
    println!("Logged in to {provider} ({}).", nx_llm::accounts::label_of(&provider)?);
    Ok(0)
}

fn cmd_logout(args: &Matches) -> Result<i32> {
    let provider = args.str("provider").unwrap_or("").to_string();
    nx_llm::hub::sign_out(&provider)?;
    let suffix = if nx_llm::auth::SIGN_IN_IDS.contains(&provider.as_str()) {
        String::new()
    } else {
        format!(" ({})", nx_llm::accounts::label_of(&provider)?)
    };
    println!("Logged out of {provider}{suffix}.");
    Ok(0)
}

fn dialect_name(dialect: &nx_llm::providers::Dialect) -> &'static str {
    use nx_llm::providers::Dialect;
    match dialect {
        Dialect::Responses(_) => "responses",
        Dialect::Chat(_) => "chat",
        Dialect::Messages => "messages",
        Dialect::Scripted => "scripted",
    }
}

fn cmd_status() -> Result<i32> {
    let live: std::collections::HashSet<String> = nx_llm::hub::connected(&[])?.into_iter().collect();
    let ids = provider_ids();
    let mut rows: Vec<(String, String, &'static nx_llm::providers::ProviderInfo)> = Vec::new();
    for pid in &ids {
        let base = nx_llm::accounts::base_of(pid)?;
        let info = nx_llm::providers::table().iter().find(|p| p.id == base);
        if let Some(info) = info {
            rows.push((pid.clone(), nx_llm::accounts::label_of(pid)?, info));
        }
    }
    let wide_id = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
    let wide_label = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0);
    let wide_dialect = nx_llm::providers::table()
        .iter()
        .map(|info| dialect_name(&info.dialect).chars().count())
        .max()
        .unwrap_or(0);
    for (pid, label, info) in &rows {
        let state = if live.contains(pid) {
            "connected".to_string()
        } else {
            format!("not connected (nexus login {pid})")
        };
        println!(
            "{}  {}  {}  {state}",
            left(pid, wide_id),
            left(label, wide_label),
            left(dialect_name(&info.dialect), wide_dialect)
        );
    }
    Ok(0)
}

async fn cmd_models(args: &Matches) -> Result<i32> {
    let (data, source) = nx_llm::catalog::load(args.flag("refresh"))
        .await
        .map_err(|e| Error::expected(e.0))?;
    println!("{DIM}catalog: {source} · {}{RESET}", nx_llm::catalog::CATALOG_URL);
    let live: std::collections::HashSet<String> = nx_llm::hub::connected(&[])?.into_iter().collect();
    let filter = args.str("provider").filter(|s| !s.is_empty());
    for pid in provider_ids() {
        if let Some(filter) = filter
            && pid != filter {
                continue;
            }
        let base = nx_llm::accounts::base_of(&pid)?;
        let Some(info) = nx_llm::providers::table().iter().find(|p| p.id == base) else { continue };
        let label = nx_llm::accounts::label_of(&pid)?;
        if !live.contains(&pid) && !args.flag("all") {
            println!("\n{BOLD}{pid}{RESET} {DIM}{label} · not connected (nexus login {pid}){RESET}");
            continue;
        }
        let models = nx_llm::catalog::list_models(&data, &pid, &[])
            .await
            .map_err(|e| Error::expected(e.message))?;
        let state = if live.contains(&pid) { "connected" } else { "not connected" };
        let from = if info.id == "opendesign" {
            "the OpenDesign API".to_string()
        } else {
            format!("models.dev/{}", info.catalog_id)
        };
        println!(
            "\n{BOLD}{pid}{RESET} {DIM}{label} · {state} · {} models from {from}{RESET}",
            models.len()
        );
        let width = models.iter().map(|m| m.id.chars().count()).max().unwrap_or(0);
        for m in &models {
            let efforts = if !m.efforts.is_empty() {
                m.efforts.join(" ")
            } else if m.reasoning {
                "yes".into()
            } else {
                "no".into()
            };
            println!(
                "  {}  {DIM}context{RESET} {}  {DIM}output{RESET} {}  {DIM}in/out{RESET} {}/{}  \
                 {DIM}reasoning{RESET} {efforts}  {DIM}{}{RESET}",
                left(&m.id, width),
                right(&tokens_text(m.context), 5),
                right(&tokens_text(m.max_output), 5),
                price_text(m.input_cost_f64()),
                price_text(m.output_cost_f64()),
                m.released.as_deref().unwrap_or("")
            );
        }
        if info.id == "codex" {
            println!(
                "  {YELLOW}Codex has no models.dev entry; this is the openai list filtered to reasoning gpt-* \
                 models.{RESET}"
            );
        }
    }
    Ok(0)
}

async fn cmd_doctor(args: &Matches) -> Result<i32> {
    let rows = crate::doctor::run().await;
    let as_json = args.flag("json");
    if as_json {
        let arr: Vec<Value> = rows.iter().cloned().map(Value::Object).collect();
        println!("{}", pretty(&Value::Array(arr)));
    } else {
        let marks = [
            ("ok", format!("{GREEN}ok{RESET}  ")),
            ("warn", format!("{YELLOW}warn{RESET}")),
            ("fail", format!("{RED}FAIL{RESET}")),
        ];
        for row in &rows {
            let status = crate::doctor::row_status(row);
            let mark = marks
                .iter()
                .find(|(k, _)| *k == status)
                .map(|(_, m)| m.as_str())
                .unwrap_or("");
            println!(
                "{mark}  {} {}",
                left(crate::doctor::row_name(row), 14),
                crate::doctor::row_detail(row)
            );
        }
    }
    Ok(if rows.iter().any(|r| crate::doctor::row_status(r) == "fail") { 1 } else { 0 })
}

/// Core's `/api/debug/perf` next to the TUI's `logs/tui-perf.jsonl` (docs/api.md#performance). Starts nothing.
async fn cmd_perf(args: &Matches) -> Result<i32> {
    let found = tokio::task::spawn_blocking(crate::daemon::discover).await.map_err(|e| Error::expected(e.to_string()))?;
    let core = match found {
        None => None,
        Some(found) => {
            let client = Client::new(field(&found, "url"), field(&found, "token"));
            match client.get("/api/debug/perf", &[]).await {
                Ok(core) => Some(core),
                Err(error) => {
                    let error = flows::display_err(error);
                    eprintln!("{YELLOW}Core did not answer /api/debug/perf ({error}){RESET}");
                    None
                }
            }
        }
    };
    let tui = crate::perf::read_client_log(&nx_base::paths::home()?.join("logs").join("tui-perf.jsonl"), 2000);
    if args.flag("json") {
        println!("{}", pretty(&json!({"core": core, "tui": tui})));
    } else {
        let top = args.int("top").and_then(|top| usize::try_from(top).ok()).unwrap_or(12);
        println!("{}", crate::perf::render(core.as_ref(), &tui, top));
    }
    Ok(0)
}

/// Python drove its own server in process, to measure its event loop. The replacement drives any Core over HTTP.
fn cmd_bench(args: &Matches, _sub_parser: &Parser) -> Result<i32> {
    if args.str("action") == Some("fixture") && args.str("out").is_none() {
        return Err(Error::Exit(2, "bench fixture needs --out PATH".into()));
    }
    Err(Error::expected("the benchmark is a development tool now: in nexus-core, uv run python parity/bench.py --help"))
}

async fn cmd_voice(args: &Matches) -> Result<i32> {
    let home = nx_base::paths::home()?;
    let config = nx_config::ConfigFile::user()?.read()?;
    let stt_repo = config
        .pointer("/values/voice/stt_model")
        .and_then(Value::as_str)
        .unwrap_or(nx_config::config::default_stt_model())
        .to_string();
    let tts_repo = config
        .pointer("/values/speech/tts_model")
        .and_then(Value::as_str)
        .unwrap_or(nx_voice::status::TTS_REPO)
        .to_string();
    let endpoint = config
        .pointer("/values/speech/endpoint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let interpreter = nx_base::sidecar::sidecar_python().unwrap_or_else(|_| PathBuf::from("python3"));
    if args.str("action") == Some("init") {
        return Ok(nx_voice::install::init(interpreter, home, stt_repo, tts_repo, endpoint).await);
    }
    let found = nx_voice::status::status(&interpreter, &stt_repo, &tts_repo);
    if let Some(entries) = found.as_object() {
        for (name, entry) in entries {
            let error = entry.get("error").and_then(Value::as_str).filter(|e| !e.is_empty());
            println!(
                "{name}: {} ({}){}",
                field(entry, "state"),
                field(entry, "repo"),
                error.map(|e| format!(" - {e}")).unwrap_or_default()
            );
        }
    }
    Ok(0)
}

async fn cmd_firecrawl(args: &Matches) -> Result<i32> {
    if args.str("action") == Some("init") {
        return Ok(nx_tools::firecrawl::init().await);
    }
    let found = nx_tools::firecrawl::status();
    let state = field(&found, "state");
    if state == "ready" {
        println!(
            "firecrawl-local: {state} ({} at {})",
            field(&found, "version"),
            field(&found, "path")
        );
    } else {
        println!("firecrawl-local: {state} - {}", field(&found, "detail"));
    }
    Ok(0)
}

async fn cmd_browser(args: &Matches) -> Result<i32> {
    let dirs = nx_browser::install::Dirs::new(nx_base::paths::home()?);
    if args.str("action") == Some("init") {
        return Ok(nx_browser::install::init(&dirs, args.str("engine")).await);
    }
    let config = nx_config::ConfigFile::user()?.read()?;
    let settings = browser_settings(&config);
    let installer = nx_browser::install::Installer::new(dirs.clone());
    let found = installer.status();
    let state = field(&found, "state");
    if state == "ready" {
        println!(
            "Nexus Browser {}: {state} ({})",
            nx_browser::install::VERSION,
            field(&found, "path")
        );
    } else {
        let tail = found
            .get("error")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| found.get("path").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "None".into());
        println!("Nexus Browser {}: {state} - {tail}", nx_browser::install::VERSION);
    }
    let engine = nx_browser::launcher::engine_status(&dirs, &settings.engine);
    let resolved = engine.get("resolved").and_then(Value::as_str).filter(|s| !s.is_empty());
    let mut engine_line = format!(
        "browser.engine: {} -> {}",
        field(&engine, "selected"),
        resolved.unwrap_or("not installed")
    );
    if resolved.is_some() {
        engine_line.push_str(&format!(" ({})", field(&engine, "label")));
    }
    println!("{engine_line}");
    println!(
        "live viewer: {}",
        if engine.get("live_viewer").and_then(Value::as_bool).unwrap_or(false) {
            "available"
        } else {
            "not available"
        }
    );
    if let Some(error) = engine.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        println!("engine: {error}");
    }
    Ok(0)
}

fn browser_settings(config: &Value) -> nx_browser::discovery::BrowserSettings {
    let text = |key: &str, default: &str| {
        config
            .pointer(&format!("/values/browser/{key}"))
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    };
    nx_browser::discovery::BrowserSettings {
        engine: text("engine", "auto"),
        user_browser: text("user_browser", "chrome"),
        user_browser_path: text("user_browser_path", ""),
        user_browser_profile: text("user_browser_profile", "default"),
    }
}

async fn cmd_search(args: &Matches) -> Result<i32> {
    let service = nx_tools::searchservice::service();
    if args.str("action") == Some("status") {
        let found = service.services().await;
        let runtime = found.get("runtime").cloned().unwrap_or(Value::Null);
        let row = found
            .get("services")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(Value::Null);
        let detail = field(&row, "detail");
        println!(
            "search: {} at {}{}",
            field(&row, "state"),
            field(&row, "url"),
            if !detail.is_empty() { format!(" - {detail}") } else { String::new() }
        );
        let kind = runtime.get("kind").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("none");
        let rdetail = field(&runtime, "detail");
        println!(
            "runtime: {kind} ({}){}",
            field(&runtime, "state"),
            if !rdetail.is_empty() { format!(" - {rdetail}") } else { String::new() }
        );
        return Ok(0);
    }
    let mut row = match service.start_async().await {
        Ok(row) => {
            if row.is_object() && row.get("state").is_some() && row.get("url").is_some() {
                row
            } else {
                service.current().await
            }
        }
        Err(exc) => {
            eprintln!("search: {exc}");
            return Ok(1);
        }
    };
    let mut step: Option<String> = None;
    while field(&row, "state") == "starting" {
        let current = field(&row, "detail").to_string();
        if step.as_deref() != Some(current.as_str()) {
            step = Some(current.clone());
            println!("search: starting - {current}");
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        row = service.current().await;
    }
    let detail = field(&row, "detail");
    println!(
        "search: {} at {}{}",
        field(&row, "state"),
        field(&row, "url"),
        if !detail.is_empty() { format!(" - {detail}") } else { String::new() }
    );
    Ok(if field(&row, "state") != "running" { 1 } else { 0 })
}

// -- daemon client commands ----------------------------------------------------

fn open_args(args: &Matches) -> OpenArgs {
    OpenArgs {
        session: args.str("session").map(str::to_string),
        workspace: args.str("workspace").unwrap_or(".").to_string(),
        cont: args.flag("cont"),
        model: args.str("model").map(str::to_string),
        effort: args.str("effort").map(str::to_string),
        agent: args.str("agent").map(str::to_string),
        yes: args.flag("yes"),
        disable: args.str("disable").map(str::to_string),
    }
}

fn describe_session(session: &Value) -> String {
    let effort_raw = session.get("effort").and_then(Value::as_str).filter(|s| !s.is_empty());
    let effort = effort_raw
        .map(|e| format!(" effort {e} ({})", field(session, "effort_source")))
        .unwrap_or_default();
    let disabled: Vec<String> = session
        .get("disabled_tools")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let off = if disabled.is_empty() {
        String::new()
    } else {
        format!(" · off: {}", disabled.join(","))
    };
    let model_raw = session.get("model").and_then(Value::as_str).filter(|s| !s.is_empty());
    let model = model_raw
        .map(|m| format!("{m} ({})", field(session, "model_source")))
        .unwrap_or_else(|| "no model: choose one with --model or /model provider/model".into());
    format!("agent {} · {model}{effort}{off}", field(session, "agent"))
}

async fn agent_list(client: &Client, directory: &str, child: Option<bool>) -> std::result::Result<(), Error> {
    let found = client
        .get("/api/agent", &[("directory".into(), directory.to_string())])
        .await
        .map_err(flows::display_err)?;
    let empty = Vec::new();
    let agents = found.get("agents").and_then(Value::as_array).unwrap_or(&empty);
    for a in agents {
        let mode = field(a, "mode");
        if let Some(is_child) = child {
            let allowed = if is_child { "subagent" } else { "primary" };
            if mode != "all" && mode != allowed {
                continue;
            }
        }
        let prefs: Vec<String> = ["model", "effort", "steps"]
            .iter()
            .filter_map(|key| {
                let v = a.get(*key);
                if v.is_some_and(truthy) {
                    Some(format!("{key}={}", display(v.unwrap_or(&Value::Null))))
                } else {
                    None
                }
            })
            .collect();
        let tools = match a.get("tools") {
            Some(Value::Array(items)) => items.iter().map(display).collect::<Vec<_>>().join(","),
            _ => "all".into(),
        };
        println!(
            "{BOLD}{}{RESET} {DIM}{} tools {} {}{RESET}\n  {}",
            left(field(a, "name"), 12),
            left(field(a, "source"), 8),
            left(&tools, 16),
            prefs.join(" "),
            field(a, "description")
        );
    }
    let problems = found.get("problems").and_then(Value::as_array).unwrap_or(&empty);
    for problem in problems {
        println!("{RED}{}: {}{RESET}", field(problem, "path"), field(problem, "error"));
    }
    Ok(())
}

async fn cmd_agent(args: &Matches) -> Result<i32> {
    let client = connect().await?;
    let directory = flows::resolve_path(args.str("workspace").unwrap_or("."));
    if let Some(name) = args.str("name").filter(|n| !n.is_empty()) {
        let a = client
            .get(&format!("/api/agent/{name}"), &[("directory".into(), directory)])
            .await
            .map_err(flows::display_err)?;
        println!(
            "{BOLD}{}{RESET} {DIM}{} · {}{RESET}\n{}\n",
            field(&a, "name"),
            field(&a, "source"),
            field(&a, "path"),
            field(&a, "description")
        );
        let tools = match a.get("tools") {
            Some(Value::Array(items)) => items.iter().map(display).collect::<Vec<_>>().join(", "),
            _ => "all".into(),
        };
        let or_dash = |key: &str| match a.get(key) {
            Some(v) if truthy(v) => display(v),
            _ => "-".into(),
        };
        let steps = match a.get("steps") {
            Some(v) if truthy(v) => display(v),
            _ => "default".into(),
        };
        println!(
            "{DIM}model {} · effort {} · steps {steps} · tools {tools}{RESET}\n",
            or_dash("model"),
            or_dash("effort")
        );
        println!("{}", field(&a, "prompt"));
    } else {
        agent_list(&client, &directory, None).await?;
    }
    Ok(0)
}

async fn connect() -> Result<Client> {
    tokio::task::spawn_blocking(Client::connect)
        .await
        .map_err(|e| Error::expected(e.to_string()))?
}

async fn cmd_project(args: &Matches) -> Result<i32> {
    let client = connect().await?;
    if args.str("action") == Some("open") {
        let path = flows::resolve_path(args.str("path").filter(|p| !p.is_empty()).unwrap_or("."));
        let project = client
            .post("/api/project", &json!({"path": path}))
            .await
            .map_err(flows::display_err)?;
        println!(
            "{}  {}  {}",
            field(&project, "id"),
            field(&project, "name"),
            field(&project, "path")
        );
    } else {
        let found = client.get("/api/project", &[]).await.map_err(flows::display_err)?;
        if let Some(items) = found.as_array() {
            for project in items {
                println!(
                    "{}  {} {}",
                    field(project, "id"),
                    left(field(project, "name"), 24),
                    field(project, "path")
                );
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
fn mcp_headers(items: &[String]) -> Result<HashMap<String, String>> {
    let mut headers = HashMap::new();
    for item in items {
        let colon = item.find(':');
        let equals = item.find('=');
        let sep = match (colon, equals) {
            (Some(c), Some(e)) if c < e => ':',
            (Some(_), None) => ':',
            _ => '=',
        };
        match item.split_once(sep) {
            Some((name, value)) if !name.trim().is_empty() => {
                headers.insert(name.trim().to_string(), value.trim().to_string());
            }
            _ => {
                return Err(Error::expected(format!(
                    "header {} must look like 'Name: value'",
                    py_repr(item)
                )));
            }
        }
    }
    Ok(headers)
}

/// Header order is insertion order (a HashMap would not keep it).
fn mcp_headers_ordered(items: &[String]) -> Result<Vec<(String, String)>> {
    let mut headers: Vec<(String, String)> = Vec::new();
    for item in items {
        let colon = item.find(':');
        let equals = item.find('=');
        let sep = match (colon, equals) {
            (Some(c), Some(e)) if c < e => ':',
            (Some(_), None) => ':',
            _ => '=',
        };
        match item.split_once(sep) {
            Some((name, value)) if !name.trim().is_empty() => {
                let name = name.trim().to_string();
                let value = value.trim().to_string();
                if let Some(existing) = headers.iter_mut().find(|(k, _)| *k == name) {
                    existing.1 = value;
                } else {
                    headers.push((name, value));
                }
            }
            _ => {
                return Err(Error::expected(format!(
                    "header {} must look like 'Name: value'",
                    py_repr(item)
                )));
            }
        }
    }
    Ok(headers)
}

fn mcp_row_line(row: &Value) -> String {
    let where_ = {
        let url = row.get("url").and_then(Value::as_str).filter(|s| !s.is_empty());
        match url {
            Some(url) => url.to_string(),
            None if row.get("transport").and_then(Value::as_str) == Some("stdio") => {
                format!(
                    "{} ({} args)",
                    row.get("command").and_then(Value::as_str).unwrap_or(""),
                    field_or_null(row, "arg_count")
                )
            }
            None => String::new(),
        }
    };
    let auth = match row.get("auth").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(auth) => format!("  auth: {auth}"),
        None => String::new(),
    };
    let state = field(row, "state");
    let state = if matches!(state, "failed" | "invalid") {
        match row.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            Some(error) => format!("{state} ({error})"),
            None => state.to_string(),
        }
    } else {
        state.to_string()
    };
    format!(
        "{} {} {} {where_}{auth}",
        left(field(row, "server"), 24),
        left(&state, 12),
        left(row.get("transport").and_then(Value::as_str).unwrap_or(""), 6)
    )
}

async fn cmd_mcp(args: &Matches) -> Result<i32> {
    let client = connect().await?;
    let action = args.str("action").unwrap_or("");
    let project = if args.flag("project") {
        let path = flows::resolve_path(args.str("workspace").unwrap_or("."));
        let project = client
            .post("/api/project", &json!({"path": path}))
            .await
            .map_err(flows::display_err)?;
        Some(field(&project, "id").to_string())
    } else {
        None
    };
    let base = match &project {
        Some(id) => format!("/api/project/{id}/mcp"),
        None => "/api/mcp".to_string(),
    };
    let scope = if project.is_some() { "project" } else { "global" };
    let name = args.str("name").filter(|s| !s.is_empty()).map(str::to_string);
    let url = args.str("url").filter(|s| !s.is_empty()).map(str::to_string);
    match action {
        "list" => {
            let data = client.get(&base, &[]).await.map_err(flows::display_err)?;
            let servers = data.get("servers").and_then(Value::as_array).cloned().unwrap_or_default();
            for row in &servers {
                println!("{}", mcp_row_line(row));
            }
            if servers.is_empty() {
                println!("No {scope} MCP servers. Add one with `nexus mcp add <name> <url>`.");
            }
        }
        "add" => {
            let (Some(name), Some(url)) = (name, url) else {
                return Err(Error::expected(
                    "usage: nexus mcp add <name> <url> [--header 'Name: value'] [--project]",
                ));
            };
            let mut entry = Map::new();
            entry.insert("url".into(), Value::String(url));
            if let Some(transport) = args.str("transport") {
                entry.insert("transport".into(), Value::String(transport.to_string()));
            }
            let headers = mcp_headers_ordered(&args.list("header"))?;
            if !headers.is_empty() {
                let mut map = Map::new();
                for (k, v) in &headers {
                    map.insert(k.clone(), Value::String(v.clone()));
                }
                entry.insert("headers".into(), Value::Object(map));
            }
            if args.flag("no_oauth") {
                entry.insert("oauth".into(), Value::Bool(false));
            } else if args.str("client_id").is_some() || args.str("scope").is_some() {
                let mut oauth = Map::new();
                for (key, value) in [
                    ("client_id", args.str("client_id")),
                    ("client_secret", args.str("client_secret")),
                    ("scope", args.str("scope")),
                ] {
                    if let Some(v) = value.filter(|s| !s.is_empty()) {
                        oauth.insert(key.into(), Value::String(v.to_string()));
                    }
                }
                entry.insert("oauth".into(), Value::Object(oauth));
            }
            if project.is_some() && headers.iter().any(|(_, v)| !v.contains("${")) {
                eprintln!(
                    "{YELLOW}Project servers are written to a file that may be committed. Use ${{env:NAME}} for \
                     secrets in --header.{RESET}"
                );
            }
            let body = json!({"name": name, "entry": Value::Object(entry)});
            let row = client.post(&base, &body).await.map_err(flows::display_err)?;
            println!("Added {scope} server {name} ({}).", field(&row, "state"));
            if row.get("oauth").is_some_and(truthy) && headers.is_empty() {
                println!(
                    "If it asks you to sign in, run `nexus mcp login {name}{}`.",
                    if project.is_some() { " --project" } else { "" }
                );
            }
        }
        "remove" => {
            let Some(name) = name else {
                return Err(Error::expected("usage: nexus mcp remove <name> [--project]"));
            };
            client.delete(&format!("{base}/{name}")).await.map_err(flows::display_err)?;
            println!("Removed {scope} server {name}.");
        }
        "restart" => {
            let Some(name) = name else {
                return Err(Error::expected("usage: nexus mcp restart <name> [--project]"));
            };
            let row = client
                .post(&format!("{base}/{name}/restart"), &json!({}))
                .await
                .map_err(flows::display_err)?;
            println!("{}", mcp_row_line(&row));
        }
        "logout" => {
            let Some(name) = name else {
                return Err(Error::expected("usage: nexus mcp logout <name> [--project]"));
            };
            client.delete(&format!("{base}/{name}/login")).await.map_err(flows::display_err)?;
            println!("Signed out of {name}.");
        }
        "login" => {
            let Some(name) = name else {
                return Err(Error::expected("usage: nexus mcp login <name> [--project]"));
            };
            let mut state = client
                .post(&format!("{base}/{name}/login"), &json!({}))
                .await
                .map_err(flows::display_err)?;
            let mut opened = false;
            for _ in 0..600 {
                if let Some(uri) = state.get("verification_uri").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && !opened {
                        opened = true;
                        println!("Open this link to sign in to {name}:\n  {uri}");
                        if !args.flag("no_open") {
                            open_url(uri);
                        }
                    }
                if field(&state, "status") != "pending" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                state = client
                    .get(&format!("{base}/{name}/login"), &[])
                    .await
                    .map_err(flows::display_err)?;
            }
            let status = field(&state, "status").to_string();
            if status != "signed_in" {
                let message = state
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("sign-in {status}"));
                return Err(Error::expected(message));
            }
            println!("Signed in to {name}.");
        }
        _ => {}
    }
    Ok(0)
}

fn cmd_inspector(args: &Matches) -> Result<i32> {
    let found = crate::daemon::ensure()?;
    let url = format!(
        "{}/inspector#token={}{}",
        field(&found, "url"),
        field(&found, "token"),
        match args.str("id").filter(|s| !s.is_empty()) {
            Some(id) => format!("&session={id}"),
            None => String::new(),
        }
    );
    println!("Session inspector: {url}");
    if !args.flag("no_open") {
        open_url(&url);
    }
    Ok(0)
}

async fn export_session(client: &Client, args: &Matches) -> Result<()> {
    let format = args.str("format").map(str::to_string);
    let Some(format) = format else {
        return Err(Error::expected("session export needs --format markdown or json"));
    };
    let scope = args.str("scope").unwrap_or("session").to_string();
    let id = args.str("id").unwrap_or("").to_string();
    let force = args.flag("force");
    let output = args.str("output").filter(|s| !s.is_empty() && *s != "-");
    let target: Option<PathBuf> = output.map(nx_base::paths::expand_user);
    if let Some(target) = &target {
        if target.is_dir() {
            return Err(Error::expected(format!("{} is a directory", target.display())));
        }
        let exists = target.exists() || std::fs::symlink_metadata(target).is_ok();
        if exists && !force {
            return Err(Error::expected(format!(
                "{} already exists; pass --force to overwrite it",
                target.display()
            )));
        }
        if let Some(parent) = target.parent()
            && !parent.is_dir() {
                return Err(Error::expected(format!("directory does not exist: {}", parent.display())));
            }
    }
    let mut temp: Option<PathBuf> = None;
    let mut written: u64 = 0;
    let result: Result<()> = async {
        let mut handle: Option<File> = None;
        if let Some(target) = &target {
            let parent = target.parent().unwrap_or(Path::new("."));
            let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("export");
            let temp_path = parent.join(format!(".{name}.{}.part", nx_base::ids::token_hex(6)));
            use std::os::unix::fs::OpenOptionsExt;
            let file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&temp_path)
                .map_err(|e| Error::expected(e.to_string()))?;
            temp = Some(temp_path);
            handle = Some(file);
        }
        let params = vec![("format".to_string(), format.clone()), ("scope".to_string(), scope.clone())];
        let mut response = client
            .download(&format!("/api/session/{id}/export"), &params)
            .await
            .map_err(flows::display_err)?;
        if let Some(file) = handle.as_mut() {
            use std::io::Write;
            while let Some(chunk) = response.chunk().await.map_err(|e| Error::expected(e.to_string()))? {
                written += chunk.len() as u64;
                file.write_all(&chunk).map_err(|e| Error::expected(e.to_string()))?;
            }
            file.flush().map_err(|e| Error::expected(e.to_string()))?;
            file.sync_all().map_err(|e| Error::expected(e.to_string()))?;
        } else {
            use std::io::Write;
            let mut decoder = Utf8Decoder::default();
            let mut out = std::io::stdout().lock();
            while let Some(chunk) = response.chunk().await.map_err(|e| Error::expected(e.to_string()))? {
                written += chunk.len() as u64;
                let text = decoder.decode(&chunk);
                out.write_all(text.as_bytes()).map_err(|e| Error::expected(e.to_string()))?;
            }
            let text = decoder.finish();
            out.write_all(text.as_bytes()).map_err(|e| Error::expected(e.to_string()))?;
            out.flush().map_err(|e| Error::expected(e.to_string()))?;
        }
        drop(handle);
        if let (Some(temp_path), Some(target)) = (&temp, &target) {
            let exists = target.exists() || std::fs::symlink_metadata(target).is_ok();
            if !force && exists {
                return Err(Error::expected(format!(
                    "{} appeared while exporting; pass --force to overwrite it",
                    target.display()
                )));
            }
            if force {
                std::fs::rename(temp_path, target).map_err(|e| Error::expected(e.to_string()))?;
            } else {
                // Same-directory hard linking publishes atomically without ever
                // replacing a destination that appears after the final check.
                std::fs::hard_link(temp_path, target).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        Error::expected(format!(
                            "{} appeared while exporting; pass --force to overwrite it",
                            target.display()
                        ))
                    } else {
                        Error::expected(e.to_string())
                    }
                })?;
                let _ = std::fs::remove_file(temp_path);
            }
            temp = None;
            println!(
                "exported {id} ({scope}, {format}, {written} bytes) to {}",
                target.display()
            );
        }
        Ok(())
    }
    .await;
    if result.is_err()
        && let Some(temp_path) = &temp {
            let _ = std::fs::remove_file(temp_path);
        }
    result
}

#[derive(Default)]
struct Utf8Decoder {
    partial: Vec<u8>,
}

impl Utf8Decoder {
    fn decode(&mut self, chunk: &[u8]) -> String {
        self.partial.extend_from_slice(chunk);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.partial) {
                Ok(text) => {
                    out.push_str(text);
                    self.partial.clear();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    out.push_str(std::str::from_utf8(&self.partial[..valid]).unwrap_or(""));
                    match error.error_len() {
                        Some(len) => {
                            out.push('\u{fffd}');
                            self.partial.drain(..valid + len);
                        }
                        None => {
                            self.partial.drain(..valid);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn finish(&mut self) -> String {
        let text = String::from_utf8_lossy(&self.partial).into_owned();
        self.partial.clear();
        text
    }
}

async fn cmd_session(args: &Matches) -> Result<i32> {
    let client = connect().await?;
    let action = args.str("action").unwrap_or("");
    match action {
        "list" => {
            let project = if args.flag("all") {
                None
            } else {
                let path = flows::resolve_path(args.str("workspace").unwrap_or("."));
                let project = client
                    .post("/api/project", &json!({"path": path}))
                    .await
                    .map_err(flows::display_err)?;
                Some(field(&project, "id").to_string())
            };
            let archived = if args.flag("archived_only") {
                "only"
            } else if args.flag("include_archived") {
                "include"
            } else {
                "exclude"
            };
            let mut params: Vec<(String, String)> = Vec::new();
            if let Some(pid) = project {
                params.push(("project".into(), pid));
            }
            params.push(("archived".into(), archived.into()));
            let found = client.get("/api/session", &params).await.map_err(flows::display_err)?;
            let found = found.as_array().cloned().unwrap_or_default();
            let mut kids: HashMap<Option<String>, Vec<Value>> = HashMap::new();
            for s in found {
                let parent = s.get("parent_id").and_then(Value::as_str).map(str::to_string);
                kids.entry(parent).or_default().push(s);
            }
            fn show(s: &Value, depth: usize, kids: &HashMap<Option<String>, Vec<Value>>) {
                let launched = field(s, "launched_by");
                let who = if launched == "user" {
                    String::new()
                } else if launched == "automation" {
                    let name = s
                        .pointer("/automation/name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    format!(" {DIM}(automation {name}){RESET}")
                } else {
                    format!(
                        " {DIM}(launched by agent, call {}){RESET}",
                        field(s, "parent_call_id")
                    )
                };
                let archived_mark = if s.get("archived").and_then(Value::as_bool).unwrap_or(false) {
                    format!(" {YELLOW}[archived]{RESET}")
                } else {
                    String::new()
                };
                println!(
                    "{}{}{}  {}  {} {} {}{who}{archived_mark}",
                    "  ".repeat(depth),
                    if depth > 0 { "└ " } else { "" },
                    field(s, "id"),
                    left(field(s, "status"), 4),
                    left(field(s, "agent"), 8),
                    left(&field_or_null(s, "model"), 28),
                    field(s, "title")
                );
                let id = field(s, "id").to_string();
                let mut children = kids.get(&Some(id)).cloned().unwrap_or_default();
                children.sort_by(|a, b| {
                    let ca = a.get("created").and_then(Value::as_f64).unwrap_or(0.0);
                    let cb = b.get("created").and_then(Value::as_f64).unwrap_or(0.0);
                    ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
                });
                for child in &children {
                    show(child, depth + 1, kids);
                }
            }
            for root in kids.get(&None).cloned().unwrap_or_default() {
                show(&root, 0, &kids);
            }
        }
        "show" => {
            let id = args.str("id").unwrap_or("");
            let messages = client
                .get(&format!("/api/session/{id}/message"), &[])
                .await
                .map_err(flows::display_err)?;
            for m in messages.as_array().cloned().unwrap_or_default() {
                println!("{BOLD}#{} {}{RESET}", field_or_null(&m, "seq"), field(&m, "role"));
                for part in m.get("parts").and_then(Value::as_array).cloned().unwrap_or_default() {
                    let pick = |key: &str| -> Option<String> {
                        part.get(key)
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    };
                    let body = pick("text")
                        .or_else(|| pick("summary"))
                        .or_else(|| pick("output"))
                        .unwrap_or_else(|| {
                            format!(
                                "{}({})",
                                field_or_null(&part, "name"),
                                field_or_null(&part, "arguments")
                            )
                        });
                    println!("  {DIM}{}:{RESET} {body}", field(&part, "type"));
                }
            }
        }
        "rm" => {
            let id = args.str("id").unwrap_or("");
            client.delete(&format!("/api/session/{id}")).await.map_err(flows::display_err)?;
            println!("deleted {id}");
        }
        "export" => export_session(&client, args).await?,
        "continue" => {
            let id = args.str("id").unwrap_or("");
            let wire_file = match args.str("wire_file").filter(|s| !s.is_empty()) {
                Some(path) => Some(File::options().append(true).create(true).open(path).map_err(|e| Error::expected(e.to_string()))?),
                None => None,
            };
            let renderer = Arc::new(Renderer::new(args.flag("wire"), wire_file));
            flows::continue_turn(&client, id, &renderer).await?;
            println!("{DIM}session {id}{RESET}");
        }
        _ => {
            let id = args.str("id").unwrap_or("");
            let session = client
                .post(&format!("/api/session/{id}/{action}"), &json!({}))
                .await
                .map_err(flows::display_err)?;
            let state = if session.get("archived").and_then(Value::as_bool).unwrap_or(false) {
                "archived"
            } else {
                "unarchived"
            };
            println!("{state} {} (whole tree)", field(&session, "id"));
        }
    }
    Ok(0)
}

async fn cmd_workspace(args: &Matches) -> Result<i32> {
    let client = connect().await?;
    let sid = args.str("session").unwrap_or("").to_string();
    let action = args.str("action").unwrap_or("");
    let as_json = args.flag("json");
    if action == "expose" {
        let session = client
            .post(&format!("/api/session/{sid}/workspace-tools"), &json!({}))
            .await
            .map_err(flows::display_err)?;
        if as_json {
            println!("{}", pretty(&session));
            return Ok(0);
        }
        let state = session.get("workspace").cloned().unwrap_or(Value::Null);
        let active = state.get("active").and_then(Value::as_bool).unwrap_or(false);
        let entry = state.get("entry").is_some_and(truthy);
        println!(
            "{DIM}workspace tools {} · entry {} {RESET}",
            if active { "active" } else { "not active" },
            if entry { "available" } else { "not available (older session)" }
        );
        let tools: Vec<String> = session
            .get("tools")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str())
                    .filter(|t| matches!(*t, "change_session_directory" | "worktree" | "expose_workspace_tools"))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        println!(
            "{DIM}{}{RESET}",
            if tools.is_empty() { "none".to_string() } else { tools.join(", ") }
        );
        return Ok(0);
    }
    if action == "directory" {
        let Some(argument) = args.str("argument").filter(|a| !a.is_empty()) else {
            return Err(Error::expected("workspace directory needs a path"));
        };
        let target = flows::resolve_path(argument);
        let session = client
            .post(&format!("/api/session/{sid}/directory"), &json!({"directory": target}))
            .await
            .map_err(flows::display_err)?;
        let change = session.get("change").cloned().unwrap_or(Value::Null);
        let status = field(&change, "status");
        if as_json {
            println!("{}", pretty(&session));
        } else if status == "pending" {
            println!(
                "{YELLOW}pending: {} → {} (applies at the next tool boundary or when the turn ends){RESET}",
                field(&session, "directory"),
                field_or_null(&change, "to")
            );
        } else if status == "unchanged" {
            println!("{DIM}already in {}{RESET}", field(&session, "directory"));
        } else {
            let branch = match change.get("branch").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                Some(branch) => format!(" · branch {branch}"),
                None => String::new(),
            };
            println!("{}{branch}", field(&session, "directory"));
        }
        return Ok(0);
    }
    if action == "list" {
        let data = client
            .get(&format!("/api/session/{sid}/worktrees"), &[])
            .await
            .map_err(flows::display_err)?;
        if as_json {
            println!("{}", pretty(&data));
            return Ok(0);
        }
        println!(
            "{BOLD}{}{RESET} {DIM}(main checkout){RESET}",
            field(&data, "repository")
        );
        for item in data.get("worktrees").and_then(Value::as_array).cloned().unwrap_or_default() {
            let flags = if item.get("main").and_then(Value::as_bool).unwrap_or(false) { " main" } else { "" };
            let state = match item.get("dirty") {
                Some(Value::Bool(true)) => format!("{} uncommitted", field_or_null(&item, "changes")),
                Some(Value::Bool(false)) => "clean".to_string(),
                _ => "status unavailable".into(),
            };
            let branch = item.get("branch").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("no branch");
            println!(
                "  {}{flags}  {DIM}{branch} · {state}{RESET}",
                field(&item, "path")
            );
        }
        return Ok(0);
    }
    let Some(argument) = args.str("argument").filter(|a| !a.is_empty()) else {
        return Err(Error::expected(format!("workspace {action} needs a worktree path")));
    };
    let mut body = Map::new();
    body.insert("action".into(), Value::String(action.into()));
    body.insert("path".into(), Value::String(flows::resolve_path(argument)));
    if let Some(branch) = args.str("branch").filter(|s| !s.is_empty()) {
        body.insert("branch".into(), Value::String(branch.into()));
    }
    if let Some(base) = args.str("base").filter(|s| !s.is_empty()) {
        body.insert("base".into(), Value::String(base.into()));
    }
    let data = client
        .post(&format!("/api/session/{sid}/worktrees"), &Value::Object(body))
        .await
        .map_err(flows::display_err)?;
    if as_json {
        println!("{}", pretty(&data));
    } else if action == "create" {
        let verb = if data.get("reused").is_some_and(truthy) { "reused" } else { "created" };
        let branch = data.get("branch").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("no branch");
        println!(
            "{verb} {} on {branch} {DIM}(session directory unchanged: {}){RESET}",
            field(&data, "path"),
            field(&data, "session_directory")
        );
    } else {
        let branch = data.get("branch").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("none");
        println!("deleted {} {DIM}(branch {branch} kept){RESET}", field(&data, "path"));
    }
    Ok(0)
}

// -- Manager chat --------------------------------------------------------------

/// A card as plain text lines, for the CLI and for reading a scripted run.
pub fn render_card(card: &Value) -> Vec<String> {
    let kind = field(card, "type");
    let title = match card.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        Some(title) => format!(" - {title}"),
        None => String::new(),
    };
    let mut lines = vec![format!("[{kind} card{title}]")];
    let row = |item: &Value| -> String {
        let why = match item.get("why").and_then(Value::as_str).filter(|w| !w.is_empty()) {
            Some(why) => format!(" ({why})"),
            None => String::new(),
        };
        format!(
            "  {}. {} - {} [{}, {}]{why}",
            field_or_null(item, "n"),
            field(item, "handle"),
            field(item, "title"),
            field_or_null(item, "project"),
            field(item, "state")
        )
    };
    match kind {
        "board" => {
            if let Some(Value::Object(columns)) = card.get("columns") {
                for (name, rows) in columns {
                    let rows = rows.as_array().cloned().unwrap_or_default();
                    let more = card
                        .get("more")
                        .and_then(|m| m.get(name))
                        .map(display)
                        .unwrap_or_else(|| "0".into());
                    let count = if rows.is_empty() { "none".to_string() } else { rows.len().to_string() };
                    let extra = if truthy(card.get("more").and_then(|m| m.get(name)).unwrap_or(&Value::Null)) {
                        format!(" (+{more} more)")
                    } else {
                        String::new()
                    };
                    lines.push(format!(" {}: {count}{extra}", name.replace('_', " ")));
                    for item in &rows {
                        lines.push(row(item));
                    }
                }
            }
        }
        "sessions" => {
            for item in card.get("rows").and_then(Value::as_array).cloned().unwrap_or_default() {
                lines.push(row(&item));
            }
            if let Some(more) = card.get("more").filter(|m| truthy(m)) {
                lines.push(format!("  +{} more", display(more)));
            }
        }
        "approval" => {
            let clipped = if card.get("clipped").is_some_and(truthy) { " (clipped)" } else { "" };
            lines.push(format!(
                "  {} wants to {}{clipped}",
                field(card, "handle"),
                field(card, "summary")
            ));
            for part in field(card, "detail").lines() {
                lines.push(format!("    {part}"));
            }
        }
        "question" => {
            lines.push(format!("  {} asks: {}", field(card, "handle"), field(card, "question")));
            for option in card.get("options").and_then(Value::as_array).cloned().unwrap_or_default() {
                lines.push(format!("    - {}", display(&option)));
            }
        }
        "diagram" => {
            for part in field(card, "source").lines() {
                lines.push(format!("    {part}"));
            }
        }
        "excerpt" | "note" => {
            if kind == "excerpt" {
                lines.push(format!("  from {}:", field(card, "handle")));
            } else {
                lines.push("  note:".into());
            }
            for part in field(card, "markdown").lines() {
                lines.push(format!("    {part}"));
            }
            if card.get("clipped").is_some_and(truthy) {
                lines.push("    [clipped]".into());
            }
        }
        _ => {}
    }
    lines
}

fn strftime_local(format: &str, epoch: f64) -> String {
    nx_base::time::local_strftime(format, epoch)
}

fn epoch_of(value: &Value) -> f64 {
    value.as_f64().unwrap_or(0.0)
}

async fn cmd_manager(args: &Matches) -> Result<i32> {
    let client = connect().await?;
    let action = args.str("action").unwrap_or("chat");
    if action == "episodes" {
        let episodes = client.get("/api/manager/episode", &[]).await.map_err(flows::display_err)?;
        for episode in episodes.as_array().cloned().unwrap_or_default() {
            let follows = match episode.get("continued_from").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                Some(from) => format!(" (continues {from})"),
                None => String::new(),
            };
            println!(
                "{}  {}  {}{follows}",
                field(&episode, "id"),
                strftime_local("%Y-%m-%d %H:%M", epoch_of(episode.get("updated").unwrap_or(&Value::Null))),
                field(&episode, "model")
            );
        }
        return Ok(0);
    }
    if action == "audit" {
        let limit = args.int("limit").unwrap_or(30);
        let items = client
            .get("/api/manager/audit", &[("limit".into(), limit.to_string())])
            .await
            .map_err(flows::display_err)?;
        let mut list = items.as_array().cloned().unwrap_or_default();
        list.reverse();
        for item in &list {
            let mark = if item.get("ok").is_some_and(truthy) {
                format!("{GREEN}ok{RESET}")
            } else {
                format!("{RED}refused{RESET}")
            };
            let target = item.get("target").and_then(Value::as_str).unwrap_or("");
            println!(
                "{} {mark} {} {target}  heard: {}  {}",
                strftime_local("%H:%M:%S", epoch_of(item.get("time").unwrap_or(&Value::Null))),
                field(item, "tool"),
                repr_value(item.get("heard").unwrap_or(&Value::Null)),
                field_or_null(item, "result")
            );
        }
        return Ok(0);
    }
    let status = client.get("/api/manager", &[]).await.map_err(flows::display_err)?;
    if !status.get("enabled").is_some_and(truthy) {
        return Err(Error::expected(
            "the Manager is off; set `enabled = true` under [manager] in the config (Settings, Manager), then run this \
             again",
        ));
    }
    let mut events = client.events(None, None).await.map_err(flows::display_err)?;
    let connected_event = events.next().await.map_err(flows::display_err)?.unwrap_or(Value::Null);
    let stream_id = field(&connected_event, "stream_id").to_string();
    let started = client
        .post(
            "/api/manager/start",
            &json!({"stream_id": stream_id, "client_id": "cli"}),
        )
        .await
        .map_err(flows::display_err)?;
    let call_id = field(&started, "call_id").to_string();
    let (idle_tx, mut idle_rx) = tokio::sync::watch::channel(true);

    let watch_client = client.clone();
    let watch_stream = stream_id.clone();
    let watch_call = call_id.clone();
    let watch_idle = idle_tx.clone();
    let watcher = tokio::spawn(async move {
        loop {
            let Ok(Some(event)) = events.next().await else { return };
            let data = event.get("data").cloned().unwrap_or(Value::Null);
            if field(&data, "call_id") != watch_call {
                continue;
            }
            match field(&event, "type") {
                "manager.speech" => println!("{CYAN}{}{RESET}", field(&data, "text")),
                "manager.card" => {
                    if let Some(card) = data.get("card").filter(|c| truthy(c)) {
                        println!("{DIM}{}{RESET}", render_card(card).join("\n"));
                    }
                }
                "manager.caption" if field(&data, "role") == "manager" => {
                    println!("{RED}{}{RESET}", field(&data, "text"));
                }
                "manager.navigate" => {
                    let target = data
                        .get("session")
                        .or_else(|| data.get("project"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("a view");
                    println!(
                        "{DIM}(the Manager asked to open {target}; the CLI has no screen){RESET}"
                    );
                    let body = json!({
                        "stream_id": watch_stream,
                        "request_id": data.get("request_id").cloned().unwrap_or(Value::Null),
                        "ok": false,
                        "reason": "the CLI has no screen to move",
                    });
                    let _ = watch_client.post("/api/manager/navigate/result", &body).await;
                }
                "manager.state" => {
                    if let Some(error) = data.get("error").filter(|e| truthy(e)) {
                        println!(
                            "{RED}{} {}{RESET}",
                            field(error, "message"),
                            field(error, "fix")
                        );
                    }
                    if !data.get("active").is_some_and(truthy) {
                        return;
                    }
                    let phase = field(&data, "phase");
                    let _ = watch_idle.send(phase == "idle");
                }
                _ => {}
            }
        }
    });
    println!(
        "{DIM}nexus manager · {} · typed chat (/cancel, /exit){RESET}",
        field(&status, "model")
    );

    async fn say(
        client: &Client,
        stream_id: &str,
        text: &str,
        idle_tx: &tokio::sync::watch::Sender<bool>,
        idle: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        let _ = idle_tx.send_replace(false);
        client
            .post(
                "/api/manager/say",
                &json!({"stream_id": stream_id, "text": text, "source": "typed"}),
            )
            .await
            .map_err(flows::display_err)?;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let _ = idle.wait_for(|v| *v).await;
        Ok(())
    }

    let outcome: Result<()> = async {
        if let Some(text) = args.str("text").filter(|t| !t.is_empty()) {
            say(&client, &stream_id, text, &idle_tx, &mut idle_rx).await?;
            return Ok(());
        }
        while !watcher.is_finished() {
            let token = CancellationToken::new();
            let line = flows::read_answer(&format!("{BOLD}› {RESET}"), &token).await;
            let Some(line) = line else { return Ok(()) };
            let line = line.trim().to_string();
            if line == "/exit" || line == "/quit" {
                return Ok(());
            }
            if line.is_empty() {
                continue;
            }
            if line == "/cancel" {
                let result = client
                    .post("/api/manager/cancel", &json!({"stream_id": stream_id}))
                    .await
                    .map_err(flows::display_err)?;
                println!("{}", display(&result));
                continue;
            }
            if let Err(exc) = say(&client, &stream_id, &line, &idle_tx, &mut idle_rx).await {
                if let Error::Expected(message) = exc {
                    println!("{RED}{message}{RESET}");
                } else {
                    return Err(exc);
                }
            }
        }
        Ok(())
    }
    .await;
    let _ = client
        .post("/api/manager/stop", &json!({"stream_id": stream_id}))
        .await;
    watcher.abort();
    outcome?;
    Ok(0)
}

// -- chat and run --------------------------------------------------------------

async fn chat_line(client: &Client, session: &mut Value, text: &str, renderer: &Arc<Renderer>) -> Result<bool> {
    if text == "/exit" || text == "/quit" {
        return Ok(false);
    }
    let sid = field(session, "id").to_string();
    if text == "/continue" {
        flows::continue_turn(client, &sid, renderer).await?;
        return Ok(true);
    }
    if text == "/context" {
        let context = client
            .get(&format!("/api/session/{sid}/context"), &[])
            .await
            .map_err(flows::display_err)?;
        println!("{}", pretty(&context));
        return Ok(true);
    }
    if let Some(rest) = text.strip_prefix("/model") {
        let reference = rest.trim();
        if !reference.is_empty() {
            let model = if reference == "default" { "" } else { reference };
            *session = client
                .post(&format!("/api/session/{sid}/model"), &json!({"model": model}))
                .await
                .map_err(flows::display_err)?;
        }
        println!(
            "{DIM}{}  (/model default returns to the agent's own model){RESET}",
            describe_session(session)
        );
        return Ok(true);
    }
    if text == "/tools" {
        let tools: Vec<String> = session
            .get("tools")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let disabled: Vec<String> = session
            .get("disabled_tools")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        println!(
            "{DIM}tools: {} · switched off: {}{RESET}",
            if tools.is_empty() { "none".to_string() } else { tools.join(", ") },
            if disabled.is_empty() { "none".to_string() } else { disabled.join(", ") }
        );
        return Ok(true);
    }
    if let Some(rest) = text.strip_prefix("/agent") {
        let name = rest.trim();
        if !name.is_empty() {
            *session = client
                .post(&format!("/api/session/{sid}/agent"), &json!({"agent": name}))
                .await
                .map_err(flows::display_err)?;
        } else {
            let directory = field(session, "directory").to_string();
            let child = session.get("parent_id").is_some_and(truthy);
            agent_list(client, &directory, Some(child)).await?;
        }
        println!("{DIM}{}{RESET}", describe_session(session));
        return Ok(true);
    }
    flows::send(client, &sid, text, renderer).await?;
    Ok(true)
}

async fn cmd_chat(args: &Matches, chat: bool) -> Result<i32> {
    let client = connect().await?;
    let wire_file = match args.str("wire_file").filter(|s| !s.is_empty()) {
        Some(path) => Some(File::options().append(true).create(true).open(path).map_err(|e| Error::expected(e.to_string()))?),
        None => None,
    };
    let renderer = Arc::new(Renderer::new(args.flag("wire"), wire_file));
    let open = open_args(args);
    if !chat {
        let session = flows::open_session(&client, &open).await?;
        let sid = field(&session, "id").to_string();
        let prompt = args.str("prompt").unwrap_or("");
        flows::send(&client, &sid, prompt, &renderer).await?;
        println!("{DIM}session {sid}{RESET}");
        return Ok(0);
    }
    let mut session = flows::open_session(&client, &open).await?;
    println!(
        "{DIM}nexus · {} · {} · session {}  (/continue, /context, /tools, /agent, /model, /exit){RESET}",
        describe_session(&session),
        field(&session, "directory"),
        field(&session, "id")
    );
    let sid = field(&session, "id").to_string();
    let messages = client
        .get(&format!("/api/session/{sid}/message"), &[])
        .await
        .map_err(flows::display_err)?;
    for message in messages.as_array().cloned().unwrap_or_default() {
        let text: String = message
            .get("parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter(|p| field(p, "type") == "text")
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        let role = field(&message, "role");
        if !text.is_empty() && (role == "user" || role == "assistant") {
            let excerpt: String = text.chars().take(200).collect();
            println!(
                "{DIM}{} {excerpt}{RESET}",
                if role == "user" { "›" } else { " " }
            );
        }
    }
    loop {
        let token = CancellationToken::new();
        let line = flows::read_answer(&format!("{BOLD}› {RESET}"), &token).await;
        let Some(line) = line else { return Ok(0) };
        let text = line.trim().to_string();
        if text.is_empty() {
            continue;
        }
        match chat_line(&client, &mut session, &text, &renderer).await {
            Ok(true) => {}
            Ok(false) => return Ok(0),
            Err(Error::Expected(message)) => {
                println!("{RED}{message}{RESET}");
            }
            Err(other) => return Err(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_and_price_formatting_matches_python() {
        assert_eq!(tokens_text(Some(1_000_000)), "1M");
        assert_eq!(tokens_text(Some(128_000)), "128k");
        assert_eq!(tokens_text(Some(200_000)), "200k");
        assert_eq!(tokens_text(None), "?");
        assert_eq!(price_text(Some(3.0)), "$3");
        assert_eq!(price_text(Some(0.25)), "$0.25");
        assert_eq!(price_text(Some(15.0)), "$15");
        assert_eq!(price_text(None), "?");
        assert_eq!(py_g(1_000_000.0, 3), "1e+06");
    }

    #[test]
    fn render_card_prints_plain_lines() {
        let card = json!({"type": "sessions", "title": "Sessions",
            "rows": [{"n": 1, "handle": "s1", "title": "First", "project": "p", "state": "idle", "why": "fresh"}],
            "more": 2});
        assert_eq!(
            render_card(&card),
            vec![
                "[sessions card - Sessions]",
                "  1. s1 - First [p, idle] (fresh)",
                "  +2 more"
            ]
        );
        let board = json!({"type": "board", "columns": {"in_progress": [], "done": [{"n": 2, "handle": "s2",
            "title": "T", "project": "p", "state": "s"}]}, "more": {"in_progress": 0, "done": 1}});
        assert_eq!(
            render_card(&board),
            vec!["[board card]", " in progress: none", " done: 1 (+1 more)", "  2. s2 - T [p, s]"]
        );
        let approval = json!({"type": "approval", "handle": "m", "summary": "run bash", "clipped": true,
            "detail": "line one\nline two"});
        assert_eq!(
            render_card(&approval),
            vec!["[approval card]", "  m wants to run bash (clipped)", "    line one", "    line two"]
        );
    }

    #[test]
    fn mcp_headers_parse_both_forms() {
        let headers = mcp_headers_ordered(&["Authorization: Bearer x".into(), "X-Key=${env:K}".into()]).unwrap();
        assert_eq!(
            headers,
            vec![("Authorization".into(), "Bearer x".into()), ("X-Key".into(), "${env:K}".into())]
        );
        let error = mcp_headers_ordered(&["nope".into()]).unwrap_err().to_string();
        assert!(error.contains("must look like 'Name: value'"), "{error}");
        let map = mcp_headers(&["A=1".into()]).unwrap();
        assert_eq!(map.get("A").map(String::as_str), Some("1"));
    }

    #[test]
    fn the_help_lists_the_same_commands() {
        let help = build_parser().format_help();
        assert!(help.contains("    tui                 open the terminal client"));
        assert!(help.contains("    session (sessions)  sessions of the current project"));
        assert!(!help.contains("    chat"));
        assert!(help.contains("{tui,web,config,login,logout,status,migrate,models,doctor,perf,bench,workers,update,serve,voice,firecrawl,browser,search,pair,daemon,project,mcp,agents,agent,session,sessions,manager,workspace,chat,run,db} ..."));
    }
}
