# 14 — Root agent can interrupt or queue for a sub agent, not only steer (Core + clients' labels)

**Wave B** (Core; after 00). Parallel with 02–05, 12, 13. **Before 15** (both edit `nexus-core/nexus/runtime.py`;
same agent may do 14 then 15).

## User request (2026-12-20)

> The parent can message the sub-agent only by steering right now. Give it a way to interrupt and queue as well.
> Interrupt: when the user says stop and go in another direction, the root agent must be able to talk to the sub
> agent and interrupt it — send a message that interrupts instead of steering. Sometimes the sub agent is lost in a
> long bash command, so interrupt works better.

## Current state (read 2026-12-20)

- Tool definition: `message_session`, `Runtime._message_definition()` (`nexus-core/nexus/runtime.py:1186–1203`):
  parameters `session`, `message` only. Description: working → "reaches it before its next model call (a steer)";
  idle → starts a new turn.
- Handler: `run_message` (`runtime.py:3656`) → `_message_child(parent_id, args)`. If the sub agent is working it
  appends to `self.inboxes[child_id]` (seen before its next model call — so a sub agent stuck in a long tool call,
  e.g. a 10-minute bash, sees nothing until that call ends); external workers get `prompt(..., mode="queue")`; idle →
  `prompt(child_id, message)`. Reports route back with `_route_report`.
- The user already has all three modes for any session: `prompt(..., mode="send"|"steer"|"queue")`
  (`runtime.py:4708–4745`) and `interrupt_prompt()` (`runtime.py:4766–4801`: hold the queue, `interrupt()` the
  running turn as Esc does, start a turn with this message first; pending steers/queued messages run after it;
  external workers refuse). HTTP: `server.py:2707` (`mode == "interrupt"`), `:2773`.
- Prefix rule (AGENTS.md): tool definitions are part of the cached prefix; changing the definition is fine as a code
  change, but nothing may change it during a session.

## Design (decided)

- Add an optional `mode` to `message_session`: `"steer"` (default; today's behaviour when working),
  `"queue"` (deliver as the sub agent's next turn after the current one finishes — use the same pending-input queue
  the user's Queue uses), `"interrupt"` (stop the sub agent's current turn **including any running tool call**,
  e.g. kill a running `bash`, then start a turn with this message first — reuse `interrupt_prompt`). When the sub
  agent is idle every mode simply starts a turn.
- External-worker sub agents: `interrupt` → refuse with a clear tool error (as `interrupt_prompt` does) and suggest
  `queue`; `steer` keeps today's queue fallback.
- Check that `interrupt()` actually cancels a running `bash`/long tool in the sub agent (process killed, tool result
  recorded as interrupted, no orphan job); if it only cancels after the tool returns, fix that so interrupt is
  immediate. Background bash jobs (`background=true`) are not killed.
- The interrupted turn must not send the root agent a misleading "finished" report; the root agent gets one answer,
  from the new turn (check `_route_report` and the stopped-child notice at `runtime.py:4394`).
- Tool description (model-facing): say when to use each — steer to add information to work in progress, queue for a
  follow-up after it finishes, interrupt to stop it and change direction (e.g. the user changed their mind, or it is
  stuck in a long command). Keep it short. Wording follows step 15 (root agent / sub agent; no "child"/"parent").
- Timeline (one-timeline rule): the message appears in the sub agent's timeline with its mode, like the user's own
  steer/queue/interrupt rows, labelled as coming from the agent that launched it. Check both clients render the
  existing interrupt/queue styles for agent-sent messages; if they need a label change it lands in both (UI parity),
  and step 02's turn dots count them.
- Update the orchestrate/build agent prompts (`nexus-core/nexus/builtin_agents/*.md`) where they explain
  `message_session`, and `docs/` (subagents/control-tools page).

## Done when

- Core tests: steer/queue/interrupt on a working sub agent; interrupt kills a running long `bash` in the sub agent
  within ~1 s and the new message runs first; queue runs after the current turn; idle → new turn for all modes;
  external worker + interrupt → tool error; exactly one report reaches the root agent.
- A live check in a scratch `NEXUS10_HOME`: root launches a sub agent running `sleep 600` in bash, then
  `message_session(mode="interrupt")` — sub agent stops and follows the new message; screenshot of the sub agent's
  timeline in Rune and the TUI.
- `cd nexus-core && uv run pytest -q`, ruff clean; merged; client pins bumped if labels changed.

## Landed (2026-12-20, Prime `p24-14`)

State: **Done** (screenshots deferred to step 06 integration).

- `message_session` takes optional `mode`: `steer` (default), `queue`, `interrupt`. `steer`/`queue` use the
  pending-input queue (message origin `root agent`/`sub agent`, delivery `steer`/`queued`, so both clients already
  label them); a queued follow-up turn keeps reporting to the same launcher. `interrupt` calls
  `interrupt_prompt(..., suppress_report=True)`, which cancels the turn and its running tool (bash kills its
  process group), suppresses the interrupted turn's report so the root agent gets one answer from the new turn,
  and runs before any pending steer/queue. Idle starts a new turn for every mode. External-worker sub agents
  refuse `interrupt` with a tool error naming `queue`; `steer` keeps the queue fallback. No client label change was
  needed and no client pins were bumped.
- Core tests in `tests/test_children.py` cover steer/queue/interrupt, the long-`bash` kill under 1 s, ordering
  before pending queue/steer, idle modes, worker refusal, launcher origin, and exactly one report. Prompt
  (`orchestrate.md`) and `docs/daemon.md`/`docs/agents.md` updated.
- Not done here: the live scratch `NEXUS10_HOME` check and the Rune/TUI timeline screenshots need the client
  submodules and builds; deferred to step 06 integration.
