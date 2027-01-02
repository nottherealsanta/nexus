//! The `automation` control tool: an agent lists, reads, creates and changes automations.
//!
//! `create`, `update`, `resume` and `run` always wait for the user's approval, in every session and whatever the rules
//! or grants say ([`ASKING_ACTIONS`]; the runtime's approval enforces it). The approval shows the call's arguments, so
//! the user reads the whole file before it is written.

use nx_base::json::py_dumps;
use nx_types::{CoreError, ToolError, ToolSpec};
use serde_json::{Map, Value, json};

use super::files;
use super::service::AutomationService;

pub const NAME: &str = "automation";
pub const ACTIONS: [&str; 8] = ["list", "get", "create", "update", "delete", "pause", "resume", "run"];
pub const ASKING_ACTIONS: [&str; 4] = ["create", "update", "resume", "run"];

/// Whether a call of this tool waits for the user.
pub fn needs_approval(args: &Value) -> bool {
    args["action"].as_str().is_some_and(|a| ASKING_ACTIONS.contains(&a))
}

const FORMAT: &str = "The file is Markdown: YAML frontmatter, then the prompt each run sends. Fields: `description`; \
exactly one of `every` (30m, 6h, 1d) or `cron` (five fields, local time); `directory` (global automations only: an \
absolute folder the runs work in); `agent`, `model`, `effort`; `run_in` (checkout | worktree, default checkout); \
`enabled`; `condition` (optional): `mcp` (server/tool), `args`, then either `match` (a JSONPath such as $.issues[*]), \
with optional `where` (such as @.priority in ['high'] and @.status != 'done') and `key` (such as @.id), or `check` \
(plain words, judged by a small model; optional `check_model`); `repeat` (new | always | \"cooldown 6h\", default new: \
once per new key); `batch` (one | each | auto, default one); `limits` {steps, minutes, tokens}; `notify` (agent | \
failures | off, default agent: the run's agent decides when to notify the user with its `notify` tool; failures adds a \
notification when a run or check fails; off: none). In the body, {{matches}}, {{count}}, {{name}} and {{fired_at}} are \
filled in. Runs use allow permission.";

pub fn definition() -> ToolSpec {
    ToolSpec {
        name: NAME.into(),
        description: format!(
            "Manage Nexus automations: scheduled checks that start an agent session only when a condition holds. \
             `list` and `get` read them; `create` and `update` write a whole file; `delete`, `pause`, `resume`; `run` \
             checks one now. Creating, updating, resuming and running always wait for the user's approval, which shows \
             them the file. {FORMAT}"
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ACTIONS},
                "name": {"type": "string",
                         "description": "The automation's name (lowercase, digits, - or _); the file is <name>.md"},
                "scope": {"type": "string", "enum": ["project", "global"],
                          "description": "project (default): this session's project; global: ~/.nexus/automations"},
                "content": {"type": "string", "description": "create/update: the whole automation file"},
            },
            "required": ["action"],
            "additionalProperties": false,
        }),
    }
}

pub const NOTIFY: &str = "notify";
pub const TELL_USER: &str = "tell_user";
pub const NOTHING_TO_TELL: &str = "nothing_to_tell";
pub const MAX_TELL_CHARS: usize = 1000;
pub const NOTIFY_LEVELS: [&str; 3] = ["info", "warning", "error"];
pub const MAX_NOTIFY_CHARS: usize = 500;
pub const MAX_NOTIFY_TITLE_CHARS: usize = 80;
pub const MAX_NOTIFICATIONS_PER_RUN: usize = 5;

/// The tool an automation's run session has (and nothing else has): tell the user what the run found or did.
pub fn notify_definition() -> ToolSpec {
    ToolSpec {
        name: NOTIFY.into(),
        description: format!(
            "Notify the user from this automation run. Nobody is watching this session: it was started by an \
             automation and leaves the user's session list once it finishes, so a notification is how the user learns \
             what you found or did. Notify when something deserves their attention (a result they asked for, \
             something they must do, a problem you could not solve); do not notify when there is nothing to report. \
             One or two sentences; opening the notification opens this session. At most {MAX_NOTIFICATIONS_PER_RUN} \
             per run."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "message": {"type": "string",
                            "description": format!("What the user should know (at most {MAX_NOTIFY_CHARS} characters)")},
                "title": {"type": "string", "description": "A short title; default: the automation's name"},
                "level": {"type": "string", "enum": NOTIFY_LEVELS,
                          "description": "info (default), warning (needs a look) or error (something failed)"},
            },
            "required": ["message"],
            "additionalProperties": false,
        }),
    }
}

/// The tool a General agent routine run uses to tell the user what applies.
pub fn tell_user_definition() -> ToolSpec {
    ToolSpec {
        name: TELL_USER.into(),
        description: format!(
            "Tell the user what applies from this routine run. Write one short message; at most \
             {MAX_TELL_CHARS} characters and at most once per run. Call nothing_to_tell instead when \
             nothing applies."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "text": {"type": "string",
                         "description": format!("The message to the user (at most {MAX_TELL_CHARS} characters)")},
            },
            "required": ["text"],
            "additionalProperties": false,
        }),
    }
}

