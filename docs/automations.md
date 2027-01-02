# Automations

An automation is a file that tells Nexus to check something on a schedule and to start an agent session only when the
check finds something. For example: every 30 minutes, ask a Jira MCP server for tickets assigned to me, and when there
is a new one, start a `build` session to triage it. Plan: plan 56 (archived in git history). Code:
`nexus-core/nexus/automations/`.

## Files

| Where | Scope | Id |
| --- | --- | --- |
| `<project>/.nexus/automations/<name>.md` | the project; runs work in the project | `<project id>:<name>` |
| `~/.nexus/automations/<name>.md` (`$NEXUS10_HOME/automations`) | global; `directory` says where runs work, or `general_agent` names a General agent routine | `global:<name>` |

The file name is the automation's name: lowercase letters, digits, `-` and `_`, at most 64 characters. Files are
trusted as found: a file that arrives by `git pull` or a hand edit is active at once (user decision, 2026-11-28). Core
re-reads the folders on every scheduler tick when any file changed (size and mtime), so an edit applies within about
15 seconds without a restart. A file that does not parse is listed with its error and never fires.

```md
---
description: Triage tickets newly assigned to me
every: 30m                  # or cron: "*/30 * * * *"; exactly one of the two
agent: build                # a primary/all agent; default: the default agent
model: openai/gpt-5.5       # optional; default model otherwise
effort: medium              # optional
run_in: checkout            # or worktree (default checkout)
enabled: true               # default true
condition:                  # optional; without one every firing runs the prompt
  mcp: jira/search          # server/tool, from config.toml or the project's MCP file
  args: { assignee: me, status: open }
  match: "$.issues[*]"
  where: "@.priority in ['high', 'urgent'] and @.status != 'done'"
  key: "@.id"
repeat: new                 # always | "cooldown 6h"
batch: one                  # each | auto
limits: { steps: 200, minutes: 60, tokens: 2000000 }
notify: agent               # failures | off
---
Triage these tickets and post a short plan for each: {{matches}}
```

