# 56. Automations: scheduled, condition-gated agent runs

User request (2026-11-28): automations that run on a schedule (for example every 30 minutes), check a condition through
an MCP tool (a ticket assigned to me, rain in the forecast) and start an agent only when the condition is met. The
condition is set when the automation is made. Agents can make automations. Automations are listed like sessions, with
Project and All scopes, and are files under `.nexus`. Decided with the user the same day.

## Decisions (user, 2026-11-28)

- **Gate, then agent.** Each firing first evaluates the condition. Only a passing condition starts a session, and the
  matched data goes into its first message. A failing check starts nothing.
- **Conditions: deterministic by default, natural language optional.** Deterministic: call one MCP tool with fixed
  arguments and test the result (JSONPath selection plus simple comparisons); no model call. Natural language: a small
  model reads the tool result and answers yes/no with the matches.
- **Repeat policy per automation**, default `new`: act once per new match, identified by a `key` (for example the
  ticket id). `always`: every passing check. `cooldown: <duration>`: at most once per period.
- **Several matches in one check:** by default one session with all of them; an automation may instead let a small
  model decide how to split them into sessions.
- **Runs use `allow` permission.** No approvals during a run.
- **Creating an automation needs the user's approval**, including when an agent creates it.
- **Files are trusted.** Any automation file Core finds is active; one arriving by `git pull` or a hand edit needs no
  separate approval.
- **Storage and scope.** Project: `<repo>/.nexus/automations/*.md`. Global: `~/.nexus/automations/*.md` (under
  `$NEXUS10_HOME`), each naming its directory. The Automations list has Project and All scopes, like Sessions.
- **Where a run works:** set per automation; the default is the project checkout, `worktree` is the option.
- **Runs in the session list:** finished runs are ordinary sessions, hidden behind a session-list toggle that is off by
  default.

Implementation choices made while planning (not user decisions; revisit freely):

- The MCP target is written `server/tool`, the same spelling `mcp_call` uses.
- The spend cap is in **tokens** (`limits.tokens`, input + output), because the spend ledger (`session_usage`) records
  tokens, not prices. A dollar cap would need a price table Nexus does not have.
- Automation state lives in its own SQLite file, `$NEXUS10_HOME/automations.db`, as the recorder keeps its own store. The
  main store's schema and version are untouched.
- Pausing is Core state (a `paused` flag), not a rewrite of the file, so comments and formatting in a file are never
  changed by Nexus. The file's own `enabled: false` also stops it.

## Design

### File

Agent-file style: frontmatter plus the prompt. The file name is the automation's name (`ticket-triage.md`).

```md
---
description: Triage tickets newly assigned to me
every: 30m                  # or cron: "*/30 * * * *"; exactly one of the two
directory: ~/repos/app      # global files only; project files run in their project
agent: build                # a primary/all agent; default: the default agent
model: openai/gpt-5.5       # optional; default model otherwise
run_in: checkout            # or worktree (default: checkout)
enabled: true               # default true
condition:                  # optional; without one every firing runs the prompt
  mcp: jira/search          # server/tool from config.toml or the project's .mcp.json
  args: { assignee: me, status: open }
  match: "$.issues[*]"      # deterministic: each selected item is a match; none means fail
  where: "@.priority in ['high', 'urgent'] and @.status != 'done'"   # optional, per match
  key: "@.id"               # identity for repeat: new (default: the whole match)
  # check: "a ticket newly assigned to me"   # natural language instead of match/where
  # check_model: copilot/gpt-6-luna          # default: [automations] check_model
repeat: new                 # always | "cooldown 6h"
batch: one                  # each | auto (a small model groups the matches)
limits: { steps: 200, minutes: 30, tokens: 2000000 }
---
Triage these tickets: {{matches}}
```

Prompt placeholders: `{{matches}}` (the matches as JSON in an untrusted-data fence), `{{count}}`, `{{name}}`,
`{{fired_at}}`. With matches and no `{{matches}}` in the body, the fenced block is appended. A file that fails to parse
is listed with its error and never fires.

### Core modules (`nexus-core/nexus/automations/`)

| Module | Owns |
| --- | --- |
| `files.py` | Discovery (project `.nexus/automations/*.md`, global `<home>/automations/*.md`), frontmatter parsing and validation, `Automation` dataclass, stable id (`<project_id>:<name>` or `global:<name>`), condition fingerprint, prompt rendering |
| `schedule.py` | Duration parsing (`30s`, `30m`, `6h`, `1d`), 5-field cron (`*`, lists, ranges, steps; minute resolution, local time), next-fire computation |
| `condition.py` | JSONPath subset (`$`, `@`, `.key`, `['key']`, `[n]`, `[*]`, `.*`), the `where` expression (comparisons, `in`, `contains`, `and`/`or`/`not`, parentheses, literals), match extraction and keys |
| `store.py` | `automations.db`: `automation_state` (paused, next_due, last_fired), `firing` (idempotent per automation + scheduled time; status, reason, condition record, matches, check request/answer, sessions), `seen` (automation, fingerprint, key) |
| `service.py` | `AutomationService`: the scheduler loop (like `autoarchive.py`), firing pipeline, MCP call, natural-language check and batching via `oneshot`, starting run sessions, limit watchdog, events, API helpers |
| `tool.py` | The `automation` control tool's definition and runner |

