# General agents

General agents are named characters with their own job description, memory, tools, confirmations and model. They
live under `$NEXUS10_HOME/general/<id>/` (default `~/.nexus/general/`), one folder per agent. Step 2 of plan 103
runs several at once: each General agent has its own `ManagerService` (`nx-manager/src/registry.rs`, keyed by id)
with its own conversation, queue, turn, worker, confirmations, baselines, revisions, rate limits and recap. Voice
stays Nex's: only Nex opens a voice call, and every `/api/manager/*` route means Nex unchanged.

```text
$NEXUS10_HOME/general/<id>/agent.md     optional for built-ins, required for the user's own
$NEXUS10_HOME/general/<id>/memory.md    optional
```

`<id>` is 1–32 lowercase letters, digits or `-`, starting with a letter. Directories are created `0700` and files
`0600`.

```markdown
---
name: Annie
description: Everyday things: where you are, cabs, food, meetings, questions
toolboxes: [web, browser, connections, meetings, location]
---
You are Annie: warm, sassy and quick, and you never forget a thing…
```

| Key | Type | Meaning |
| --- | --- | --- |
| `name` | string, required | 1–32 characters, one line |
| `description` | string, required | One line, at most 160 characters |
| `model` | string, optional | Provider/model reference used for this agent's conversations; absent means `[manager] model`; ignored for Nex |
| `effort` | string, optional | Reasoning effort used for this agent's conversations; absent means `[manager] effort`; ignored for Nex |
| `color` | string, optional | A client hint |
| `toolboxes` | list of toolbox ids | The agent's toolboxes; tools outside them are refused at runtime |

Any other key, an unknown toolbox, a missing body, a body over 8,000 characters, invalid UTF-8, a bad id or a
symlink leading out of the agent's folder makes that agent unusable: it is reported in `problems` with its id, path
and error, and never stops Core or the other agents. A broken user copy of a built-in falls back to the embedded
built-in and is reported.

Agents are reloaded from disk without a restart whenever `GET /api/general/agents` runs and when a turn starts.
The global `general.agents` event (`{}`) announces any add, change or removal, and `general.agent {id, running,
session_id}` announces a turn start/end or a conversation change for one agent. Non-Nex agents publish no `manager.*`
event; `manager.*` belongs to Nex alone.
Removed or broken agents take no new messages, with the reason in a 409 (`agent_unavailable`), while their existing
conversations remain readable. Character edits (`edit_soul` or `PUT /api/general/agents/{id}/character`) apply to
the next conversation for non-Nex agents, because the character is frozen into the conversation's system prompt;
Nex's dynamic `<soul>` behaviour is unchanged.

## Built-in agents

Built-ins are embedded in `nx-manager` (`crates/nx-manager/src/general_agents/`) with ids `nex`, `annie` and
`knuth`. A user `agent.md` with a built-in's id replaces it as a whole, and is reported with `builtin: true`,
`customized: true`.

- **nex** — Nex: coding sessions, files and everything on the computer. Toolboxes: sessions, computer, web,
  browser, connections, screen.
- **annie** — Annie: everyday things: where you are, cabs, food, meetings, questions. Toolboxes: web, browser,
  connections, meetings, location.
- **knuth** — Knuth: WhatsApp: your chats and your groups. Toolboxes: web, whatsapp.

Core adds the safety sentence from `default_soul.md` outside every file: a personality never changes what may be
said or done; safety, truthfulness and the tool rules always come first.

## Toolboxes

Toolboxes are fixed names in code, each with a one-line description. One table in `nx-manager/src/toolboxes.rs`
maps every tool definition to exactly one toolbox, `basics` or the internal `voice` set; a unit test fails if a
tool is in none. `basics` is always present. `voice` (`report_progress`) belongs to Nex alone: it is not an
agent-file toolbox, and other agents neither see nor can call it. The frozen catalog of an agent's conversation
contains only its toolboxes' tools, the basics and (for Nex) voice (Nex's built-in catalog is unchanged, byte for
byte and in the same order), and a runtime call outside the toolboxes is refused, including a call nested inside
`code`.

| Id | Description |
| --- | --- |
| `sessions` | Coding sessions: find, read, start, steer and answer them |
| `computer` | Files, shell and code on the computer |
| `web` | Web search and reading pages |
| `browser` | The user's browser: pages, tabs and screenshots |
| `connections` | Connected MCP servers and their tools |
| `screen` | See and show things on the user's screen |
| `meetings` | Meetings: what was said and what is coming up (no tools yet; the prompt does not mention them) |
| `location` | Where the user is (no tools yet; the prompt does not mention them) |
| `whatsapp` | WhatsApp chats and groups (no tools yet; the prompt does not mention them) |

| Toolbox | Tools |
| --- | --- |
| `basics` | `remember`, `forget`, `read_soul`, `edit_soul`, `run_confirmed`, `skill` |
| `voice` (Nex only) | `report_progress` |
| `sessions` | every session/project list, read, search, start, steer, answer, archive and approval tool (`project_brief`, `overview`, `find_sessions`, `session_status`, `read_session`, `search_conversations`, `start_session`, `send_to_session`, `answer_question`, `decide_approval`, `interrupt_session`, `archive_session`, `unarchive_session`) plus `start_recording` |
| `computer` | `read`, `grep`, `glob`, `bash`, `bash_output`, `bash_kill`, `edit`, `patch`, `write`, `code` |
| `web` | `web_search`, `web_fetch` |
| `browser` | `browser_exec`, `browser_screenshot` |
| `connections` | MCP tools (`mcp_tool_search`, `mcp_call`) |
| `screen` | `show`, `clear_stage`, `navigate`, `open_website`, `open_project`, `open_session`, `current_view` |

