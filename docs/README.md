# Nexus Prime docs (Nexus 0.10)

These pages describe the code as it is; where a doc and the code disagree, the code wins: fix the doc. Remaining work
is in [plans/](../plans/README.md) and working rules in [AGENTS.md](../AGENTS.md).

## Index

| Doc | About |
| --- | --- |
| [../DESIGN.md](../DESIGN.md) | How Nexus looks: principles, every colour, corners, type, marks, rows, cards, message box, Board, phone, wording, do and don't |
| [components.md](components.md) | Nexus Prime: the component table, how git submodules and Cargo pins compose them, changing and pinning a component, `nexus components`, browser engines, porting old branches, another variant |
| [llm-providers.md](llm-providers.md) | The provider table, both dialects, Claude's Agent SDK, quirks, replay, redaction, errors, examples |
| [external-workers.md](external-workers.md) | External workers: Claude Code (PTY) and Antigravity (ACP) CLIs as labelled child sessions; switch, routing, the worker card (timeline exception D2), guards, recovery, tested versions |
| [porting-ledger.md](porting-ledger.md) | Historical changes from old Nexus and their rationale |
| [turn-summary-benchmark.md](turn-summary-benchmark.md) | How to measure TUI session-open and render-replay cost |
| [config.md](config.md) | `config.toml`: defaults, agents, tools, context, sessions, UI, web, MCP, voice |
| [auth.md](auth.md) | Sign-in flows, `auth.json`, locking, refresh-token rotation |
| [models.md](models.md) | models.dev catalog, cache, filters, `provider/model` refs |
| [stream-events.md](stream-events.md) | Conversation types, provider stream events, loop events, JSON codec |
| [timeline-copy.md](timeline-copy.md) | Turn and Markdown table clipboard formats in the desktop clients |
| [tools.md](tools.md) | read, bash (background jobs too), edit, write, ask (questions), code and kernels; workspace controls (directory moves, worktrees); parameters, bounds, confinement, approval, read freshness |
| [tool-output-efficiency.md](tool-output-efficiency.md) | Proposal: measured sources of tool output, narrower reads, build summaries, retrieval and validation |
| [hooks.md](hooks.md) | Command hooks in `config.toml`: events, decisions, limits, what reaches the context |
| [mcp.md](mcp.md) | MCP servers in `config.toml`, entry dialects, `mcp_tool_search` and `mcp_call`, fencing, lifecycle, API |
| [voice.md](voice.md) | HF-cache model status, speech-to-text downloads and transcription, text-to-speech API and clients |
| [loop.md](loop.md) | The agent loop: steps, tool execution, errors, approval |
| [development.md](development.md) | uv, tests, ruff, repo layout, docs rules |
| [agents.md](agents.md) | Agent files: frontmatter, where they load from, session snapshots and `AGENTS.md` |
| [general-agents.md](general-agents.md) | General agents on disk: built-ins Nex, Annie and Knuth, toolboxes, per-agent services, migration and the API |
| [layout.md](layout.md) | Tabs, groups and splits in the TUI and NSH: layout tree, tab kinds, open/split/join/drag/close, restore, narrow widths, keys |
| [inspector.md](inspector.md) | The session inspector web page: four levels of detail down to raw events |
| [manager.md](manager.md) | The Manager: a voice agent above all sessions; hidden episodes, tools, authority guards, retrieval, cards, navigation, the scripted model |
| [channels.md](channels.md) | Channel chats: WhatsApp group and approved direct chats as restricted `chat` sessions; endpoints, storage, limits, rollover and Manager read-only access |
| [api.md](api.md) | The HTTP API every surface speaks, and its event stream |
| [git.md](git.md) | Git control-plane API for Rune's Source Control view: status, history, blame, stash, partial staging, conflicts, actions and output log |
| [files.md](files.md) | Host-scoped file routes, the trusted-local rule, caps, stat and project detection, fuzzy file search, recent files |
| [daemon.md](daemon.md) | The daemon, projects, sessions, turns, approvals, questions, crash recovery, session archiving, the CLI as a client |
| [automations.md](automations.md) | Automations: scheduled, condition-gated agent runs; files, conditions, firings, runs, the `automation` tool and its approvals |
| [tickets.md](tickets.md) | Tickets: Markdown files in `~/.nexus/tickets/`, their ids and pictures, limits, hand edits, broken files and the `ticket` tool |
| [scheduled-sends.md](scheduled-sends.md) | Scheduled sends: one user message saved for a future time and sent to a new session; states, routes, firing and the event |

