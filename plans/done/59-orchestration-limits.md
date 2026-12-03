# 59. Orchestration limits: scout budget, kernels, new skills, oversized images

**Landed 2026-12-01** (59.1–59.4). Unverified: real-provider requests with prepared images; a real orchestration run with the new budgets. Waiting for a free worker slot is not counted in a cell's `timeout_s` and is unbounded (interrupt cancels it). Notes from landing: 59.4 runs the shared preparation first in the native Anthropic builder too, then Anthropic's own limits; 59.2 eviction skips kernels whose owning session is running a turn (`Kernels(is_active=...)`); a session sees its kernel id in the first line of every code result. Notice rows render as `context · Nexus notice: skills added] …` in both clients: the stray `]` is the existing generic notice summary, not specific to this notice.

**2026-12-02 follow-up:** Copilot session `ses_1a234e7919b38867a66` still hit 413 with six individually prepared images (4.13 MB binary, about 5.5 MB base64). An initial 240,000-byte binary cap was superseded at the user's request by OpenCode's screenshot compression and resizing policy, with a stricter 999,900-byte base64 limit rather than its 5 MiB default. Preparing the six original artifacts offline now yields 1,058,278 data-URL bytes total, excluding request text and framing. Original artifacts and stable request prefixes are preserved. This cannot bound a whole request or eliminate all 413s; a total budget needs an explicit context-preserving policy. Real-provider verification remains outstanding.

Source: review of orchestrator session `ses_1a22f4cc331e6179ea6` (2026-12-01, Claude Opus orchestrating 14 children in
`~/repos/wedready`). Findings checked read-only against `~/.nexus/nexus.db` and the code. Decisions by the user the same
day. Nothing here rewrites a frozen system prompt or a session's stored tool definitions: definition text changes apply
to new sessions only, and everything else is an appended notice or an execution-time check.

## Findings

1. **Scout budget.** `SCOUT_MAX_CALLS = 50` (`nexus-core/nexus/runtime.py:179`, applied at `:3008`) counts every
   `execute_tool` call, including calls made inside `code` cells (`loop.py:488–494`). The two scouts that ran out made
   9 and 19 top-level calls (mostly `code`): the scout prompt's advice to batch in `code` spends the budget fastest.
   There is an 80% notice for steps (`STEP_BUDGET_NOTICE`, `loop.py:45`) but none for tool calls.
2. **Kernels.** Children and forks already get their own default kernel (`kernels.py:102–121`, keyed by `session.id`);
   forks cannot borrow (`kernels.py:221`); children cannot be in a worktree (`runtime.py:1347`). The cap
   `MAX_KERNELS = 8` (`kernels.py:33`) is per daemon and counts registered kernels, which live until their tree is archived
   (idle auto-archive after 1 h) or the daemon stops. An idle kernel holds no process, only a heap snapshot
   (`_checkpoint`), yet the same constant caps the worker pool's processes (`kernels.py:113`). A tree of 14 children using
   `code` fills 8.
3. **Skills added mid-session.** `/learn` (NSH `src/commands.ts:380`, TUI `actions.rs`/`app.rs`) calls
   `/api/skill/install` (`server.py:527–552`), which only publishes `skills.changed` for client inventories. The skill
   index is frozen in the snapshot and the `skill` tool description, and the tool rejects names added after session start
   (`runtime.py:3187–3206`). The orchestrator had `skill` but not the new names; scouts never have `skill`.
4. **Shared working tree.** `wedready` has no commits, so worktrees were impossible. `worktree.listed` events are
   published by `Runtime.list_worktrees` (`runtime.py:1946–1954`) when a **client** calls `/api/session/{id}/worktrees`,
   not by the agent (this review's own session has 8 of them and never listed worktrees). The orchestrator prompt already
   requires disjoint ownership. **Decision: no change for now.**
5. **HTTP 413.** Child `ses_1a22f8976b3c53ef3ff` held 3 images from the MCP `browser-use` screenshot tool, two
   unscaled PNGs of ~1.8 MB. On step 134 Codex returned 429, the turn fell back to `copilot/claude-sonnet-5.5`, and Copilot
   returned 413. "17%" was tokens against Codex's window (`runtime.py:3388–3402`; images count a flat 1,000 tokens,
   `counting.py:13`). The orchestrator holds 30 images (~22 MB raw, ~29 MB base64), near Anthropic's documented 32 MB.
   Only the Anthropic dialect prepares oversized images today.

## Decisions (user, 2026-12-01)

- Scout budget 150 tool calls with an 80% notice; no per-child budget parameter.
- Kernel limit much higher ("it's just running Python"); no sharing parameter, the default stays private. Sharing is a
  convention in the tool description: a child the parent **waits on** (`wait=true`) may use the parent's kernel, since
  only one of them runs at a time; a background child must not. A shared kernel needs a variable-ownership convention.