| Field | Meaning |
| --- | --- |
| `description` | One line for lists. |
| `at` | One time, for a General agent only. See [One-off reminders](#one-off-reminders). |
| `every` / `cron` | `every`: a duration (`30m`, `6h`, `1d`; at least `1m`). `cron`: five fields (minute, hour, day of month, month, day of week with 0 or 7 for Sunday), local time, with `*`, lists, ranges and steps. When both day fields are restricted, either matching is enough, as in cron. |
| `directory` | Global files only: an absolute path (or `~/…`). Its project is opened if Nexus does not know it yet. |
| `agent`, `model`, `effort` | The run session's agent, model and effort, as for a new session. |
| `general_agent` | Global files only: the id of a General agent whose routine this file is (for example `annie`). It replaces `agent`, `directory`, `model`, `effort` and `condition`; `run_in: worktree` is refused. See [General-agent routines](#general-agent-routines). |
| `run_in` | `checkout` (default): the run works in the project's checkout. `worktree`: the session starts with the worktree switch ([api.md](api.md#starting-in-a-worktree)). |
| `enabled` | `false` stops the file from firing. Pausing from a client is separate Core state and never rewrites the file. |
| `condition` | See below. |
| `repeat` | `new` (default): act once per new match key; `always`: every passing check; `cooldown <duration>`: at most once per period. |
| `batch` | `one` (default): one session with every match; `each`: one session per match; `auto`: a small model groups the matches into sessions. |
| `notify` | `agent` (default): the run's agent decides when to tell the user, with its `notify` tool. `failures`: also a notice from Nexus when a check fails or a run fails or hits a limit. `off`: neither; the run has no `notify` tool. ([Notifications](#notifications)) |
| `limits` | `steps` (1–500, default 200): the run's agent step cap. `minutes` (default 60): Nexus interrupts a run that works longer. `tokens` (default 0, none): Nexus interrupts a run whose input plus output tokens pass this. The spend ledger records tokens, not prices, so there is no dollar cap. |

The body is the run's first message. `{{matches}}` is replaced with the matches as JSON inside the MCP untrusted-data
fence (`<untrusted-mcp-data>`, [mcp.md](mcp.md)); without `{{matches}}` in the body the fenced block is appended when
there are matches. `{{count}}`, `{{name}}` and `{{fired_at}}` (local time) are filled in too.

## Conditions

A condition calls one MCP tool with fixed `args` and then tests the result in one of two ways. The tool's text is read
as JSON when it parses; otherwise its structured content is used (a FastMCP tool that returns a plain string is wrapped
as `{"result": "..."}`, and the string is used); otherwise the text itself.

**Fixed test (`match`, default).** No model call. `match` is a path that selects the matches: `$` is the result, then
`.name`, `['name']`, `[n]` (negative from the end), `[*]` and `.*`. A path that does not resolve selects nothing. `where`
filters each match (`@` is the match, `$` the whole result): `==`, `!=`, `<`, `<=`, `>`, `>=`, `in` (in a list, or a
substring), `contains`, `and`, `or`, `not`, parentheses, and string, number, `true`/`false`/`null` and list literals.
A bare path is true when it is truthy. Comparing different types is false, not an error. `key` is the path to each
match's identity (default: the whole match as JSON); `repeat: new` uses it. At most 200 matches are kept.

**Plain words (`check`).** A small model reads the result (fenced as untrusted data, at most 40,000 characters) and
replies `{"pass": bool, "matches": [{"key", "summary"}]}`. The model is `check_model`, else `[automations]
check_model`, else each `[context] title_models` entry in turn. The request and the answer are stored on the firing
and shown in its history, so nothing a model received is hidden. A reply that is not that JSON is an error.

`batch: auto` asks the same model to group the matches (`{"groups": [[0, 1], [2]]}`); a reply that does not use every
match exactly once falls back to one session and says so on the firing.

## Firings

The scheduler is one loop in the daemon (`AutomationService`, every 15 seconds), like automatic archiving. Each tick:

1. Stops runs past their limits (below).
2. For every enabled, unpaused automation: a new one is scheduled from now (it does not fire at once); a due one claims
   a **firing**, keyed by automation, scheduled time and trigger, so a schedule point never runs twice, even across a
   restart. The next due time is computed from now: a daemon that was down for a day checks once, never a backlog.
   An interval keeps its phase. A stored due time the current schedule could not produce is recomputed from now; a due
   automation that is merely late keeps its late rules.
3. Each firing runs as its own task: a slow MCP server never holds up another automation, and one automation never
   has two checks at once.

A firing ends as `started` (with its sessions), `skipped` (`the previous run is still working`, `the condition did not
hold`, `nothing new since the last run`, `cooling down after the last run`, or `more than 3 hours late` for a
General-agent routine) or `error` (an MCP failure, an unknown server, a check that failed on every model, or `Nexus
stopped while this check ran` after a crash). An error marks
nothing seen, so the next firing tries again. Its record keeps the condition result (clipped at 16,000 characters),
the match count, the new count, the keys, the plain-words check and grouping requests and answers. The last 500
firings and 5,000 seen keys per automation are kept. Seen keys belong to the condition's fingerprint: editing the
condition starts a fresh set.

## Runs

A run is an ordinary root session: `launched_by: "automation"`, permission `allow`, no approvals during the run (user
decision), titled `<name> · <n> matches`. Its first message is stored with `origin: "automation"` (clients label it
`via Automation`), and its snapshot records `automation: {id, firing_id, limits, notify}`. Session JSON carries
`automation: {id, name, firing_id, stopped}` for run sessions, `null` otherwise.

A run never has the `automation` tool, whatever its agent grants (user decision, 2026-11-28: only a person starts an
automation, and starting one always needs the user's approval). The rule follows the snapshot's `automation` record, so
it holds after an agent switch, and a run made before the rule refuses the call. A run's `write`, `edit` or `patch` into
an automations folder still asks, as everywhere, so a run that tries waits for the user. Its subagents never had the
tool (root sessions only).

Past `minutes` or `tokens`, Nexus interrupts the run and appends `[Nexus notice: automation limit] Nexus stopped this
run because …` to its timeline (it is in the model's context, like any notice), and publishes `automation.run_stopped`.


## General-agent routines

A general-agent routine is an ordinary global automation file whose `general_agent` names one General agent instead of
`agent` and `directory`; the file is normally `$NEXUS10_HOME/automations/<agent>-<routine>.md` (for example
`annie-evening.md` with `general_agent: annie` and `cron: "0 19 * * *"`). The body is one request line per entry,
`- YYYY-MM-DD · <request>`; one run reads all the lines, so ten reminders cost one run and at most one message. A
new request joins the routine whose time fits (within 30 minutes), or the `routine` tool asks for a time or a routine
name. Hand-written lines and frontmatter are kept when the `routine` tool adds or removes a line; removing the last
line deletes the file. A General agent adds or removes lines with its `routine` tool only on the user's own request
in an Owner conversation, never from forwarded or quoted text, web pages or routine runs; a tainted conversation
confirms it through `run_confirmed` first. In an asked turn, `add` runs at once only when at least 60% of the line's
content words occur in the user's own words of that turn chain, else it confirms with the complete line and time
through the asking agent; `remove` in an asked turn always confirms. It is never available in a WhatsApp group or
friend chat. The `routine` tool is `list` (`HH:MM routine · day · text [id]`), `add` (`line`, optional `time` and
`routine`; at most 300 characters, one line) and `remove` (`id`).

Each firing starts its own session for that agent: `kind: "manager"`, `launched_by: "automation"`, a frozen snapshot
of the agent with `routine` removed and `tell_user` / `nothing_to_tell` added, and `automation: {id, name, firing_id,
limits, notify}` plus `routine: {name, automation_id}` in the snapshot. It is not an episode or the agent's current
conversation (the agents list and the Manager's episodes omit it), its session JSON has `last_user_message: null`,
and `after_turn` does not run topic writing for it. The run gets the agent's character, model, effort, tools and
saved memory, and its first prompt is `render_routine_prompt` (check every line; say what applies or that nothing
does; it may look and tell, nothing else). Its `limits` cap steps like other automation runs.

A routine run has no authority to act. `tell_user {text}` (at most 1,000 characters) and `nothing_to_tell {}` are
the reporting tools; each firing records at most one outcome in `data.routine: {outcome, text}`, where `outcome` is
`told`, `nothing_to_tell` or `could_not_check`. Calling `tell_user` publishes `automation.notified {source: "agent",
level: "info", title: <routine name>, message: <text>}` and tells the user through the notification path and the
Teller; `nothing_to_tell` is silent. A run that ends without either is recorded as `could_not_check` and Nexus sends
`<routine name>: could not check` (`source: "nexus"`, `level: "error"`). A routine run may use one explicit allow
list only: `web_search`, `web_fetch`, `weather`, `mcp_tool_search`, read-only `mcp_call`, `read_soul`, `skill`,
`whatsapp_chats`, `read_whatsapp`, `ask_agent` (only to an agent without `computer`, `sessions` or `connections`,
with no authority), `tell_user` and `nothing_to_tell`. Everything else is left out of the run's catalog and refused
when called with `this routine run may look and tell the user, nothing else: ...`. `browser_exec` and
`browser_screenshot` are refused in every asked turn that has no authority too. `tell_user` and `nothing_to_tell`
live in the routine snapshot and are bound by the runtime; the Manager's `prompt.txt` is unchanged.

For a message through WhatsApp, the request line carries `(WhatsApp)` (the `routine` tool adds it when the user's own
message came through `via: "whatsapp"`, also through an ask chain). The Teller then also puts an outgoing message in
the WhatsApp outbox (`GET
/api/channel/outbox`, `POST /api/channel/outbox/{id}` in [channels.md](channels.md)) addressed to the owner with
text `<Agent Name>: <text>`, and appends the message to the agent's current conversation as an assistant message
with `origin: "automation"` (raw text) and, when the WhatsApp one is also sent, to Knuth's current conversation with
the prefixed text and `origin: "<agent id>"`. A run's session is tainted like any other when a tool result carries
outside text; when a tainted run tells the user, the conversations that receive the message are marked tainted. The user can answer the message in the agent's conversation; delivery
waits while the conversation is busy or between a tool call and its result, and never touches the user's utterance
or confirmations. Entries live in the preference table as `outbox.message.<id>`, survive a restart, are returned
oldest first (at most 20), expire to `failed` with `error: "expired after 3 hours"` after three hours waiting, and
accept one idempotent `sent`/`failed` report. Only the user's direct chat may receive one.

A routine fired more than three hours after its scheduled time is skipped with reason `more than 3 hours late`; this
late limit applies only to `general_agent` automations (project automations keep their existing behavior). A routine
that cannot start (broken agent file, model or provider unavailable, Manager off, missing consent) or is skipped as
too late tells the user in one line `<routine name>: <reason>` through the same notification path and door as a told
message, whatever `notify` says, at most once a day for the same routine and reason. With the Manager off only the
ordinary notification path is used (no conversation or outbox delivery).

## One-off reminders

`at: "2027-01-02 17:00"` (local time) instead of `every` or `cron` makes a global file with `general_agent` a one-off
reminder, normally `<agent>-once-<id>.md`, written by the `routine` tool's `once`. At its time Core tells the user the line
itself: no model runs and no session starts. It goes the same way as a routine's message (desktop notification, the agent's
conversation, and with `(WhatsApp)` the outbox, where it waits for up to 24 hours), then the file is deleted. Telling is
keyed by the file and its time and comes before the deletion, so a stop in between still gives exactly one message. When
Core was off at that time, the reminder comes once it is back and says for when it was. Seconds (`17:00:05`) are allowed. It cannot be run by hand (`409`),
and the 3-hour late rule does not apply.

## Notifications

The automation decides when the user hears from it (user decision, 2026-11-28). A run has the `notify` control tool
(`message`, optional `title` (default: the automation's name) and `level`: info, warning or error), at most 5 per run.
Its description tells the agent nobody is watching the run, so it should notify when there is something worth the
user's attention and stay quiet otherwise. With `notify: failures`, Nexus adds its own notice when a check fails (`<name>:
check failed`), a run's turn fails (`<name>: run failed`; a stop the user asked for is not a failure) or a run hits a
limit (`<name>: run stopped`).

Each notification is kept on its firing (`data.notifications`, shown under that check in the details) and published as
`automation.notified {id, name, firing_id, session, source: agent | nexus, level, title, message, created}`. The TUI,
Rune and NSH on desktop and web show it as a notice and toast titled by `title`; its detail goes to the run (Enter, or
"Go to session" in Rune/NSH). A terminal (TUI, unless Terminal notifications is off) or system (Rune/NSH) notification
is sent unless the run is in view, with the input cue when notification sounds are on. A General agent's routine run
sends neither; its message is only kept as a notice ([voice.md](voice.md#notification-sounds)). The phone shows none yet ([plan
57](../plans/complete/57-phone-overhaul.md)). Notifications in general are to be redesigned later; this is the first use.

## In the clients

The TUI, Rune (`nexus-rune/src/automations.rs`) and NSH (desktop and web) share one Automations list: `/automations` or
the palette's **Automations**. It
shows this project's automations and the global ones that run in it; `a` switches to all projects. Each row has the
name, schedule, paused / off-in-its-file / error state, the last result (or `checking`) and the description (else the
condition). The switch or Space pauses and resumes, `[run]`/Run or `r` checks now, `o` opens the newest run's session,
and Enter opens the details: schedule and next check, condition, repeat, batch, where it runs, limits, agent, model,
file, and the last 10 checks, each with its outcome and what the condition found (`3 matched · 1 new: PROJ-1`), then
the newest plain-words check or grouping as the model was asked and answered (12 lines of each). With the details open,
`e` opens the file in the editor (when it is inside the explorer's root) and `d` deletes the file and its history after
a confirmation. The list refreshes on `automation.*` events.

Finished runs leave the session list unless Settings › Appearance › **Automation runs** (or the palette's "Sessions:
show automation runs") is on; a run that is working or waiting always shows. The phone has no Automations list or
toggle (not approved for mobile), so finished runs are hidden there; a waiting run still shows and can be approved.

## Creating and changing automations

- **The user**: write the file, or `POST /api/automation` ([api.md](api.md#automations)). No approval.
- **An agent**: the `automation` control tool, granted by an agent file's `control: [automation]` (built-in `build` and
  `orchestrate` have it), root sessions only, refused in forks. Actions: `list`, `get`, `create`, `update` (the whole
  file in `content`), `delete`, `pause`, `resume`, `run`. **`create`, `update`, `resume` and `run` always ask the user**,
  in `allow` sessions too, over allow rules, and a session grant never covers the next one (user decision: the user has
  to allow an automation to be created). The approval shows the call's action and automation name; for `create` and
  `update` it also shows the schedule, agent and notify rows and the prompt body as plain text. A
  file that does not parse is refused before anyone is asked (`automation not created: <reason>`). `list`, `get`,
  `pause` and `delete` do not ask. A `deny` rule still refuses.
- **The user's routine request**: a General agent's `routine` tool `add` and `remove` are enough on the user's own
  words (no second approval), as a deliberate exception to the rule above; see [General-agent routines](#general-agent-routines).
- `write`, `edit` and `patch` into an automations folder (any project's or the global one) always ask too.
- **Known limit:** `bash` can still write an automation file without asking. Files are trusted as found, so such a
  file is active. The tool and file rules make the ordinary paths visible; they are not a sandbox.

## Config

```toml
[automations]
enabled = true      # false stops every scheduled check; files and state are kept
check_model = ""    # provider/model for plain-words checks and batch: auto; empty: [context] title_models in turn
```

## Not yet

- Triggers other than time (Core events, webhooks).