## Find it by task

| You are working on... | Read |
| --- | --- |
| Changing a component, bumping a pin, or composing a different Nexus | [components.md](components.md) |
| Which browser the agent uses (`browser.engine`) | [components.md](components.md#browser-engines-are-part-of-the-composition), [config.md](config.md#browser), [tools.md](tools.md#browser-tools) |
| A provider: endpoint, catalog id, quirks, request body, replay, redaction, errors | [llm-providers.md](llm-providers.md), [models.md](models.md) |
| Parsing a provider's stream, or a new event type | [llm-providers.md](llm-providers.md), [stream-events.md](stream-events.md) |
| `nexus login`, tokens, `auth.json`, refresh-token rotation | [auth.md](auth.md) |
| `nexus models`, the model list, `--model` | [models.md](models.md), [daemon.md](daemon.md#model-selection) |
| Message and part types, `raw` and `origin` | [stream-events.md](stream-events.md) |
| A tool's parameters, limits or path rules | [tools.md](tools.md) |
| Web search (the local SearXNG container) or the `firecrawl` binary's install and release source | [tools.md](tools.md#web_search), [tools.md](tools.md#firecrawl), [config.md](config.md#web), [development.md](development.md) |
| Skills (`SKILL.md`, the `skill` tool, notices) | [tools.md](tools.md#skills-and-the-skill-tool) |
| Command hooks (`[[hooks.<Event>]]`) | [hooks.md](hooks.md) |
| MCP servers, `mcp_tool_search`/`mcp_call`, untrusted-data fencing | [mcp.md](mcp.md) |
| Voice models, dictation, speech downloads or TTS playback | [voice.md](voice.md), [api.md](api.md) |
| File mutation lock, how `edit`, `patch` and `write` act on a file (no read-before-edit guard) | [tools.md](tools.md#file-mutations) |
| Opening, editing or searching host files outside the workspace, recent files | [files.md](files.md) |
| Workspace tools, moving a session's directory, Git worktrees | [tools.md](tools.md#workspace-control-tools), [api.md](api.md#workspace-controls) |
| The Git routes behind Rune's Source Control view: status, history, blame, stash, partial staging, conflicts | [git.md](git.md), [api.md](api.md#project-files-and-git) |
| Steps, max steps, approval callback, tool errors | [loop.md](loop.md) |
| Running tests, lint, uv, repo layout | [development.md](development.md) |
| Agents, their prompts, tools and preferred models | [agents.md](agents.md) |
| General agents: Nex, Annie, Knuth, agent files and toolboxes | [general-agents.md](general-agents.md) |
| Session snapshots, frozen prompts, `AGENTS.md` | [agents.md](agents.md#session-snapshots), [agents.md](agents.md#the-instruction-file) |
| Seeing what happened in a session, down to the wire | [inspector.md](inspector.md) |
| Child sessions, who launched whom | [daemon.md](daemon.md#session-trees-who-launched-whom) |
| Scheduled automations, their conditions, runs and the `automation` tool | [automations.md](automations.md) |
| Tickets: the file format, ids, pictures, limits, the `ticket` tool and session links | [tickets.md](tickets.md), [api.md](api.md#tickets) |
| Scheduling a message to a new session for later | [scheduled-sends.md](scheduled-sends.md), [api.md](api.md#scheduled-sends) |
| Archiving a session tree, list filters, notices while archived | [daemon.md](daemon.md#session-archiving), [api.md](api.md#archive-and-session-lists) |
| Exporting a transcript or a structured session/tree document | [api.md](api.md#session-export), [daemon.md](daemon.md#session-export) |
| Reconnecting a client, durable event ids, cursors, replay and overflow | [api.md](api.md#event-stream), [daemon.md](daemon.md#durable-event-log) |
| A daemon restart, interrupted turns, partial output, lost kernels or jobs after a crash | [daemon.md](daemon.md#crash-recovery), [api.md](api.md#crash-recovery) |
| An endpoint, the event stream, a new client | [api.md](api.md) |
| The Manager (General sessions, its tools and guards, finding sessions, cards, moving the user's screen) | [manager.md](manager.md), [api.md](api.md#the-manager) |
| WhatsApp group or approved direct chats, channel messages and their limits | [channels.md](channels.md), [api.md](api.md#channel-chats) |
| Starting or finding the daemon, projects, sessions, storage, interrupts | [daemon.md](daemon.md) |
