# AGENTS.md

This repository (`main`, Nexus 0.10) rebuilds Nexus from the provider wire up. **Read [plans/README.md](plans/README.md)
first** for outstanding work (one file per item); see [docs/porting-ledger.md](docs/porting-ledger.md)
for deliberate changes from old Nexus.

- After every substantial change, automatically commit and push the change to the current branch: `main` when
  working on `main`, or the active branch when working on another branch or in a worktree. Do not include unrelated
  changes in the commit; report any commit or push failure.
- Old Nexus is reference only: branch `nexus01` (also tag `v0.7.2`), checked out at `~/repos/nexus-old`
  (`git worktree add ~/repos/nexus-old nexus01`). Copy
  code from it deliberately, and add a row in docs/porting-ledger.md when you change a
  behavior. Its AGENTS.md and docs do not apply here.
- Keep the context visible: wire events are delivered live; finished diagnostic history is dropped only with a
  `session.compacted` announcement, and clipping is announced. Token deltas are live-only
  with request partial checkpoints; canonical model context is always retained.
- Preserve the request prefix during normal session progress: don't add, remove, reorder or rewrite tool
  definitions or the frozen system prompt as a side effect of a tool call. Declare tools up front and check
  changing eligibility at execution time. Claude caches the prefix and can reject signed thinking if it changes.
- TUI and NSH are peers: **every UI change must be reflected in both, in the same
  change**, including layout, styling, wording, pickers, modals, sidebars, shortcuts
  and interactions. Follow
  [.agents/skills/nexus-ui-parity/SKILL.md](.agents/skills/nexus-ui-parity/SKILL.md).
  A client-specific difference needs the user's explicit approval first, and is then
  recorded in [docs/porting-ledger.md](docs/porting-ledger.md).
