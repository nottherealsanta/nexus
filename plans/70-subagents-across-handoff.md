# 70 — Sub agents survive a handoff

**Status: planning only** (user request 2026-12-08). Nothing is implemented. Needs the user's answers in §6 before
step 1.

## 1. Why

Comparing OpenCode's orchestration with ours (reference checkout `references/opencode`, `dev` at `e1ab2c8e`), the one
idea worth taking is OpenCode's sub agent roster at compaction: when it compacts a parent's context it adds a
`<subagents>` block listing direct children with ID, agent, title and running/idle state. It lists every running child
plus up to 10 recent idle ones, 20 at most (`packages/core/src/session/compaction-subagents.ts:13–107`).

Nexus has no in-place model-context compaction: canonical context is never rewritten, and diagnostic compaction drops
only diagnostic events (`nexus-core/nexus/retention.py:16–23`). The equivalent moment is **handoff**: manually
(`POST …/handoff`) or automatically after a completed turn at `[context] handoff_percent` (default 80), Core asks the
model for a summary and starts a **new root session** from it (`runtime.py:2851–2910`, `oneshot.py:34–49`,
[api.md](../docs/api.md#handoff-titles-and-btw)). For an orchestrator this loses its sub agents in three ways:

1. **The summary may drop them.** The handoff headings (Goal, State, Decisions, Files and commands, Open questions,
   Next steps) say nothing about sub agents, so their IDs, roles and states survive only if the model chooses to
   write them down.
2. **The new session cannot reach them.** `message_session` accepts only `child.parent_id == parent_id`
   (`runtime.py:3589–3591`); the children belong to the old session, so the new one can neither steer nor follow
   up, even with the right ID.
3. **Reports go to the old session.** A background child's report is routed through the in-memory `Runtime.notify`
   map, child → parent (`runtime.py:404–405, 3698–3708`). A child still running at handoff reports into the old
   session, which nobody is driving. Automatic handoff happens after a completed turn, so running background children
   are common there.

A related gap, not caused by handoff: `notify` and `inboxes` are in memory, so after a daemon restart a child that
finishes has no route back to its parent (`runtime.py:404–405`; recovery in `recovery.py:147–162` does not rebuild
them).

## 2. Proposal

**A. Core-written roster in the handoff message.** Core, not the model, appends a `Sub agents` section to the new
session's first message (after the summary, inside the same message, so the frozen prefix and tool definitions are
untouched). It lists the old session's direct children, built from `Store.children` (`store.py:1410–1415`) plus live
state (`Runtime.turns`, `errors`, `notify`, `inboxes`):

- every child that is running, or has a report not yet delivered, or failed or was interrupted in its last turn;
- then the most recently updated idle children, up to 10; 20 rows at most, with "and N more" when clipped;
- per row: session ID, agent, title, state (`running` / `idle` / `failed` / `interrupted`), and the existing size line
  from `_child_size` (`runtime.py:3654–3668`); the size is fetched in one query for all rows, not one per child.

Because the message is model context, both clients already show it in the timeline (one timeline). The clients only
need it to render readably: the section is Markdown, so no client change is expected. Step 4 checks that.

**B. The continuation inherits the children.** Ownership follows the handoff chain instead of rewriting
`parent_id` (the child's `parent_call_id` must still point at the call in the old session that launched it):

- `message_session` accepts a child whose parent is this session **or any session this one continues from**
  (`continued_from` chain);
- at handoff, every `notify` entry pointing at the old session is moved to the new one, and reports delivered later
  go to the newest continuation (`continued_to`). The old session gets nothing new.

**C. Handoff summary wording.** Add one line to `HANDOFF_INSTRUCTION` (`oneshot.py:34–49`): name the sub agents that
open work depends on, by ID, under Next steps. Core's roster gives the facts; the summary says what each one is for.

**D. Durable report routes (separate, optional).** Store pending child → parent routes (a column on the child session
or a small table) and rebuild `notify` on startup, so a report after a restart is still delivered. It fixes the
restart gap from §1 and makes B survive restarts too.

## 3. Steps

1. **Roster builder** (Core): `Runtime._child_roster(session_id) -> str` with the selection and bounds above; unit
   tests in `tests/test_children.py` for ordering, the 20-row bound, states and the one-query size lookup.
2. **Roster in handoff** (Core): append it in the handoff path (`runtime.py:2866–2882`) when the old session has
   children; omit the section when it has none. Plus the §2.C instruction line. Tests in
   `tests/test_context_sessions.py` for manual and automatic handoff with running and idle children.
3. **Inherited ownership** (Core): `message_session` lineage check and moving `notify` routes at handoff; tests that the
   new session can message an old child and receives a running child's report, and that unrelated sessions still
   cannot.
4. **Clients check** (TUI + Rune, parity): a mock scenario with a handoff whose message carries a roster; screenshots in
   both clients via the screenshot skills. Change rendering only if the section reads badly.
5. **Durable routes** (§2.D), if the user wants it in this plan.
6. **Docs:** [api.md](../docs/api.md#handoff-titles-and-btw) (handoff message contents, report routing),
   [agents.md](../docs/agents.md) (orchestration: children across a handoff), the `message_session` tool description
   in `runtime.py:1128–1144` if its wording says "a sub agent you launched", and this plan's status in
   [README.md](README.md).

Validation: `cd nexus-core && uv run pytest -q tests/test_children.py tests/test_context_sessions.py`, then
`nexus check`.

## 4. What does not change

- No in-place context compaction is introduced; canonical context stays as it is.
- Children can still not launch children; nesting limits and per-agent launch allowlists (also in OpenCode) are out
  of scope.
- `parent_id` and `parent_call_id` are never rewritten; the inspector and the tree of sessions stay as recorded.

## 5. Risks

- A long roster costs tokens in every later request of the new session: hence the bound and the one-line rows.
- Lineage ownership must not let a session reach children of an unrelated session: the check walks `continued_from`
  only.
- Moving `notify` at handoff races a child finishing at the same moment: do both under the runtime's existing
  session lock or event loop step, and test it.

## 6. Questions for the user

1. **Ownership (B):** should the new session inherit the old session's children (recommended), or should the roster
   be read-only information, so old children cannot be steered after a handoff?
2. **Automatic handoff with running children:** proceed and route their reports to the new session (recommended,
   with B), or postpone automatic handoff until no child is running?
3. **Durable routes (D):** include them in this plan, or file them separately?
4. **Roster size:** OpenCode's numbers (all active + 10 recent idle, 20 max), or smaller?
