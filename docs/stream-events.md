# Stream events and types

Everything a provider returns is normalized into the types in
`nexus/llmhub/types.py`. The agent loop adds its own events ([loop.md](loop.md)).
All types are frozen dataclasses with `slots`.

## Durable event identity

Durable events are committed before delivery. Their `id` is an autoincrement
row id and their SSE `cursor` is `<generation>:<id>`. `seq` is daemon-local
publish order and is never a reconnect cursor. Session events carry `session_id`;
globals carry null. Generation is stable across restarts/copies. Malformed,
wrong-generation, ahead and below-floor cursors require explicit resync.

Both clients apply wire diagnostics in order without recalculating whether a
session tree has finished. They do that check only for events that can change
its busy state; a root's completion cue still waits for its active descendants.

`text_delta`, `reasoning_delta`, `tool_call_started` and `tool_args_delta` are
live-only: `id: null`, no SSE id or cursor. Their data gains `request_id`,
`seq` (request-local) and `part_index`. `part_done` has the same correlation
fields and remains durable. A client registers its stream, reads `/turn`, seeds
from the running request's `partial`, then applies only events beyond that
partial's sequence for the same request. `part_done` replaces the indexed part
with its exact final encoding; it does not append the folded text a second time.
A new request starts fresh scratch. Saving the assistant message clears it.
Older clients may drop these deltas or repeatedly resync while streaming; update
both clients. Saved messages remain canonical and available.

`request_speed` is also live-only with `id: null` and data
`{request_id, tokens_per_sec, estimated}`: while streaming, an estimate
(delta characters / 4 over the window since the first generated delta) is
emitted at most once per second (`estimated: true`); the final event on `Done`
carries the exact value (`estimated: false`, or `null` when unavailable).

`turn_request.partial` is a diagnostic checkpoint, persisted at one-second
intervals and completed-part/terminal boundaries. `/turn` serves current memory
while running. When the user interrupts, the text streamed so far is saved as an assistant
message (announced as `message.added` before the interrupted error), so the model
and every client keep it; reasoning and unfinished tool calls are not kept.
Other interrupted or failed partials stay diagnostic-only, never model context.

Wire envelopes use `payload_state: full|expired`. Their bodies are compressed
and content-addressed in `event_body`; request manifests share history items,
schemas, instructions and inline data-URI components. Reference edges release
unreferenced components when an envelope expires or is removed. Readers accept
both versioned manifests and legacy whole bodies. Expiry returns an explicit
`$nexus_payload: expired` marker while keeping id/type/cursor position.

Finished sessions lose diagnostic events once archived or idle for 24 hours,
subject to recovery, waits, jobs, replay/outbox and keep-diagnostics protection.
Deletion and a `session.compacted` marker commit atomically. Cumulative removed
range/count/time live in `session_compaction` for inspector/export notices.
Messages, snapshots, turn records and usage remain independent of diagnostics.
Continuing a compacted session writes new events normally.