- **Mobile is a cut-down client.** iOS and any other mobile target (NSH) has three tabs only:
  Sessions, Manager and Settings (the user may talk to the Manager, view sessions and change the
  settings that apply). A session view shows the session's status, the
  user's messages, the agent's replies and one compact, always-collapsed, non-expandable summary row
  per tool group (in timeline order: running/waiting/finished, the group's counts and diff, no member
  or tool detail), and nothing else: no context header. Mobile can still approve and answer everything
  a desktop client can (allow/deny, questions), through a compact card. Everything else (file explorer, file editor, Git management, the
  integrated terminal and browser, the inspector and the other desktop surfaces) is for
  the TUI and NSH on desktop and web only. The peer rule above applies between the TUI
  and NSH desktop/web. Mobile leaving something out needs no ledger row, but adding
  anything to mobile beyond this list needs the user's approval. Approved (2026-11-09): mobile
  gets all slash commands (for example `/btw`). Approved (2026-11-12): long-press Send offers Queue / Interrupt and send;
  the iPad runs the desktop/web client, not this one (no iPad app). Approved (2026-11-23): the phone
  shows tool groups as summary rows, which replaces the earlier "no tool groups" rule. Approved (2026-11-24, the neutral
  iOS redesign, plans/05 5.5): a Needs-you row in Sessions shows the asked command with Open and Allow once; the
  Sessions tab carries a waiting count; another session waiting shows as a pill in the conversation; the approval's
  "what to do instead" is the composer; a left-edge swipe in a conversation goes back to Sessions (no drawer); opening
  the Manager tab does not start the Manager or its voice. Approved (2026-11-24): subagents are visible on the phone: a
  subagent is a card in the parent's timeline (agent, task, status, model and time) that opens the child session,
  whose header names its parent and whose Back returns there; a root's Sessions row counts its subagents. Approved
  (2026-12-03): on the phone, Return in the composer inserts a newline (only Send sends); the composer shows the
  reasoning effort, and the model name truncates in the middle; a session's header has a Files button listing the
  files that session touched, which open in a read-only viewer with a Share action (iOS share sheet with the file
  itself). Approved (2026-12-03, later): the Files button browses all of the session's workspace files read-only
  (folders, search, the session's changed files marked), with the same viewer and Share; still no editor or file
  operations. On the phone the composer shows the agent as its first 3 letters, no chevrons, the model name, and the
  effort abbreviated.
- One timeline: the "timeline" (or "context line"), which is what the user sees
  as a session in the UIs, reflects the agent's context. Everything the model
  receives is shown in order, and the UI shows nothing the model does not have.
  Presenting context well is a core idea of Nexus. **Exception: the Manager**
  ([docs/manager.md](docs/manager.md)). Its own context (hidden episodes, the state
  snapshot and deltas it is given each turn) has no timeline; the user sees its
  header indicator (braille waves) and notification dropdown (caption, card and typed input), an explicit read-only backend session
  view for debugging, and the full raw log in the inspector. The rule still holds for every session the
  Manager touches: whatever it sends or answers
  shows there, labelled `via Manager`, and what a card shows is what the Manager
  asked to show. Do not add a separate Manager chat implementation; the explicit read-only backend session is for debugging.
  **Exception: external worker children** ([docs/external-workers.md](docs/external-workers.md), decision D2). A
  Claude Code or Antigravity CLI adds context Nexus cannot see, so an external worker's timeline opens with a worker
  card saying the context is incomplete and what was not applied, then shows everything Nexus does observe, in order.
  Nothing else may use this.
- Task tools (`nexus-core/nexus/tools/`) act on the workspace. Changes to Nexus state
  (session, workspace, worktree, model) belong to the control plane, never a task
  tool; the model reaches control only through exposed control tools.
- State lives in `~/.nexus` (`$NEXUS10_HOME`) once `nexus migrate` has marked it; until then `~/.nexus` is old Nexus's and `~/.nexus10` a pre-release home. Never run `nexus migrate` against the real home from an agent session, and use a scratch `$NEXUS10_HOME` for tests.
- Update the matching file in `plans/` (and `plans/landed.md`) when a step lands or a decision changes.

The Python core is `nexus-core/` (a uv project: `pyproject.toml`, `uv.lock`,
`.python-version`, package `nexus/`, `tests/`). Run uv from that folder:

```sh
cd nexus-core
uv sync                        # venv + deps + dev group
uv run pytest -q
uv run ruff check nexus tests
uv run nexus login codex       # or: login codex --device
uv run nexus chat --wire       # see every request and SSE event
uv add <pkg>                   # never pip install
```

NSH web tests, from `nexus-nsh`: `node scripts/nsh-web.mjs test --target web <file>.test.tsx`
(no `--browser` or llvm `PATH` needed; never `npx nsh`). Visual checks: the
`nexus-nsh-web-screenshots` and `nexus-tui-screenshots` skills, not ad-hoc Playwright scripts.

The repo launcher `scripts/nexus` gives whole-repo shortcuts from any
directory when linked into `~/.local/bin`: `nexus`/`nexus tui`, `nexus build`,
`nexus web`, `nexus restart`, `nexus check`. See
[docs/development.md](docs/development.md#shortcuts).

## Docs

[docs/README.md](docs/README.md) indexes the docs, which describe the current
code. Read the matching page before changing an area, and update it in the same
change as the code.

| You are working on… | Read |
| --- | --- |
| Providers, dialects, request bodies, replay, redaction | [docs/llm-providers.md](docs/llm-providers.md) |
| Sign-in, `auth.json`, token refresh | [docs/auth.md](docs/auth.md) |
| models.dev catalog, `provider/model` refs, default model | [docs/models.md](docs/models.md) |
| Conversation types, stream events, loop events, JSON codec | [docs/stream-events.md](docs/stream-events.md) |
| read, bash, edit, write, ask, code | [docs/tools.md](docs/tools.md) |
| The agent loop and approval | [docs/loop.md](docs/loop.md) |
| uv, tests, ruff, repo layout | [docs/development.md](docs/development.md) |
| Agent files (frontmatter + prompt) | [docs/agents.md](docs/agents.md) |
| Session inspector web page | [docs/inspector.md](docs/inspector.md) |
| HTTP API and event stream | [docs/api.md](docs/api.md) |
| Daemon, projects, sessions, turns, approvals | [docs/daemon.md](docs/daemon.md) |
| The Manager (voice agent above all sessions): hidden sessions, tools, authority, cards, navigation | [docs/manager.md](docs/manager.md) |
| Tabs, groups and splits (files, terminals, sessions as tabs; plan 45) | [docs/layout.md](docs/layout.md) |
| External workers: Claude Code (PTY) / Antigravity (ACP) CLIs as child sessions | [docs/external-workers.md](docs/external-workers.md) |