### Firing pipeline

1. **Due.** The loop (every 15 s) re-scans files (cheap: mtime/size stamps) and, for each enabled, unpaused, valid
   automation whose `next_due` has passed, claims a firing row keyed `(automation id, scheduled time)`. A unique key
   makes a firing happen once even across a restart. `next_due` then moves to the next schedule point after *now*, so a
   daemon that was down checks once on start and never replays a backlog.
2. **Overlap.** If a session from this automation's previous firing is still working (turn running, waiting or holding
   input), the firing is `skipped` with reason `previous run still working`.
3. **Condition.** None: one match-less run. MCP: connect the server (project scope first, then global), call the tool,
   take `structuredContent`, else the text content parsed as JSON, else the text as a string. Deterministic: select
   `match`, filter with `where`, key each match. Natural language: one request to the check model with the condition,
   the fenced result and a strict JSON reply contract `{"pass": bool, "matches": [{"key": str, "summary": str, ...}]}`;
   the request and reply are stored on the firing.
4. **Repeat.** `new`: drop matches whose key is in `seen` for the current condition fingerprint; none left is
   `skipped: nothing new`. `always`: keep all. `cooldown`: `skipped: cooldown` until the period since the last started
   firing has passed.
5. **Batch.** `one`: one session with every match. `each`: one session per match. `auto`: the check model returns groups
   of match indexes (validated: every index once); its request and reply are stored too.
6. **Run.** For each group: create a root session (`launched_by: "automation"`, permission `allow`, the file's agent,
   model and `run_in`), cap its agent steps, send the rendered prompt with `via="automation"` (stored as
   `origin: "automation"`). Record the session on the firing, mark the keys seen, publish `automation.fired`.
7. **Limits.** The watchdog interrupts a run session past `minutes` or `tokens` and records why on the firing; steps
   are the agent's own step cap.
8. **Errors.** An MCP or check-model failure is `error` with the reason; nothing is marked seen, so the next firing
   tries again.

### Agent creation and the approval

- `automation` is a control tool an agent file may grant (`control: [automation]`); the built-in `build` and
  `orchestrate` agents get it. Root sessions only.
- Actions: `list`, `get`, `create`, `update`, `delete`, `pause`, `resume`, `run`. `create`/`update` take `scope`
  (`project` | `global`), `name` and the full file `content`, validated before asking.
- `create`, `update`, `resume` and `run` **always ask**, in every session, `allow` included, and a grant never covers
  them (every call is asked once). A `deny` rule still refuses. The approval card shows the call's arguments, so the
  user sees the whole file. `list`, `get`, `pause` and `delete` do not ask.
- `write`, `edit` and `patch` on a path inside an automations folder always ask too.
  **Known limit:** `bash` can still write such a file without asking; documented, as the Manager's authority limit is.

### API and events

| Route | Does |
| --- | --- |
| `GET /api/automation?project=<id>` | List (all scopes when `project` is omitted): file, parse error, schedule, next check, last firing, paused |
| `GET /api/automation/{id}` | One automation with its file text and the last 50 firings |
| `POST /api/automation` | Create `{scope, project?, name, content}` (the user, so no approval) |
| `PUT /api/automation/{id}` / `DELETE` | Replace the file / delete it and its state |
| `POST /api/automation/{id}/pause`, `/resume`, `/run` | Pause, resume, fire now |

Events (no session): `automation.updated` (list changed), `automation.fired` (a firing finished: status, reason,
sessions). Session JSON gains `automation: {id, name, firing_id}` for run sessions.

### Clients (TUI and NSH together)