- Skills note goes only to the session `/learn` was run from; it starts a turn there if idle, like other notices.
- Item 4: neither prompt line for now.
- Item 5: downscale oversized images at request time for every provider; no indicator change.

## 59.1 Scout budget (small)

- [x] `SCOUT_MAX_CALLS = 150`.
- [x] Tool-budget notice at 80% of `max_tool_calls` (any session with a call budget: scout, fork), delivered through the
  same path as `STEP_BUDGET_NOTICE`, once per turn: `[Nexus notice: tool budget] About 80% of this turn's tool-call
  budget has been used (calls inside code cells count). Finish the most important checks, then write your report with
  what remains unverified.`
- [x] Tests in `tests/test_fork.py`/loop tests; docs/agents.md table (scout: 150 calls), docs/loop.md budget section,
  docs/tools.md if it quotes the number.

## 59.2 Kernels (small–medium)

- [x] Split the cap: `MAX_KERNELS = 256` registered kernels (idle ones are heap snapshots), and a separate
  `MAX_WORKERS = 16` for the pool's concurrent processes. A cell that cannot get a worker waits for one, it does not fail.
- [x] At the kernel cap, evict the least recently used idle kernel whose owning session is not running a turn, instead of
  failing; a later call on it gets `kernel <id> was reclaimed (idle, limit reached); its variables are gone`. Fail only if
  every kernel is busy.
- [x] Code tool description, new sessions only (keep it brief). Replace the sharing sentence with:
  `Omit kernel_id for your private kernel. A sub agent you wait on may share yours (give it your kernel_id); keep its
  variables under one name it is told, e.g. scout_results. Never share with a background child. Forks cannot borrow.`
  The builder checks how a session learns its own kernel id (code result metadata or an error) and makes it visible to
  the model if it is not.
- [x] Tests (`tests/test_kernels.py`: cap, eviction order, busy kernels never evicted, reclaimed-kernel error); docs/tools.md
  code section (cap, lifecycle, sharing convention), docs/daemon.md if it states the cap.

## 59.3 Skills added mid-session (small–medium; Core plus both clients)

Decision (user, 2026-12-01): only the session the user ran `/learn` from gets the note. Other sessions, children and
skills added by other means (manual copy, another session) get nothing; the orchestrator can pass it on.

- [x] `/api/skill/install` accepts an optional `session` id. NSH (`src/commands.ts:419`) and TUI (`src/actions.rs:1690`)
  send the id of the session `/learn` was run in (none from a screen without a session).
- [x] With a session id, Core appends one user-role notice through the existing notice path (`_notify`/inbox): queued if
  a turn is running, starts a turn if idle (as other notices do). One install of several skills is one notice.
- [x] Note text: `[Nexus notice: skills added] New skills: <name>, <name> (in <dir>). Load one with the skill tool, or read
  <dir>/<name>/SKILL.md.` If the session has no `skill` tool: `Read <dir>/<name>/SKILL.md to use one.`
- [x] The `skill` tool resolves a name missing from the frozen index by rescanning the skill roots at call time
  (execution-time eligibility; the definition is unchanged). This also lets children load the new skills.
- [x] Timeline: renders as the existing `context · … · show details` notice row in TUI and NSH; confirm with paired
  screenshots per the parity skill. Mobile omits context rows; no change.
- [x] Docs: docs/agents.md (skills), docs/api.md (install `session`), notices in docs/loop.md or docs/daemon.md; tests
  for the notice, no-session install, and the rescan.

## 59.4 Oversized images (medium)

- [x] When building a request, for every provider and image source (tool media, MCP, user, read), prepare any image whose
  long edge exceeds 1568 px or whose bytes exceed ~1 MB: downscale, and re-encode to JPEG or WebP where the source format
  is lossless. The stored artifact is unchanged; the transform is deterministic and cached by artifact sha, so the request
  prefix stays byte-stable. Reuse the Anthropic dialect's preparation (`llmhub/anthropic.py`) rather than adding a
  second one.
- [x] One-time effect: existing sessions holding large images get one prompt-cache miss after the upgrade. Accepted.
- [x] 413 stays non-retried (`retry.py`), as now.
- [x] Docs: docs/llm-providers.md (images section); ledger row if old Nexus sent images unprepared.
- [x] Tests: a 1.8 MB PNG fixture in a chat-dialect and responses-dialect request comes out under the threshold; same
  output twice.

## Not in scope / later

- "Forget old images" for orchestrators: revisit after 59.4.
- Clients publishing `worktree.listed` into a session's event stream look like agent activity; a separate small fix.
- Provider/model and request size in the child footer: declined for now.