/// The tool a General agent routine run uses to say nothing applies.
pub fn nothing_to_tell_definition() -> ToolSpec {
    ToolSpec {
        name: NOTHING_TO_TELL.into(),
        description: "Say that nothing from this routine applies, so the user is not told anything. Call this or \
                      tell_user once before ending the run."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        }),
    }
}

fn when(stamp: &Value) -> String {
    match stamp.as_f64().filter(|s| *s != 0.0) {
        Some(stamp) => nx_base::time::local_iso(stamp, false),
        None => "not scheduled".into(),
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn line(item: &Value) -> String {
    let (id, scope) = (text(&item["id"]), text(&item["scope"]));
    if !text(&item["error"]).is_empty() {
        return format!("- {id} ({scope}): error: {}", text(&item["error"]));
    }
    let state = if item["paused"] == true {
        "paused".into()
    } else if item["enabled"] != true {
        "disabled in its file".into()
    } else {
        format!("next {}", when(&item["next_due"]))
    };
    let condition = match item["condition"]["summary"].as_str() {
        Some(summary) => format!("; condition {summary}"),
        None => "; no condition".into(),
    };
    let last = &item["last"];
    let tail = match last.is_object() {
        true => {
            let reason = text(&last["reason"]);
            let reason = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
            format!("; last {}{reason}", text(&last["status"]))
        }
        false => String::new(),
    };
    format!("- {id} ({scope}, {}, {state}{condition}{tail})", text(&item["schedule"]))
}

/// `(scope, id)` of the automation the call names.
fn resolve<'a>(args: &'a Value, project_id: &str) -> Result<(&'a str, String), String> {
    let scope = match &args["scope"] {
        Value::Null => "project",
        Value::String(s) if s.is_empty() => "project",
        Value::String(s) if s == "project" || s == "global" => s,
        _ => return Err("scope must be project or global".into()),
    };
    let name = files::check_name(&args["name"])?;
    Ok((scope, files::automation_id(scope, Some(project_id), name)))
}

fn execute_sync(service: &AutomationService, args: &Value, project_id: &str) -> Result<String, CoreError> {
    let action = text(&args["action"]);
    if action == "list" {
        let items = service.listing(Some(project_id))?;
        if items.is_empty() {
            return Ok("No automations in this project or globally.".into());
        }
        return Ok(items.iter().map(line).collect::<Vec<_>>().join("\n"));
    }
    let (scope, id) = resolve(args, project_id).map_err(CoreError::Invalid)?;
    match action {
        "create" | "update" => {
            let project = (scope == "project").then_some(project_id);
            let detail = service.write(scope, &args["name"], &args["content"], project, action == "create")?;
            let done = if action == "create" { "Created" } else { "Updated" };
            Ok(format!("{done} {} at {}.\n{}", text(&detail["id"]), text(&detail["path"]), line(&detail)))
        }
        "get" => {
            let detail = service.detail(&id)?;
            let recent: Vec<String> = detail["firings"]
                .as_array()
                .into_iter()
                .flatten()
                .take(10)
                .map(|f| {
                    let mut out = format!("  {}: {}", when(&f["started"]), text(&f["status"]));
                    if !text(&f["reason"]).is_empty() {
                        out += &format!(" ({})", text(&f["reason"]));
                    }
                    let sessions: Vec<&str> = f["sessions"].as_array().into_iter().flatten().map(text).collect();
                    if !sessions.is_empty() {
                        out += &format!(" sessions {}", sessions.join(", "));
                    }
                    out
                })
                .collect();
            let recent = if recent.is_empty() { "  none yet".into() } else { recent.join("\n") };
            let content = detail["content"].as_str().unwrap_or("None");
            Ok(format!("{}\nFile {}:\n{content}\nRecent checks:\n{recent}", line(&detail), text(&detail["path"])))
        }
        "delete" => {
            service.delete(&id)?;
            Ok(format!("Deleted {id}; its run sessions stay."))
        }
        _ => Ok(line(&service.set_paused(&id, action == "pause")?)),
    }
}

/// The tool's result text.
pub async fn run(service: &AutomationService, args: &Value, project_id: &str) -> Result<String, ToolError> {
    let fail = |e: CoreError| ToolError(e.message().trim_matches(['\'', '"']).to_owned());
    let Some(action) = args["action"].as_str().filter(|a| ACTIONS.contains(a)) else {
        return Err(ToolError(format!("action must be one of: {}", ACTIONS.join(", "))));
    };
    if action == "run" {
        let (_, id) = resolve(args, project_id).map_err(ToolError)?;
        let firing = service.run_now(&id).await.map_err(fail)?;
        let mut out = Map::new();
        for key in ["status", "reason", "sessions"] {
            out.insert(key.into(), firing[key].clone());
        }
        return Ok(py_dumps(&Value::Object(out), &Default::default()));
    }
    let (service, args, project_id) = (service.clone(), args.clone(), project_id.to_owned());
    tokio::task::spawn_blocking(move || execute_sync(&service, &args, &project_id))
        .await
        .map_err(|e| ToolError(e.to_string()))?
        .map_err(fail)
}