The log floor is the conservative resync boundary: **every cursor below it**
gets 410, including cursors whose interleaved rows remain retained. At the floor
resumption is valid. Prefix retention and compaction never reuse ids. Numeric
gaps on a filtered stream do not by themselves mean loss. `bus.overflow` is
explicit stream control with the last durable id; id-less events never advance it.
Global `log.retention` announcements are rate-limited. Details and settings:
[daemon.md](daemon.md#durable-event-log), [api.md](api.md#event-stream).

Terminals publish no session events. Raw PTY output stays on the dedicated terminal
stream; see [terminals.md](terminals.md).

## Conversation

A conversation is a list of `Message`s made of ordered parts.

| Type | Fields | Meaning |
| --- | --- | --- |
| `Image` | `data_url`, `name="image.png"`, `artifact`, `mime` | A user image. As sent, its bytes as a base64 data URL; stored, a reference to its artifact (`artifact`, `mime`, no `data_url`; JSON `{type, name, artifact, mime}`, API 1.7) whose bytes are filled in only for a provider request |
| `Text` | `text`, `origin=None`, `raw=None` | Plain text |
| `Reasoning` | `summary`, `origin=None`, `raw=None` | Visible reasoning summary; `raw` carries the opaque state to send back |
| `ToolCall` | `id`, `name`, `arguments` (JSON text exactly as the model produced it), `origin=None`, `raw=None` | A tool call |
| `ToolResult` | `call_id`, `output`, `is_error=False`, `media=()`, `raw=None`, `diff=None` | The result of a call; no `origin`. `diff` is a unified diff recorded by a line-range `edit` for clients only: providers never read it, and it is not part of what the model sees ([tools.md](tools.md#file-mutations)). `media` is images the tool returned, `Media(artifact, mime, name)`; JSON never carries their bytes ([llm-providers.md](llm-providers.md#tool-result-media)) |
| `Message` | `role` (`"user"`, `"assistant"` or `"tool"`), `parts` (tuple) | |

`Part = Text | Reasoning | ToolCall | ToolResult | Image`.

`origin` is the provider that produced the part (`"codex"`, ...). `raw` is the
exact wire item: the Responses output item for codex and grok, and for chat
providers `{"field": "<reasoning field name>"}` on `Reasoning` (other chat parts
have `raw=None`). User text and tool results have `origin=None`. Replay rules are
in [llm-providers.md](llm-providers.md).

Roles in practice: the user message holds a `Text` followed by any `Image` parts; the assistant message holds
the parts of one model step in the order they finished; the `tool` message holds
one `ToolResult` per call of that step.

### Request

| Field | Meaning |
| --- | --- |
| `model` | Bare model id (no provider prefix) |
| `instructions` | System prompt |
| `messages` | Tuple of `Message` |
| `tools` | Tuple of `ToolSpec(name, description, parameters)` (JSON schema) |
| `reasoning_effort` | e.g. `low`, `medium`, `high`, or `None` |
| `conversation_id` | Stable per conversation; used for prompt caching and session headers |

## Provider stream events

`provider.stream(request)` is an async iterator of `Event`:

| Event | Fields | Emitted when |
| --- | --- | --- |
| `WireRequest` | `method`, `url`, `headers` (credentials redacted), `body` | Once, before the HTTP call. Auth failures happen before it |
| `WireResponse` | `status`, `headers` (redacted) | Once, when the response head arrives (also for HTTP errors, just before the `ProviderError`) |
| `WireEvent` | `name`, `data` | For every SSE event, as received, before the events derived from it. `data` is parsed JSON, or the raw string if it is not JSON (`"[DONE]"` for chat) |
| `TextDelta` | `text` | A chunk of assistant text |
| `ReasoningDelta` | `text` | A chunk of reasoning summary |
| `ToolCallStarted` | `id`, `name` | A tool call begins |
| `ToolArgsDelta` | `id`, `delta` | A fragment of the call's JSON arguments |
| `PartDone` | `part` | A finished part, ready to append to the assistant message |
| `Usage` | `input_tokens`, `cached_input_tokens`, `output_tokens`, `reasoning_tokens` (all default 0) | Once per response, when the host reports usage |
| `Done` | `stop`, `response_id=None`, `detail=None` | Last event of a response |

`Done.stop` is one of `end_turn`, `tool_calls`, `max_tokens`, `other`.
`detail` carries the provider's reason for `other` (and the incomplete reason
for Responses).

Ordering differs by dialect. Responses emits `PartDone` as each output item
finishes, so text and tool calls interleave with deltas. Chat emits every
`PartDone` after the stream ends: reasoning, text, then tool calls by index,
followed by `Usage` and `Done`. A sample sequence per dialect is in
[llm-providers.md](llm-providers.md#streaming).

Failures raise `ProviderError` from the iterator; they are not events.
Fields: `status` (default none), `body` (default none), `phase`
(`transport`, `response` or `stream`; default `stream`) and `retry_after`
(seconds, when the provider sent a valid one) and `network_kind` (the `httpx.TransportError` class name when the connection itself failed; none for any HTTP response). Retries are allowed only
before response stream events.

## Loop events

`Agent.turn(text)` yields every provider event unchanged plus these
(`nexus/loop.py`). `LoopEvent` is `Event` plus `StepStart`, `ToolStart`, `ToolEnd`, `MessageAdded`, `TurnEnd`, `RetryScheduled`, `RetryStarted`, `RetryExhausted`, `ModelFallback` and `HookFired`.

| Event | Fields | Emitted when |
| --- | --- | --- |
| `MessageAdded` | `message` | Each time the loop appends to history: the user message (first event of a turn, unless it is a manual continuation), each assistant message (after its provider stream ends), each tool message (after all its results) |
| `StepStart` | `step` (from 1) | Before each provider request |
| `ToolStart` | `call`, `args` | Just before a tool call is checked, approved and run. `args` is `None` when the arguments are not a JSON object |
| `ToolEnd` | `call`, `result` | After the call finished, was declined, or failed; `result.is_error` tells which |
| `TurnEnd` | `stop`, `steps` | Last event of a turn. `stop` is the final `Done.stop`, `"max_steps"`, `"tool_budget"` for an ordinary fork that finished after a tool-budget nudge, or `"blocked"` (steps `0`) when a `UserPromptSubmit` hook blocks the prompt |
| `RetryScheduled` | `attempt`, `next_attempt`, `attempt_id`, `delay`, `reason`, `status`, `retry_after`, `max_attempts`, `phase` | A retryable pre-stream failure; the next attempt starts after `delay` seconds. `phase` is `retry`, or `waiting_network` when the connection itself failed: no attempt limit, the same model, no fallback |
| `RetryStarted` | `attempt`, `attempt_id` | The next provider attempt is starting |
| `RetryExhausted` | `attempts`, `attempt_id`, `reason`, `status`, `retry_after`, `max_attempts` | No further attempt fits the policy or remaining budget; the error ends the turn unless a fallback is available |
| `ModelFallback` | `previous`, `model`, `reason` | A child switches to its next frozen fallback after a failure before any response stream event; a context notice follows |
| `HookFired` | `hook`, `event`, `decision`, `message`, `error`, `seconds`, `tool`, `call_id` | A command hook ran. Encoded as `hook_fired`. Only what it adds to context becomes a message ([hooks.md](hooks.md)) |

One turn with one tool call:

```
MessageAdded(user)
StepStart(1)
WireRequest, WireResponse, WireEvent..., deltas, PartDone..., Usage, Done(tool_calls)
MessageAdded(assistant)
ToolStart(call, args)
ToolEnd(call, result)
MessageAdded(tool)
StepStart(2)
WireRequest, WireResponse, WireEvent..., TextDelta..., PartDone(Text), Usage, Done(end_turn)
MessageAdded(assistant)
TurnEnd("end_turn", 2)
```

### What the daemon stores from them

The daemon's turn task (`Runtime._run`) keeps a durable summary of each turn
beside publishing every event:

| Event | Stored |
| --- | --- |
| `StepStart` | a `turn_request` row with the `provider/model` ref and reasoning effort this step runs with (read after the loop re-binds the agent, so a model change between steps shows per request) |
| `ReasoningDelta` … reasoning `PartDone` | `reasoning_seconds`: from a reasoning part's first delta to its `PartDone`, or to the first `TextDelta`/`ToolCallStarted` when the dialect sends `PartDone` late; summed over the request |
| `Usage` | the attempt's usage (the last report wins), the request's usage (the sum over its attempts) and the session's `session_usage` ledger row for its model |
| first generated delta … `Done` | `first_output_at` (first text, reasoning or tool-call delta timestamp) and `output_tps`: the successful attempt's usage `output_tokens` (which already includes reasoning tokens once) divided by seconds from that delta to `Done`. Falls back to `wire_started` (else attempt/request start) → `Done` when there is no first output, when reasoning was hidden/summarized (`reasoning_tokens > 0` and streamed reasoning delta chars / 4 < 0.5 × `reasoning_tokens`), or when the first-output window implies > 3000 tok/s. `null` when usage is missing or the chosen window is under 0.05 s. A retry resets the window. External workers and the Claude Agent SDK adapter report `null` |
| `TurnEnd` | `turn.ended = {stop, steps}`, before the turn is closed |

After the turn closes the daemon publishes `turn.summary`, a durable event whose
`data` is the turn's entry from `GET /api/session/{id}/turn`
([api.md](api.md#turn-summaries)). It is published for completed, failed and
interrupted turns (which never yield `TurnEnd`), before the closing
`session.status` idle, and by startup recovery once it has closed a turn.

## JSON encoding (`nexus/codec.py`)

Storage and the HTTP API use this encoding.

`to_json(value)`:

* A dataclass becomes a dict `{"type": <name>, <field>: ...}` with fields encoded
  recursively, in field order.
* Lists and tuples become lists; dicts are encoded value by value; anything else
  passes through unchanged.
* The `type` name is `text`, `reasoning`, `tool_call` or `tool_result` for the four
  parts, and otherwise the class name in snake case (`WireRequest` becomes
  `wire_request`, `ToolCallStarted` becomes `tool_call_started`, `StepStart`
  becomes `step_start`, `Message` becomes `message`).
* A `text` part that came from a collapsed paste also has `"collapsed": true`;
  its `text` is still the full pasted content, and providers send it unchanged.
* A collapsed `text` part may have a short `label` (emitted only when set) for
  clients to display as an inline `[label]` chip; its `text` remains the exact
  model-facing content, so providers still receive only `text`. Ordinary text's
  shape is unchanged.

```json
{"type": "tool_call", "id": "call_1", "name": "read", "arguments": "{\"path\":\"a.txt\"}", "origin": "codex", "raw": {"type": "function_call", "call_id": "call_1"}}
{"type": "tool_end", "call": {"type": "tool_call", "...": "..."}, "result": {"type": "tool_result", "call_id": "call_1", "output": "...", "is_error": false}}
{"type": "done", "stop": "end_turn", "response_id": "resp_1", "detail": null}
```

Messages and parts round-trip exactly:

* `message_to_json(m)` returns `{"role": ..., "parts": [...]}` (no `type` key).
* `message_from_json(data)` rebuilds the `Message`.
* `part_from_json(data)` builds a part from its `type` tag; only the four part
  types decode. Each part's `raw` survives, so replay stays lossless after a
  round trip. Events encode one way only.

## Bash jobs

A background bash job (`bash` with `background: true`) publishes `bash.started`
with its metadata, then `bash.finished` with status, exit code, duration, counts
and a clipped output tail. Both are stored in the starting session's event log.
The full retained output is available from `GET /api/bash/{id}` until the job is
evicted. A finish also enters the session as a notice message, so the model sees
it without polling. Killed jobs also finish; a job killed for session/project
deletion or daemon shutdown is silent.

Desktop clients render the collapsed completion notice as **Background Shell Done** only. Clicking (or Enter in the TUI) opens the unchanged full notice, including the command, status and retained output. This is presentation only; the model still receives the full notice.

## Questions

`question.asked` carries one pending request: id, session id, tool call id, the
validated questions (ids, text, options with labels/previews, `multiple` and
`allow_free_text`, always true because every question accepts a custom answer),
and its creation time. It is stored in the asking session's event log; a question
asked from inside `code` uses the nested call id.

`question.replied` is the single resolution event. With `outcome: "answered"` it
carries the validated answers in question order. With `outcome: "cancelled"` it
carries an empty `answers` list and a `reason` (interrupted turn, deleted
session/project, daemon shutdown, or cancelled code cell). Startup recovery adds
a cancellation for a question a daemon crash left pending. There is never a
second reply event: a duplicate or late API reply gets 409. The tool's result
then enters the conversation once, as an ordinary `tool` message. Schema and
limits: [tools.md](tools.md#ask); endpoints: [api.md](api.md#endpoints).

## Approvals

`permission.asked` carries the pending request. `permission.replied` carries
`id`, `allow` and, for every new reply, `outcome` (`allowed`, `denied` or
`cancelled`) with `session_id`; a cancellation also has `reason`. Startup
recovery publishes a cancellation for an approval the crash lost, with
`allow: false`, so a client can close its waiting card. The old approval id no
longer exists and a reply gets 404.

## Code cells

The runtime publishes `code.call` for each finished nested task call: kernel id,
cell, index, parent code call id, tool, arguments, output and error (null on
success). A call stopped by a timeout or interrupt has an error and empty
output. `code.cell` records source, caller, stdout, value repr, duration and
error for a finished cell (including an aborted one). Both are stored in the
caller's session event log. `kernel.deleted` announces deletion or forced state
loss.


## Handoff events

Every handoff attempt has a durable `handoff_id`. On the old session:
`session.handoff_started {session_id, handoff_id, reason, started_at}` is stored before the summary request;
`session.handoff {from, to, reason, usage, handoff_id}` marks a completed continuation, and
`session.handoff_failed {session_id, reason, error, handoff_id}` a failed attempt. A manual handoff stopped before
the new session is created emits `session.handoff_stopping {handoff_id}` and then
`session.handoff_stopped {handoff_id, started_at, stopped_at}`; startup recovery emits `session.handoff_stopped` for
a user-started run a restart interrupted. Removing a stopped handoff emits `session.handoff_removed {handoff_id}`.
These rows live in the `handoff` table (not only in the event log), so session JSON's `handoff` (the running/stopping
attempt or null) and `stopped_handoffs` (non-removed stopped attempts, oldest first) survive reopening, restart and
event pruning. Stopping never adds a message, changes context or changes the next request prefix, and automatic
handoffs never accept stop or remove.

## Workspace control events

`session.workspace_tools` records that the on-demand workspace tools were
activated: `{active: true, entry, tools}`. It is stored in the session's event
log; the tool result (or the API notice) holds the definitions.

A session created with `worktree: true` (plan 48) starts with the tools active and gets its
`[Nexus notice: start in a worktree]` notice as an ordinary `message.created` (user role) before the
first user message. Its `worktree_request` state is carried by `session.created` / `session.updated`;
`session.updated` is published when a turn ends while the request is still unmet
([api.md](api.md#starting-in-a-worktree)).

`browser.failed` and `browser.tools_changed` (the browser tools' process) are session-scoped and carry the same payloads as their
`mcp.*` counterparts.

`browser.tabs` (`{session, browser}`, session-scoped; `browser` is `nexus` or `chrome`) says the tabs a session's browser tools own changed: one opened or closed (a call, a close from the resources view, the 10-minute idle close, a tab taken over by another session (both sessions get one), or the process quitting), or one of its tabs changed URL or title after a call. Clients reload `GET /api/browser/tabs`.

`browser.activity` (`{target, session, state, action, x, y, at}`, session-scoped) reports shared control of a Nexus-browser page (plan 68 D2). `state` is `waiting` while an agent `browser_exec` call soft-yields to recent user input (the other fields are null), `acting` for one agent pointer/typing action with `action` (`click`, `scroll`, `type`, `key` or `fill`), its viewport CSS-pixel point `x`/`y` when the helper knows it (clicks and scrolls do; typing and fills do not, so both are null) and wall-clock seconds `at`, and `idle` when the yield ends (fields null). Clients draw a fading marker at the point and a quiet "Agent is waiting for you to pause" while waiting. There is no take/hand-back card and no controller state on tabs; reload `GET /api/browser/tabs` only for tab changes (`browser.tabs`).

`browser.window` (`{browser: "nexus", window, extension}`; global, not session-scoped) says the Nexus browser's window changed: `window` is `stopped`, `minimized`, `normal` or `headless`. Published when the browser launches or quits and on `POST /api/browser/show` / `hide`. The window can also be minimised or restored by hand in the browser, which Core does not see; clients reload `GET /api/browser` for the current value.

`browser.front` (`{tab, browser, activate}`, session-scoped to the tab's owner) says Core brought a tab forward (`POST /api/browser/tabs/{id}/front`, the TUI's `f`, or `show_browser()`) or a browser call opened a new tab in a window that is already open. `tab` is null when Core only wants the window itself activated. `activate: false` means select the tab without taking focus (a newly opened tab); the local `nexus-rune --browser-window` selects the tab and, when `activate` is true, raises its window.

A user message with `origin: "browser"` (a point-and-comment from the extension, [tools.md](tools.md#browser-tools)) arrives as an ordinary `message` event, or as `input.added` first while the session's turn runs, with `origin: "browser"` at the message level; clients label it `via Browser`. The extension's own channel (`/api/browser/ext/…`) is not part of the event stream.

`browser.session` (`{session_id, browsers, chrome_granted}`, session-scoped) says which browsers the session has used (`nexus`, `chrome`, in that order) or whether it holds the Chrome grant changed: it first used a browser, an "Allow for this session" answer granted Chrome, or the grant was revoked (`DELETE /api/session/{id}/browser/chrome` or `DELETE …/grant`). Same shape as `GET /api/session/{id}/browser` plus `session_id`.

`permission.asked` for a `user` browser call also carries `title: "Use your browser"`, `reason`, `browser: "user"` and `grant: "browser:user"`; its `args` lead with `reason`.

`browser.install` (`{state, bytes, total, error?}`, global) reports the consented Nexus Browser download: `state` is `downloading`, `ready` or `broken`; `bytes`/`total` are download progress and `error` explains a failure. The same state is in `GET /api/browser` under `install` ([tools.md](tools.md#browser-tools)).

`session.escalated` records a child's `escalate` call: `{needed, why, parent_id}`.

Historical `session.message_tool` events (`{active: true, tools}`) record the old
behavior of exposing `message_session` on first delegation. Core no longer emits
this event: eligible new sessions declare the tool in their starting snapshot.

`session.directory_changed` records an applied move: `from`, `to`, `branch`,
`repository`, `worktree`, `source` (`tool` or `api`), `project_id`, the
`frozen_directory` (the directory baked into the system prompt) and a bounded
`instructions` record (path, status, bytes, sha256). The forward announcement is
an ordinary stored message: the tool result for a model-driven move, or a user
message added immediately (idle) or before the next model request (busy) for an
API move. The event is published only when the move is applied, so a pending API
move is visible first in session JSON's `directory_change`.

`worktree.listed`, `worktree.created` and `worktree.deleted` are stored in the
session that issued the control operation. They carry the repository, main
checkout, operation result and (for listing) every registered worktree's path,
branch, flags and working-tree state. Worktree operations never move the
session, so clients update worktree/git views without changing the session
directory.

## Scheduled sends (global, not in a session)

`scheduled_send.updated` carries `{scheduled_send: {...}}` whenever a
[scheduled send](scheduled-sends.md) is created, cancelled, sent or fails. It is global: there is no session until a
send fires, and the event never enters a session's timeline or model context. The record shape and states are in
[scheduled-sends.md](scheduled-sends.md#record).

## Files and Git events (global, not in a session)

The leased watcher ([api.md](api.md#leased-workspace-watching)) and the file writer publish **global** events: they
carry no `session_id`, so they never enter a session's timeline or its model context. Clients use them only to
invalidate the Files tab, the Git tab and an open editor.

| Event | Data | When |
| --- | --- | --- |
| `files.changed` | `project_id`, `workspace`, `source` (`disk` or the writer), `paths` (at most 256, workspace-relative), `omitted`, `polling?` | A debounced (250 ms) batch of changed files, Git-ignored paths removed; or a Nexus write. `omitted > 0` or `polling: true` means invalidate broadly. No file contents are carried. |
| `git.changed` | `project_id`, `workspace`, `source`, `polling?` | `HEAD`, the index or refs changed (also with any `files.changed` batch), a Git action finished, or every 3 s while polling. |
| `files.watch` | `project_id`, `workspace`, `source`, `status: "polling"`, `poll_seconds` | The native watcher could not start: clients show **Polling every 3 seconds**. |

## Archive events

`session.attention` `{id, attention}` says that a root session's [attention](api.md#attention) changed. It is stored
in that root's event log, follows the event that caused it (for a turn: after the idle `session.status`), and
carries the whole new value: `{"id": "ses_root", "attention": {"state": "finished", "since": 1766650000.0,
"reason": "finished", "session_id": "ses_root"}}`, or `{"id": "ses_root", "attention": null}`.
`session.seen` `{session, root}` is live only and says a client showed the session.

`session.archived` and `session.unarchived` mark a whole root tree's transition.
Data: `{root, sessions: [ids], archived, revisions: {id: revision}}`. The transition bumps each session's revision and `revisions` carries the new values, so a client's next `If-Match` write is current. The event is stored in the root
session's event log; `sessions` includes the root and every descendant. An
unchanged repeat publishes nothing. Session JSON carries `archived` separately
from `status` (`busy`/`idle`).
Automatic notices respect archive state. A background job finishing publishes
`bash.finished` as usual. If the target session is archived, its notice is
saved as an ordinary user message (`message.added`) instead of starting a turn;
the provider is not called. The stored notice is part of the context the model
receives when the user unarchives and resumes. A `wait: false` child cannot run
under an archived tree (archive refuses a busy descendant), but the same notice
path applies to any automatic notification.

## Session snapshots

`session.snapshot` records one-time reconstruction of an older session's
configuration, with the snapshot summary and its explicit historical limitation.
New sessions carry their snapshot summary in `session.created`; explicit updates
appear in `session.updated` and model-visible forward notices. Notices received
while a call is running are saved after its tool results, before the next model
request, as ordinary `message.added` items.

## Manual continuation

`POST /api/session/{id}/continue` starts an ordinary turn with no new user
message ([api.md](api.md#manual-continuation)). The provider sequence is the
normal one: `session.status` busy with `turn_id`, `origin: "continuation"` and the
`continuation` link, then `step_start`, `wire_request`, the stream events,
`part_done`, `usage`, `done`, messages and any tool events, then `turn_end`,
`session.status` idle with the same `turn_id` and origin. No synthetic user
`message.added` is emitted.

If the daemon had to close dangling tool calls first, one tool `message.added`
and one user `message.added` carrying
`[Nexus recovery: continuation reconciled interrupted tool calls]` appear before
the busy event. They are committed once; a later continuation appends nothing
again. `origin` is `prompt` for an ordinary prompt and `continuation` for this
endpoint; startup recovery publishes `turn.recovered` instead and carries the
recorded origin and continuation link.

## Crash recovery

A daemon restart reconciles turns it left unfinished ([daemon.md](daemon.md#crash-recovery)).
Recovery publishes only durable, replayable facts:

- `turn.recovered` once per turn: `outcome` (`interrupted`, or `completed`
  when the turn's `ended` record proved the loop finished; a turn left open without one is `interrupted`), the recorded `origin`
  (`prompt` or `continuation`; null for an older turn) and `continuation` link,
  the request state, restored `assistant_message` and `tool_message` ids, each
  tool call's classification, cancelled waits, lost runtime state, the
  diagnostic-only partial-output counts and the notice message id.
- `message.added` for a restored assistant message (parts that were completed
  before the crash, with `origin` and `raw`), for the single tool message that
  closes the calls, and for the new `[Nexus recovery: interrupted turn]` user
  notice. Earlier messages are never rewritten.
- `session.status` `/` idle with `reason` and `turn_id`, `question.replied`
  cancellations and `permission.replied` cancellations.
- `turn.summary` for each turn it closed (below).

**Partial output.** Deltas, `part_done` items and `wire_event` records of an
interrupted stream remain durable diagnostic history. They are not inserted as
an assistant message: a cut-off response cannot be replayed without presenting
partial text, arguments or reasoning as a complete answer, and recovery never
completes or re-executes a tool call. Completed parts are restored only when the
provider's `Done` was durable. An interrupted request's `turn_request` row is
marked `interrupted`, which is distinct from a `completed` response.

## Pending-input activity

Durable `input.added`, `input.updated` and `input.removed` events describe
pending composer input; `input.held` updates queue hold state. These are activity
records, not model context. `input.delivered` links an input to `message_id` and
`turn_id` when it becomes a user message. Stored message JSON adds the optional
`delivery` field (`steer` or `queued`), which clients use for timeline labels.
Steers delivered together share one `message_id`: their text is one user message
separated by newlines.
The provider receives the user message's parts in their stored order.
Reconnecting clients rebuild pending activity from `/api/snapshot` or the
session input endpoint, independently of diagnostic event retention.
