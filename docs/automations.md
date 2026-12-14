# Automations

An automation is a file that tells Nexus to check something on a schedule and to start an agent session only when the
check finds something. For example: every 30 minutes, ask a Jira MCP server for tickets assigned to me, and when there
is a new one, start a `build` session to triage it. Plan: plan 56 (archived in git history). Code:
`nexus-core/nexus/automations/`.

## Files

| Where | Scope | Id |
| --- | --- | --- |
| `<project>/.nexus/automations/<name>.md` | the project; runs work in the project | `<project id>:<name>` |
| `~/.nexus/automations/<name>.md` (`$NEXUS10_HOME/automations`) | global; `directory` says where runs work | `global:<name>` |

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
| `every` / `cron` | `every`: a duration (`30m`, `6h`, `1d`; at least `1m`). `cron`: five fields (minute, hour, day of month, month, day of week with 0 or 7 for Sunday), local time, with `*`, lists, ranges and steps. When both day fields are restricted, either matching is enough, as in cron. |
| `directory` | Global files only: an absolute path (or `~/…`). Its project is opened if Nexus does not know it yet. |
| `agent`, `model`, `effort` | The run session's agent, model and effort, as for a new session. |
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
   An interval keeps its phase.
3. Each firing runs as its own task: a slow MCP server never holds up another automation, and one automation never
   has two checks at once.

A firing ends as `started` (with its sessions), `skipped` (`the previous run is still working`, `the condition did not
hold`, `nothing new since the last run`, `cooling down after the last run`) or `error` (an MCP failure, an unknown
server, a check that failed on every model, or `Nexus stopped while this check ran` after a crash). An error marks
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
is sent unless the run is in view, with the input cue when notification sounds are on. The phone shows none yet ([plan
57](../plans/57-phone-overhaul.md)). Notifications in general are to be redesigned later; this is the first use.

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
