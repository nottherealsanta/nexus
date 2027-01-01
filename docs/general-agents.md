# General agents

General agents are named characters with their own job description and memory. They live under
`$NEXUS10_HOME/general/<id>/` (default `~/.nexus/general/`), one folder per agent. Step 1 of plan 103 only loads,
checks and migrates them: only one agent runs, as the Manager, now called **Nex**. Later steps make several run.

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
| `model` | string, optional | Reported now; ignored for Nex, whose model is `[manager] model` |
| `effort` | string, optional | Reported now; ignored for Nex, whose effort is `[manager] effort` |
| `color` | string, optional | A client hint |
| `toolboxes` | list of toolbox ids | Checked and reported; grants nothing in this step |

Any other key, an unknown toolbox, a missing body, a body over 8,000 characters, invalid UTF-8, a bad id or a
symlink leading out of the agent's folder makes that agent unusable: it is reported in `problems` with its id, path
and error, and never stops Core or the other agents. A broken user copy of a built-in falls back to the embedded
built-in and is reported.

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

Toolboxes are fixed names in code, each with a one-line description. In this step they are checked and reported and
grant nothing: Nex keeps exactly the tools it had.

| Id | Description |
| --- | --- |
| `sessions` | Coding sessions: find, read, start, steer and answer them |
| `computer` | Files, shell and code on the computer |
| `web` | Web search and reading pages |
| `browser` | The user's browser: pages, tabs and screenshots |
| `connections` | Connected MCP servers and their tools |
| `screen` | See and show things on the user's screen |
| `meetings` | Meetings: what was said and what is coming up |
| `location` | Where the user is |
| `whatsapp` | WhatsApp chats and groups |

## Nex is the Manager

The Manager runs as the agent **Nex**. Its character is the body of `general/nex/agent.md` (or the built-in Nex
when there is no user copy), and its memory is `general/nex/memory.md`. They keep their way into the context
(`<soul>` and `<manager_memory>`), revisions, limits, tools (`remember`, `forget`, `read_soul`, `edit_soul`) and
routes (`GET/PUT /api/manager/soul`, `GET/PUT /api/manager/memory`). `edit_soul` and the soul route change only the
body; the frontmatter stays. When there is no user copy of Nex, they first create one from the built-in
frontmatter. Model and effort stay `[manager]` settings; `model` and `effort` in Nex's file are reported and
ignored for now.

New episodes are titled `Nex` and stay `kind: "manager"`. Session JSON carries `general_agent: "nex"` for Manager
sessions (old ones included), `"knuth"` for WhatsApp chat sessions (`kind: "chat"`), and `null` otherwise.

## Migration from the Manager's old files

On startup, once, when `general/nex` does not exist and `manager/` does:

- `manager/memory.md` is copied to `general/nex/memory.md`.
- `manager/soul.md` becomes a user copy of Nex's `agent.md` only when it differs from every default soul ever
  shipped (their sha256 hashes are kept in `nx-manager/src/general.rs`). Otherwise Nex keeps the new built-in
  character.
- The old files are never deleted or changed. The new files are staged in a temporary folder and renamed into
  place together, so a crash leaves either no `general/nex` (completed on the next start) or the complete agent.
- With no `manager/` there is nothing to do.

## API

Both routes are read-only in this step.

| Route | Returns |
| --- | --- |
| `GET /api/general/agents` | `{agents: [{id, name, description, model, effort, color, toolboxes, builtin, customized, path}], problems: [{id, path, error}], toolboxes: [{id, description}]}` |
| `GET /api/general/agents/{id}` | the same agent object plus `body`; 404 when no usable agent has that id |