- An **Automations** list next to Sessions, with Project/All scopes: name, schedule, condition summary, next check,
  last result (skipped / started / error), enabled. Opening one shows its file, its run history (each check with its
  condition result, and for natural-language checks the model's input and answer) and links to the run sessions.
  Actions: pause/resume, run now, edit (opens the file in the editor), delete.
- The session list gets a **Show automation runs** toggle, off by default; run sessions carry an automation marker
  and their first message reads `via Automation`.
- Creation approvals use the normal approval card, showing the full file that will be written.

### Mobile

Approving an automation's creation works on the phone through the compact card, as every approval does. Run sessions
behave like any session. Neither an Automations list nor the session-list toggle on mobile has been approved; ask
before adding them.

## Steps

- [x] A. `files.py` + `schedule.py`: format, validation, discovery, ids, rendering; cron and durations. Tests.
- [x] B. `condition.py`: JSONPath subset, `where` expressions, keys. Tests.
- [x] C. `store.py`: tables, idempotent firing claim, seen keys, state. Tests.
- [x] D. `service.py`: loop, due/overlap/restart rules, MCP condition, repeat, batch one/each, run sessions
  (`launched_by`, `origin`, steps cap, worktree), watchdog (minutes/tokens). Fake-clock tests with a real stdio MCP
  fixture (`tests/fixtures/mcp_tickets_fixture.py`) and a scripted provider.
- [x] E. Natural-language check and `batch: auto` through `oneshot`, recorded on the firing. Offline tests with a
  scripted provider (a real-provider check needs the user's approval).
- [x] F. `automation` control tool, forced approval, folder write rule, built-in agents; tests.
- [x] G. HTTP API, events, session JSON `automation`; `docs/automations.md`, api/agents/tools/daemon/development/config
  docs, docs index. Tests.
- [x] H. TUI and NSH: Automations list, detail and history, session-list toggle, `via Automation` label, approval card
  content; paired screenshots per the parity skill.

## Progress log

- 2026-11-28: plan detailed; implementation started.
- 2026-11-28: A–E landed in `nexus-core/nexus/automations/` and wired into `Runtime` (`runtime.automations`, started
  with maintenance, stopped at shutdown; session JSON `automation`). `[automations] enabled` / `check_model` config.
  `tests/test_automations.py`: 27 pass. Found while testing: a FastMCP tool that returns a string has
  `structuredContent = {"result": "..."}`, so the condition reads the text as JSON first, then structured content.
  The limit check runs at the start of each tick, so a run past its limit is stopped before the next check looks for
  overlap. Run times use the service clock.
- 2026-11-28: F–G landed. `automation` control tool (`nexus/automations/tool.py`), granted to built-in `build` and
  `orchestrate`, refused in forks. `Runtime._always_asks` forces an approval for `create`/`update`/`resume`/`run` and
  for `write`/`edit`/`patch` into an automations folder, over `allow` sessions, allow rules and session grants; a
  broken file is refused before the user is asked. HTTP routes under `/api/automation`; the CLI session list labels
  automation runs. `tests/test_automation_tool.py`: 3 pass. Docs: `docs/automations.md` (new), api, config, agents,
  tools, daemon, development, docs index.
- 2026-11-28: full Core suite 2,436 passed, 21 skipped; Ruff clean. Existing tests updated for the new `automation`
  tool in `build`/`orchestrate` tool lists. The first file read after start publishes no `automation.updated`.
- Step H not started: the working tree holds another session's uncommitted TUI/NSH changes in the same files an
  Automations list would touch (`nexus-tui/src/app.rs`, `ui.rs`, `render.rs`, `nexus-nsh/src/store.ts`, a new
  `entry-list.tsx`). Start H once that work is committed, so the two changes do not mix.

- 2026-11-28: H landed. TUI `src/app/automations.rs` and NSH `src/automations.ts` + `src/ui/automations.tsx` share
  the entry list; `sessions.automation_filter` / `appearance.show_automation_runs` hide finished runs (a working or
  waiting run always shows); `via Automation` on run messages. Edit opens the file only when it is inside the
  explorer's root (otherwise a toast names the path). The hint row fits the 88-column modal only without the arrows
  hint, and an open entry swaps the list keys for `e edit · d delete`. Both commands are desktop-only on the phone.
  Approval-card content for `automation create` is the normal card's arguments (not changed here).

- 2026-11-28: notifications and run tools (user decisions the same day, below). Runs lose the `automation` tool and
  get `notify`; `notify: agent | failures | off` in the file; `automation.notified` events, kept on the firing; TUI and
  NSH notice, toast (its detail goes to the run), terminal/system notification and the input cue. NSH alerts gained the
  TUI's "go to session" for an alert from a session. The phone shows none (plan 57).

## Decisions (user, 2026-11-28, second round)

- **The automation decides when to notify**: the run's agent calls `notify`. Notifications as a whole will be
  overhauled later; this is the first use.
- **Per file:** `notify:` overrides it (`agent` default, `failures`, `off`).
- **Where:** in-app notice and toast, terminal/system notification, and the notification sound.
- **Runs never have the tool to start an automation.** An automation always requires a person's approval.
- **The phone waits** for its overhaul ([57](../57-phone-overhaul.md)), dated later.

## Open

- The general notifications overhaul (the user's, not scheduled).
- Phone parts: [57](../57-phone-overhaul.md).