`start_recording` sits with `sessions`: it records a meeting or a session on the user's machine, and there is no
recorder toolbox yet.

## Prompt

Nex uses one whole `nx-manager/src/prompt.txt`, byte for byte as it was at `2b589f6c` (tested with its sha256).
Every other agent gets `agent_prompt.txt` filled with its name, description, character text and only its own
toolbox files, inserted at `{toolboxes}` in toolbox order (`nx-manager/src/toolbox_prompts/`: `sessions`,
`computer`, `web`, `browser`, `connections`, `screen`). Toolboxes with no tools (`meetings`, `location`,
`whatsapp`) have no prompt file and add nothing; `voice` is not a prompt file because only Nex has it. Character
text includes the safety sentence Core adds outside every file. The `nexus_state` block about sessions is sent only
to agents with the `sessions` toolbox.

## Shared and per-agent state

Shared across all agents: config, provider consent, stores, events, MCP, the search service, the audit log (each
row carries the agent id in its `agent` column) and the WhatsApp message/channel services. Each agent has its own
current episode, episode preference (`manager.episode` for Nex, `manager.episode.<id>` for others), recap and
locked state. Session ownership is recorded in the existing snapshot `agent` record (`agent.id`); sessions from
before named agents, and snapshots without it, belong to Nex. New episodes are titled with the agent's name. When an
agent's current episode is archived, asking for its current conversation rolls over to a new episode linked by
`continued_from`, whose first turn carries the recap of its own archived episode. `general_agent` in session JSON is
the real owner (`nex` for old Manager sessions, `knuth` for chat sessions, `null` otherwise).

## Nex is the Manager

The Manager runs as the agent **Nex**. Its character is the body of `general/nex/agent.md` (or the built-in Nex
when there is no user copy), and its memory is `general/nex/memory.md`. They keep their way into the context
(`<soul>` and `<manager_memory>`), revisions, limits, tools (`remember`, `forget`, `read_soul`, `edit_soul`) and
routes (`GET/PUT /api/manager/soul`, `GET/PUT /api/manager/memory`). `edit_soul` and the soul route change only the
body; the frontmatter stays. When there is no user copy of Nex, they first create one from the built-in
frontmatter. Model and effort stay `[manager]` settings; `model` and `effort` in Nex's file are reported and
ignored. Other agents' memory and character files are `general/<id>/memory.md` and `general/<id>/agent.md`; their
tools and routes use their own paths and never fall back to Nex's files. The fallback model stays `[manager]`
`fallback_model` for every agent.

New episodes are titled `Nex` and stay `kind: "manager"`. Session JSON carries `general_agent: "nex"` for Manager
sessions (old ones included), `"knuth"` for WhatsApp chat sessions (`kind: "chat"`), and `null` otherwise.

## Migration from the Manager's old files

On startup, once, when `general/nex` does not exist and `manager/` does:

- `manager/memory.md` is copied to `general/nex/memory.md`.
- `manager/soul.md` becomes a user copy of Nex's `agent.md` only when it differs from every default soul ever
  shipped (their sha256 hashes are kept in `nx-manager/src/general.rs`). Otherwise Nex keeps the new built-in
  character.
- A read error other than `NotFound` on `manager/memory.md` or `manager/soul.md` stops the migration with a warning
  naming the file (nothing is migrated); it is retried on the next start.
- The old files are never deleted or changed. The new files are staged in a temporary folder and renamed into
  place together, so a crash leaves either no `general/nex` (completed on the next start) or the complete agent.
- With no `manager/` there is nothing to do.

## API

| Route | Returns |
| --- | --- |
| `GET /api/general/agents` | `{agents: [{id, name, description, model, effort, color, toolboxes, builtin, customized, path, running, session_id}], problems: [{id, path, error}], toolboxes: [{id, description}]}`; `running` is whether a turn is running for that agent and `session_id` is its current conversation or null; broken/removed agents are reported in `problems` |
| `GET /api/general/agents/{id}` | the same agent object plus `body`; 404 when no usable agent has that id |
| `POST /api/general/agents/{id}/session` | `{new: false}` (default) returns or creates the agent's current conversation; `{new: true}` starts a fresh conversation, 409 `agent_busy` while a turn runs; 404 unknown agent; 409 `agent_unavailable` with the reason for a broken or removed agent |
| `GET/PUT /api/general/agents/{id}/memory` | like `GET/PUT /api/manager/memory` for `general/<id>/memory.md`: `{text, revision, limit, applies}`; PUT with a stale revision returns 409 `{error: "conflict", text, revision}`; 404 unknown, 409 unavailable |
| `GET/PUT /api/general/agents/{id}/character` | like `GET/PUT /api/manager/soul` for `general/<id>/agent.md` body: `{text, revision, limit, applies}`; `applies` is `next_conversation` for non-Nex and `next_voice_call` for Nex; PUT keeps the frontmatter and creates a user copy of a built-in first; 409 conflict/unavailable, 404 unknown |
| `POST /api/session/{id}/prompt` | for a Manager session, routes the text-only prompt to the owning agent's service; 409 `agent_unavailable` when that agent is broken or removed |

`POST /api/manager/message` is unchanged and always means Nex.
