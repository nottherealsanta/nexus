# Agents

An agent is a Markdown file. The frontmatter says how a session should run,
and the body is the system prompt. The idea comes from OpenCode's agent files,
cut down. Code: `nexus-core/nexus/agents.py`; built-ins:
`nexus-core/nexus/builtin_agents/`.

```markdown
---
description: Reviews code without changing it   # required
mode: subagent                                   # primary | subagent | all (default all)
model: copilot/claude-sonnet-5                   # preferred model
effort: high                                     # preferred reasoning effort
tools: [read, bash]                              # allowed task tools; omit for all
control: [session, fork]                        # control tools; none unless listed
steps: 20                                        # max loop steps per turn (default 500)
---
You review code. Point out bugs and risks; do not edit files.
```

| Key | Type | Meaning |
| --- | --- | --- |
| `description` | string, required | What the agent is for. Shown in lists, and later used to pick an agent for a sub agent. |
| `mode` | `primary`, `subagent`, `all` | Where the agent may run: `primary` only as a root session, `subagent` only as a sub agent, `all` both. Enforced when a session is created or its agent is changed. Default `all`. |
| `color` | colour name or `#rrggbb` | A hint for clients (agent chips and tabs). Served by `/api/agent`; not part of the prompt. |
| `model` | `provider/model` | A new root session uses this unless the user chose a model for this agent or supplied one for the new session (see [daemon.md](daemon.md#model-selection)); a subagent without a configured pool uses it. |
| `effort` | string | Used when the session has no effort of its own. |
| `tools` | list of tool names | The only tools the model is offered. Omit it for every tool. An unknown name makes session creation fail with a clear error. |
| `delegates` | list | Agent names `session` may launch; default (with `session`) every sub-agent-eligible agent. `build` lists `[quick, scout]`. An unknown name is a load error. `message_session` stays derived from `session`. |
| `control` | list | Control tools an agent may grant explicitly: `session` (starts named sub agents; `build` and `orchestrate` grant it) and `fork` (starts a fork of the calling session; `build` grants it) and `automation` (manages automations; `build` and `orchestrate` grant it, and its writes always ask the user, [automations.md](automations.md#creating-and-changing-automations)). Never implied: omitting `tools` does not grant it. Sub agents get them only by depth (below). Workspace controls are granted separately to new sessions (see below). |
| `steps` | 1–500 | Max model calls per turn. |
| `permission` | map `rule: ask \| deny` | Rules that narrow what the user's config allows: `"bash(git push*)": deny`, `web_fetch: ask`. `allow` is refused here, since an agent never widens. Frozen into the session snapshot. See [tools.md](tools.md#permission-rules). |

Any other key is an error, so a typo is never silently ignored.

## Where agents come from

The file name is the agent name (`review.md` → `review`: lowercase letters,
digits, `-` and `_`). A later source replaces an earlier one with the same name:

1. **built-in:** `nexus-core/nexus/builtin_agents/*.md`
2. **global:** `~/.nexus/agents/*.md`
3. **project:** `<project>/.agents/agents/*.md`

Nexus never copies the built-ins into `~/.nexus/agents` on its own: a global file with a built-in's name exists only
because the user chose to customize that agent, and it then shadows every later change to the built-in.
`nexus agents reinit` removes such copies (moving them to a backup) so the built-ins apply again.

`GET /api/agent` and `GET /api/agent/{name}` report, on every agent, `builtin` (a built-in of that name exists),
`customized` (`builtin` and `<home>/agents/<name>.md` exists), `outdated` (`customized`, the manifest recorded
the built-in's hash at copy time, and the shipped file has changed since; false when no hash was recorded) and
`custom_path` (the global file when customized, else `null`). A project file still wins when it exists,
independently of these fields. The manifest `<home>/agents/.overrides.json` records each customization's
built-in hash; it is a dot-file, so the `*.md` loader never reads it.

## Customize and reset

`POST /api/agent/{name}/customize` copies the built-in to `<home>/agents/<name>.md` and records its hash (404 when
there is no built-in, 409 when the file already exists). It returns the agent detail in the same shape as
`GET /api/agent/{name}`, honoring the same `project` or `directory` query. `POST /api/agent/{name}/reset` moves
that file to `<home>/backups/agents-<time>/` and drops its manifest entry; it returns `{"backup": "<moved file>"}`
(404 when there is no built-in or no copy). Both publish `agents.changed`. The copy belongs to the user: it
shadows later changes to the built-in, and `outdated` says when the shipped file has moved on.

Installs that predate the manifest are cleaned once. On startup, before serving, Core moves every
`<home>/agents/<name>.md` that names a built-in into `backups/agents-<time>/` and writes an empty manifest. Once
the manifest exists, startup leaves the folder alone, so a file made by hand or by customize stays. A failed
cleanup is logged and startup continues; the manifest is written only after every move succeeded.

Files are read when a session is created. An edit, addition or deletion applies
to new sessions (roots and children), not to a session that already exists: its
resolved configuration is stored as a snapshot (below). A file that fails to
parse is listed under `problems` (`GET /api/agent`, `nexus agent`) with the
reason; it is never skipped silently. The name `fork` is reserved (it is the
`fork` tool's child, below): a file named `fork.md` is reported as a
problem and not loaded.

## Session snapshots

Every session freezes what it needs to reproduce its requests when it is
created (root or child). The daemon loads the current agent files, resolves the
selected agent, its granted tools and the child-agent catalog, renders the
system prompt once, reads the session's instruction file, and stores it all as
JSON in the `session_snapshot` table (`nexus/snapshot.py`, `nexus/runtime.py`,
`nexus/store.py`).

The snapshot contains:

- the agent configuration (name, description, mode, model/effort preferences,
  steps, declared tools and control tools), its source (`builtin`, `global`,
  `project`), absolute path, file fingerprint (`sha256:…`) and prompt body;
- the ordered tool list, with each enabled tool's request description, JSON
  and parameters; a switched-off tool has none of these. A new
  session includes `change_session_directory` and `worktree`; its workspace state
  (`{"entry": false, "activated": true}`) is stored beside it;
- the child-agent catalog (name, description, mode, source, path and
  fingerprint) used by the `session` tool's enum and description;
- the rendered agent prompt and the final `system_prompt` sent as the provider's
  `instructions`, including the linked `AGENTS.md` section;
- the instruction-file record (path, status, content, bytes and hash), the
  current instruction file after any directory changes, the bounded move
  history, and the snapshot's origin (`created`, `agent-switch` or
  `reconstructed`).

Tool records are plain data. Execution is rebound by name through the tool
registry (`nexus/tools/`) on every turn, so the daemon never stores Python
callables. If a snapshot names a tool this build cannot execute, the turn fails
with a clear error rather than silently dropping the tool.

Ordinary turns, `GET …/context`, daemon restarts and the inspector all use the
stored snapshot. Editing or deleting the agent file, changing another agent's
description, editing `AGENTS.md` or letting the date roll over does not rewrite
an existing session's prompt. New sessions pick up file changes.
`GET /api/session/{id}/snapshot` returns the full stored snapshot; the session
object carries a bounded summary.

A session created before snapshots existed has no stored original prompt. On
first use, the daemon reconstructs one from the current agent files and
`AGENTS.md`, records `origin: "reconstructed"`, and puts a labelled
`# Snapshot note` in the system prompt saying this is not a historical record.
The reconstruction is stored once and is stable from then on. It also records
`workspace: {entry: false, activated: false}`, so an older session does not
silently gain the on-demand workspace entry point; activate it explicitly if
needed. It also emits a `session.snapshot` event.

## Skills

A skill is a folder with a `SKILL.md` under `<project>/.agents/skills/` or
`~/.agents/skills/` (the project's wins a name clash). See
[tools.md](tools.md#skills-and-the-skill-tool) for discovery, frontmatter and the
`skill` tool.

The skill index is frozen in the session snapshot and in the `skill` tool's
description, which is part of the request prefix: it is never rewritten for an
existing session. The body is still read when the tool is called. A skill added
after the session started is not injected into that index or the prompt, but the
tool resolves a name missing from the frozen index by rescanning the session
project's roots at call time and loads it if found. Its definition and
description are unchanged, so the cached prefix stays valid.

`/learn` installs skills for one scope. When the client ran it from a session, it
sends that session id to `POST /api/skill/install`, and Core sends that session
one ordinary user-context notice naming every installed skill and its folder. The
notice is queued while a turn runs and starts a turn when the session is idle; if
the session has no `skill` tool, it says to read the skill's `SKILL.md` instead.
No other session, child or install without a session id gets a notice.

## The instruction file

The starting context also includes exactly one instruction file: the nearest
`AGENTS.md` in `<session.directory>` or a parent directory up to the Git root
(the first directory containing `.git`). Nested directories are not searched.
Its path, status and actual content are a labelled `# Instructions
file` section in `instructions`, separate from the agent's own prompt, and both
are visible in the inspector's Requests level.

Absence is explicit: the section says `Status: not found` and that no
instructions were loaded. An unreadable file reports its error, and a file over
256 KiB reports `Status: too large`, the byte count and the limit without
including the content. Nothing is omitted silently.

Editing (or deleting) `AGENTS.md` affects new sessions only. Switching agents
replaces the agent prompt and tool snapshot deliberately; the instruction file
loaded for the session is retained. A directory change loads the destination's
instructions as forward context and records them as the current instruction
file, without rewriting this prompt ([tools.md](tools.md#change_session_directory-directory)).

## How a session uses its agent

A session has one `agent`. The default is `build` when its mode allows a root;
otherwise the first loaded agent allowed as a root is used (normally
`orchestrate`). At creation:

- **instructions** = the agent's body, plus an environment block (workspace,
  date), then the instruction-file section (`AGENTS.md`, always last). The
  prompt does not list tools; each tool is described once, by its definition in
  the request. This is rendered once and frozen.
  `GET /api/session/{id}/context` shows the full text.
- **tools** = the agent's `tools`, or all task tools, minus the session's
  `disabled_tools`; explicitly granted control tools follow the same switch. A
  new session also gets `change_session_directory` and `worktree` unless switched
  off. Disabled tools are absent from the stored definitions,
  the request schemas.
- **model** = the session's model if the user set one. For a new child with no
  explicit model, a configured `agents.models` pool for its agent is sampled
  uniformly once, over the refs whose provider is connected, and stored as the
  session model; skipped refs are recorded in the snapshot's `model_pick`
  ([config.md](config.md)). Without a pool, the agent's
  frozen `model` applies, else the parent's model is inherited. Root sessions
  do not use these pools. **effort** uses the session's value, then the `agents.efforts` entry for the model it runs
  (`effort_source: "config"`, frozen at creation, [config.md](config.md)), then the agent's, then the provider's default.
- **steps** = the agent's frozen `steps`, or 500. On the last step the loop tells the model to answer in text only
  and refuses further tool calls ([loop.md](loop.md#turnuser_text)).

## Built-in agents

| Agent | Mode | Tools | For |
| --- | --- | --- | --- |
| `orchestrate` | primary | every `build` tool + `session` | Owns the plan, the important decisions and acceptance; delegates discovery to scout, small errands to quick and implementation to build. Does small, understood work directly; reuses existing briefs and children. The only agent with the `session` tool. Give it a strong model and its delegates cheaper ones. |
| `build` (default) | all | all | Writes and edits code, runs and checks it. Delegated work stays within assigned ownership and acceptance criteria, surfaces blockers or scope growth early, and returns exact validation results. Prompt adapted from OpenCode's GPT system prompt (MIT; see `builtin_agents/NOTICE`). |
| `quick` | subagent | all (effort low, 40 steps) | Small self-contained tasks whose details the parent should not carry in its context. Returns only what the parent needs. |
| `scout` | subagent | read, grep, glob, bash, web_search, web_fetch, firecrawl, code, browser_exec, browser_screenshot (150 tool calls per turn) | Focused evidence gathering: current behavior, paths and quotes, dependencies, constraints, likely edit locations, validation commands, and blocking uncertainties. Stops when the next step is supported, not when every file or the tool budget is exhausted. |

So a root session runs `orchestrate` or `build`, and a sub agent runs
`build`, `quick` or `scout`. Prompts are advice: bash is not sandboxed,
so "read-only" (`scout`) rests on the prompt.
Granting `bash` also grants the `bash_output` and `bash_kill` companions for
background jobs (the table lists only the frontmatter tools).

The scout tool budget counts both outer calls and calls nested inside `code`.
Once exhausted, tools are disabled for the rest of the turn and the scout is asked
for a partial report. At 80% of the budget it gets one notice asking it to finish
the most important checks and report what remains unverified. The budget resets on the next turn and applies to sessions
named `scout`, including overrides and existing sessions. Forks retain their own budgets.

### Adaptive orchestration

The orchestrator is meant to run on a strong model and make every consequential decision itself, while its children
do the token-heavy work on cheaper models. The built-in prompts guide this flow; the runtime does not force stages or
automatically launch agents, and the orchestrator keeps all its tools:

1. **Route by need.** The orchestrator identifies the outcome and completion criteria. Small, understood work stays
   direct. Unfamiliar, non-trivial work starts with a focused scout before any build (unless a sufficient current
   brief already exists); the builder's assignment is written from that brief. Small self-contained
   errands go to quick, and implementation, debugging or deep investigation to build. Investigation-only or plan-only
   requests do not authorize implementation.
2. **Scout enough to act.** The brief separates facts from hypotheses, names likely edit locations and checks, and
   identifies uncertainties that could change the approach. Follow-ups fill specific gaps rather than repeat broad
   discovery. Scouts cannot run shell tests; suggested validation commands are not test results.
3. **Own the plan.** The orchestrator plans in proportion to the task: it synthesizes the findings, weighs
   trade-offs, resolves dependencies, and decides what to delegate and how to verify it. Children may be asked for
   options and evidence, but product decisions go to the user. There is no planner subagent (removed 2026-11-30; its
   prompt is archived in git history). A `plan.md` (or an older `orchestrate.md`)
   copied into `<home>/agents` earlier still overrides this until it is deleted; `nexus agents reinit` moves global
   copies of built-in agents into `<home>/backups/agents-<time>/`.
4. **Build small, precise outcomes.** Several small tasks run in parallel beat one broad task with much agency: each
   has one outcome, the exact files to change, every design choice and file owner already decided, and a concrete
   done-when; merging, live testing and landing go to one integration owner. Each assignment carries the outcome,
   evidence, owned files / boundaries, dependencies, acceptance criteria, validation and expected return. Independent
   work may run in parallel only with disjoint edit ownership, each builder in its own worktree; shared integration
   points have one owner. A builder's deliverable is the committed change, not a read-through; builders inspect
   current targets, run focused checks and surface blockers or unexpected scope growth early. Debugging tasks ask a
   specific question or test a named hypothesis.
5. **Accept the result.** The orchestrator checks the actual diff and evidence against the criteria, coordinates one
   integration pass after edits settle, and reports unmet or unverified criteria honestly. An independent review is
   optional, not another required stage. Existing children handle corrections through `message_session`, unless a child's reported size (context % full,
   steps) is already large: then the orchestrator asks it for a handoff brief and starts a fresh child; changed
   requirements trigger a scope/ownership check instead of an ever-growing assignment. Interrupted work stays paused
   until resumption is wanted. Provider failures are not solved by adding stages or silently changing models.

Delegates run on their `[agents.models]` pool, else their file's `model`, else the orchestrator's own model. While
any of scout, quick and build would inherit it, Settings → Agents shows a warning, the agent picker's hint for
`orchestrate` names them, and `nexus doctor` warns (`GET /api/agent` lists an agent's `delegates`; clients check
them against the config). Besides that and child reports carrying each child's size ([daemon.md](daemon.md)), this changes prompts only, not model pools, permissions, tool budgets or scheduling. New sessions pick it up unless
a global/project override replaces the built-in file. Existing sessions keep their frozen prompts; an explicit agent
switch reloads the current files. No running session is rewritten automatically. Offline prompt checks protect the
instructions and existing snapshot/child tests check the harness boundary; they do not prove model compliance or a
speed/quality improvement. Observation criteria and the session-review baseline are in
plan 46 (archived in git history).

**Guidance (plan 89 W3).** Tool descriptions and built-in prompts steer context use: `bash` says to
use `read`/`grep`/`glob` instead of `cat`/`head`/`tail`/`sed -n`, start with `git diff --stat`, run
tests/builds with quiet flags and search filtered full output in `outputs` instead of re-running,
and (conditionally, when the agent can launch sub agents) hand long test/build runs to `quick`;
`code` says to print conclusions, not data, and filter large outputs in `outputs`; `fork` describes
its inherited context, cache and 16-step/4,000-character limits; `session` says a fresh child does
not see the caller's context and offers `share_kernel` for a waited child that should work on the
caller's variables. `build.md` gains *Fork, quick, scout or inline*; `orchestrate.md` routes tests,
builds and log digging to `quick`, says builds can launch quick/scout and fork, and notes the size
footer's subtree token total; `quick.md` and `scout.md` ask for dense reports without long raw
output. Existing session snapshots keep their old definitions and prompts.
`code` also describes the kernel-only [`lsp` function](tools.md#the-lsp-function).

The session JSON reports the result and where it came from: `model` and
`model_source` (`session`, `agent`, `parent` or `none`), and `effort` and
`effort_source` (`session`, `agent` or `provider`). Setting the model to `""`
(`/model default` in chat) returns to the agent's own model and is refused (400)
when the agent names none.

An agent's configured `model` applies only while the session holds none. Switching
that session to another agent first stores the
model it was running with, so a session never changes model by changing agent.

Approval is a session setting (`permission`), not an agent setting: read,
`bash_output`, `bash_kill`, `ask`, `edit`, `write` and the outer `code` call
never ask. In-directory `edit` and `write` are approval-free by fixed policy,
with path confinement still enforced. bash (including
background) still asks unless the session is `allow`. Nested code calls follow
the same rules.

## Choosing code mode

Built-in agents prefer code when available for multi-step inspection, concurrent
independent calls and filtering results down to relevant evidence. Single simple
operations stay direct. Scouts can use code, but nested functions remain limited
to read, grep, glob and ls: no shell, network or mutation tools. Reads inside
cells are retained by the kernel, not shown to the model. Tool definitions carry API examples; prompts give
conditional workflow advice. New sessions pick this up; existing snapshots stay
frozen until an explicit agent switch. A global or project agent file replaces
the built-in prompt entirely, so an override such as
`~/.nexus/agents/build.md` must be updated too (or removed with `nexus agents reinit`): changing
`builtin_agents/build.md` alone does not affect it.

### Evaluating efficiency

The read-only DB audit on 2026-11-02 covered 198 sessions created October 30–November 2:
147 exposed code and 51 scouts did not. Assistant messages contained zero code
calls, 7,274 bash calls and 4,347 read calls. Of 15,042 messages with tool calls,
14,700 contained only one. This is a usage baseline, not a performance benchmark.

Compare equivalent tasks with the same model and effort on correctness first,
then provider requests (`turn_request`), input/cached/output tokens and elapsed
time (`turn` and `turn_request`). Count outer code calls separately from nested
`code.call` events; more code calls alone is not success. Review
whether printed evidence supports the answer. Account for human
waits, tool failures and retries when comparing time. Direct tool batches execute
sequentially; nested calls can run concurrently using `asyncio.gather`.

The 2026-11-10 audit scanned 482 previous sessions across all projects and 37,864
top-level tool executions. An approved scratch-home Copilot GPT-6 Luna smoke compared
direct/code/fork approaches on the same two-file fixture at low effort. All returned
42; direct used 3 requests, code 2, and fork 7 including its child. The code run also
verified a nested hook block, and the fork run verified unchanged parent variables.
This is a small workflow smoke, not a general speed benchmark or a before/after
model comparison. Details and offline checkpoint overhead: [harness report](../reports/harness-audit-2026-11-10.md).

## Commands

```sh
nexus agent                     # agents for this project, with source, tools and preferences
nexus agent scout               # one agent's settings and full prompt
nexus agents reinit             # remove global copies of built-ins from <home>/agents (backed up), so the built-ins apply
nexus run --agent orchestrate "…"  # new session with that agent
nexus chat                      # then: /agent orchestrate, /agent (list), /model default
```

The `/agent` list in chat and the NSH and TUI agent pickers show agents eligible
for the current session: `primary` or `all` for roots and drafts, `subagent` or
`all` for children. Custom agents are included by mode. The standalone `nexus
agent` command and API catalog still list all agents and problems; Core enforces
eligibility when creating or switching a session.

Fallbacks apply to provider/auth errors only, never to network failures (the child waits and retries the same model), last one turn, and are dropped at creation when the catalog does not list them (plan 34).

`GET /api/agent` adds `subagent: {pool, fallbacks, effective: {model, source}}`
to each agent that can run as a subagent: its configured lists and what a new
subagent uses with an empty pool (`agent`: the file's `model`; `parent`: the
parent session's model). Settings → Agents shows them.

API: `GET /api/agent?directory=…`, `GET /api/agent/{name}`,
`POST /api/agent/{name}/customize`, `POST /api/agent/{name}/reset`,
`POST /api/session {agent}`, `POST /api/session/{id}/agent {agent}`
([api.md](api.md)).

The default task tools include `ask` and `code`. An explicit `tools` list must
include them to enable questions or cells. Inside code, only that caller's other
task tools are exposed, with the caller's directory and approval policy; control
tools are excluded. Each session has its own default kernel; eligible sessions can
share one explicitly by kernel ID. See
[tools.md](tools.md#ask) and [tools.md](tools.md#code). A question is not an
approval and never grants a tool.

## Tool descriptions and session switches

Tools are described only by their definitions (description and JSON schema) in
the request. The prompt has no `# Tools` section and agent bodies need no
`{{tools}}` placeholder; a leftover placeholder is removed. A session with no
tools gets one line saying so. Keep agent bodies tool-agnostic: naming tools
would leave stale advice when those tools are disabled.

New root sessions with `session` or `fork` offer `message_session` from their
first model request, unless disabled. `message_session {session, message, mode?}`
can steer a working child (`steer`, the default: before its next model call),
queue a follow-up turn (`queue`: after the current turn finishes) or interrupt
and redirect it (`interrupt`: stop the current turn and any running tool call,
then run this message first; external-worker children refuse it and take
`queue`); an idle child starts a new turn for every mode. Calls are checked
against the caller's direct children. A message from the launcher appears in the
child's timeline with its delivery mode and origin (`root agent` or `sub agent`).
Launching a child never changes the parent's tool definitions or their order.
Existing snapshots retain their original roster: delegation does not retrofit a
missing `message_session` into earlier context. See [session trees](daemon.md#session-trees-who-launched-whom).

A sub agent or fork starts with its own default kernel holding a copy of its launcher's variables,
taken at launch and loaded on its first cell; `share_kernel=true` remains explicit borrowing and
takes no copy. `share(name, value)` and `shared(name)` / `shared()` (synchronous built-ins, no
`await`) keep plain values in a per-root-session-tree in-memory store capped at 16 MiB; a finished
child's report ends with one line naming what it or its descendants shared and is still stored
(`shared: call_sites (list, 42 items), …`). The `code` description mentions the launch copy and
`share`/`shared`; existing sessions keep their frozen `code` definition because snapshots store tool
definitions at creation and `sync_tool_definitions` (`snapshots.rs`) never rewrites an existing one.

**Children across a handoff.** A handoff offers the model its owned candidate
sub agents (direct children plus children carried into the session; running,
with an undelivered report, or idle and active in the last 50 steps) and asks
the summary to end with `Carry sub agents: <ids>` or `none`.
Carried children keep reporting to the new session through a moved route and
their `carried_to` mark; the new session can message, inspect and list them
across the `continued_from` chain, while uncarried children of the old session
are not reachable and `parent_id`/`parent_call_id` stay unchanged. Not-carried
running children are interrupted; idle ones are untouched, and an undelivered
report on a not-carried child is dropped. A missing or unparsable carry line
carries every running child and every child with an undelivered report. The
first message carries the Core-written carried/not-carried block after the
summary. A child finishing while the summary is written has its delivery
deferred until the carry is applied: carried reports go to the new session
once, not-carried reports are dropped, and an aborted handoff delivers deferred
reports to the old session.

**Tail carried by a handoff.** Every handoff (root or child) also copies recent units from the end of the old
session's live context verbatim after the summary as ordinary stored messages: a user message, or an assistant
message with all its tool results, while the total stays within `[context] handoff_tail_tokens` (default 20000)
estimated tokens and at most `[context] handoff_tail_turns` (default 3) turns are touched (`0` disables). A partial
oldest turn is allowed; reasoning is dropped and tool-result media stay artifact references. The copied messages
have `origin: "handoff_tail"` and the first has a `{"kind": "handoff_tail", "from": <old id>, "turns": N, "steps": S}`
notice (plus `partial: true` when the oldest carried turn is incomplete) for the clients' divider; only when the very
last unit alone exceeds the token limit is nothing copied, with an `omitted: "oversized"` notice on the summary
instead. The messages are sent to the model as part of the new session's context, so the timeline still equals the
model context, and the handoff instruction tells the model the carried turns follow so the summary need not repeat
them. The old session is unchanged.

**Child handoff.** A named child at depth 1 or 2 (never a fork) hands off
automatically after a step's tool results are appended and before the next
request (or at completed-turn end) when its newest measured request reaches
`[context] child_handoff_tokens` input tokens (default 350000) or
`[context] child_handoff_percent` of its model's window (default 60), whichever
comes first; the turn ends cleanly with stop reason `handoff` and no report step. The continuation is a new child in the same parent's place
(`parent_id` unchanged, `parent_call_id` null, `continued_from` the old child),
and its first message is the handoff summary plus any carried sub agents, followed by the carried tail (when any);
Core then starts a turn with `Continue the task from the handoff above.` The old
child's session JSON has `state: "handed_off"` and it produces no report: the
parent route moves to the continuation, a waited launch follows the chain to
the head, and `message_session`, `inspect_session`, `list_session` and the
parent's child lookup resolve an old ID through `continued_to` to the newest
session. The continuation's own sub agents are offered and carried like a
root's, and nothing new enters the parent's context.

The `session` tool's description (which lists the sub agent names) and `agent` enum are part of the snapshot: they
come from the child-capable agents loaded when that parent session was created.
A new parent picks up added agents, description changes and mode changes; an
existing parent keeps its catalog. If an existing parent names a child agent
that has since been deleted (or is no longer allowed as a child), the call
fails with a clear error and never substitutes another agent.

### `/btw`: a user-started read-only fork

`/btw <question>` uses the fork prefix machinery without launching a reporting subagent. It is a hidden
`kind: "btw"` session, with the original session in `fork.parent_id` but no relational parent, no parent tool
call and no report delivery. The parent's messages and timeline are untouched. It copies the frozen system prompt,
tool definitions, settled history, model, effort and effective cache key, including when the parent is busy.
It runs under the fork's machinery and rules (read-only gate, shell, MCP, extensions, hooks and the honest-partial-report
budget fallback with tool schemas retained). Two things differ: a smaller budget of 10 tool calls (outer and nested)
and 120 seconds per turn instead of 100 and 180, and a fixed marker that tells the model this is a quick read-only
side question to answer fast, to the point, and with a short reply (a few sentences or a short list, no headings,
no preamble, no recap); the user's question follows it. The only extra refusal is `ask`: a
hidden modal cannot answer questions. A call that would need a user approval is refused rather than asked (the modal has no approval card); allow rules, grants and permission `allow` pass as usual. The fork's 20-model-step ceiling still applies.

Both clients expose the side run's inherited prefix and full ordered context through folds in its live modal;
closing cancels it. Mobile gets the same modal. See [the API contract](api.md#handoff-titles-and-btw), including
reconnect checkpoints. Real-provider cache reuse on this path remains unverified.

### Delegation depth

Depth is the number of `parent_id` hops to the root; a fork counts. A root offers the control tools its agent grants.
A depth-1 sub agent (a `build` child) is offered `session` and `fork` (and `message_session`, `list_session`,
`inspect_session`) when its agent grants them, never `automation`. Depth 2 and every fork get none. The decision is
made when the session is created and frozen with its tool definitions; `_launch` checks it again at execution time
(`sub agents of sub agents cannot launch`, `build may launch quick or scout`). The `session` tool's `agent` enum is the
agent's allowlist.

### `fork`

`fork {prompt, wait?, title?, max_steps?}` is its own control tool, granted by an agent
file's `control: [fork]` (built-in `build` has it). It is not an agent file and
not a `session` agent value (a file brings its own prompt, which would break the
shared prefix). A fork is a **minor, read-only task run like a tool call**: a
copy of the caller with its full context answers one question or does one small
job in a few steps and reports back, reusing the caller's prompt cache. Its
description says so (`runtime.Runtime._fork_definition`): use it for side checks
and lookups that would clutter the caller's context; the fork is read-only and
gets at most `FORK_MAX_STEPS` (16) steps in total, the final no-tool report step included (`max_steps`, 1-16, default 16; anything else is rejected), and its report is clipped at `FORK_RESULT_CHARS` (4,000; named children keep 30,000); it cannot launch subagents or forks;
edits stay with the caller; long or exploratory work, or an independent opinion
(a fork inherits the caller's assumptions), goes to a named agent with `session`
when available. Otherwise the caller works directly or explains the limitation.
`session` called with `agent: "fork"` is refused with a pointer to the tool. A
fork is a child whose request repeats the parent's prefix, so its first request
can be a prompt-cache hit:

- **Snapshot:** a copy of the parent's (rendered prompt, tool definitions with
  `fork` itself, skills, MCP, workspace and messaging state), origin `fork`.
  Its tool list is the parent's, not a child's: it keeps `fork` (and `session`
  if the parent has it) and gets no `escalate`.
- **Model and effort:** the parent's resolved values, stored on the fork; no
  pool pick, no fallback re-pick, no override. Permission and switches are the
  parent's; the session's `agent` is the parent's agent name. The prompt-cache
  key (`conversation_id`) is the parent's id. A fork cannot switch agents.
- **History:** the parent's longest settled prefix (every tool call has its
  result) is copied into the fork's own messages; the parent's unfinished
  `session` call is left out. The task follows as a user message that starts
  with the fixed marker `runtime.FORK_MARKER` (only the parent id varies, so
  forks from one point share the prefix up to their task). The `fork` tool
  description, which the fork has too, already says what a fork is, so the
  marker identifies the fork, its read-only scope, private kernel and budgets,
  followed by a blank line and `Task: ‹prompt›`. Cache reuse is opportunistic,
  not guaranteed or free.
- **Read-only:** the approval gate refuses a fork's `edit`, `write`, `patch`,
  `bash_kill`, `ticket` and workspace control calls (`runtime.FORK_REFUSED`), inside `code` cells too,
  and every `mcp_call` whose target is not marked `readOnlyHint` ("refused: a
  fork is read-only …", with advice to report the change so the parent makes
  it). The definitions stay for the cache. `bash` stays available for reading
  commands and tests; like the permission rules this is a guard against
  mistakes, not a sandbox, and the marker asks for shell commands that change
  no files. Starting background jobs is refused. User extension tools require an
  explicit frozen `READ_ONLY = True` declaration. `code` cells have no filesystem.
- **Private computation:** each session has its own default kernel; a fork starts with a copy of
  its launcher's variables at launch, independent of the parent's heap. A fork cannot borrow any
  other session's kernel, so its variables and cancellation cannot overwrite or discard the
  parent's state. Named agents may share by explicit id or through the tree's `share`/`shared` store.
- **Step budget:** each fork turn runs at most `FORK_MAX_STEPS` (20) steps (or
  the agent's own `steps` when lower), with the loop's usual 80% notice and
  final text-only step. Ordinary forks also get **100 total tool attempts**
  (including outer code calls and nested calls) and **180 seconds** per turn
  before tools are disabled, with one 80% tool-budget notice before that. An
  active tool is cancelled on expiry; the next
  request asks for an honest partial report without further tool calls. The fork
  keeps the tool schemas in that request for provider replay, but Core won't
  execute the tools. The parent gets the report as a normal result and can take
  over or continue the fork with `message_session`. `/btw` uses the same budget path with
  10 calls and 120 seconds. These are tool budgets, not a deadline for the final reply.
- **No subagents at all:** the fork cannot launch any, and the daemon refuses its `session` and `fork` calls ("refused: a fork cannot
  launch subagents or forks …") and its `message_session` calls ("refused: a
  fork cannot message other sessions …"), with advice to do the task itself
  and report back. The definitions stay for the cache.
- **Context size:** the call is refused when the parent's context (measured
  input, else the estimate) leaves less than 10% of the model's window, with a
  hint to brief a named sub agent instead.
- **Why read-only (2026-11-09, user):** a fork is a minor task, like a tool
  call. Before, forks could write; a session ran two forks on
  `nexus-tui/src/app.rs` and a later session took a fork's uncommitted edits
  for user work. Read-only forks cannot conflict with the parent or each other,
  so the one-owner-per-file rules are gone.
- **In the parent's timeline** a `fork` call is an ordinary tool row
  (`Fork ‹title›`, counted as `N forks` in its activity group), not a child
  card; opened, it shows the task and then the report, and ends with an
  `open fork ↗` link to the fork's session (both clients).

When to prefer a named agent: an independent second opinion, since a fork
inherits the parent's assumptions and mistakes.

Verified with real providers on 2026-11-08: a fork's first request reads the
parent's prefix from the cache on Codex, Copilot, OpenCode Go and Grok (96–100% of
the reusable prefix; captures (archived in git history)). The
Claude provider was not checked.

Use `nexus run|chat --disable bash,write` to save switches on a session;
`--disable ''` clears them. In the TUI and NSH, the context header summarizes tools by count
and token estimate. Open **Tools** in a draft header or run `/tools` for the individual switches.
Once the session starts, the header's details are read-only; `/tools` switches the live session.
A switch applies to subsequent calls; an already-running call keeps the
configuration it started with. Disabling a tool removes it from the next request's
schemas, from the nested functions inside code cells, and from the stored tool
definitions. The frozen system prompt is not rewritten: the daemon appends a
`[Nexus notice: tool availability changed]` message to the conversation. It
names the tools now available (with their descriptions), the tools switched off, and
says the notice is authoritative where the frozen prompt mentions an old tool.
Clearing a switch adds the tool's definition back and uses the same notice.

New sessions receive `change_session_directory` and `worktree` directly in their
request schemas. Existing snapshots are not changed; older sessions can still
use their frozen `expose_workspace_tools` entry point or activate explicitly with
`POST /api/session/{id}/workspace-tools` or `nexus workspace expose --session …`.
None of the workspace controls is callable inside `code`. See
[tools.md](tools.md#workspace-control-tools).

Switching agents (`POST /api/session/{id}/agent`) is the deliberate prompt
replacement: the agent prompt, tool definitions and child catalog are rebuilt
from the current files, with a `[Nexus notice: agent changed]` message. The
loaded `AGENTS.md` section is retained. Model and effort changes apply from the
next model call and never mutate a running call.

### Hot reload

Agent files are read from disk each time they are needed, so an edit, a new
file or a deletion applies to the **next new session**; a running session keeps
its frozen snapshot. Core polls the global and every project's agent folder every
two seconds and publishes `agents.changed` when a file is added, removed or
edited, so pickers refresh without a reconnect. A file that fails to parse is
listed in `problems` of `GET /api/agent`, never dropped silently. User tools
reload the same way ([tools.md](tools.md#user-tools)).

`bash` brings `bash_output` and `bash_kill` with it, unless they are switched
off individually, so a background command can always be read and stopped. They
are task tools, not control tools; a sub agent sees its tree's jobs.

## Not yet

- `temperature`/`top_p`.
- Hidden or disabled agents.

The built-in `quick` and `scout` agents default to low reasoning effort. Explicit
session effort overrides still take precedence.
