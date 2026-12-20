# Response speed metrics

Core measures output tokens per second for every standard provider model request, persists it per request, and exposes it
in summaries and live while streaming. External workers (`claude-code`, `agy`) and the Claude Agent SDK adapter are out of
scope and record `null`.

## Decisions

- Metric: `output_tps = usage.output_tokens / window seconds` for the attempt that succeeded. `output_tokens` already
  includes reasoning tokens once (Responses/Chat details are subsets; Anthropic `output_tokens` includes thinking). The
  first delta is any `TextDelta`, `ReasoningDelta`, `ToolCallStarted` or `ToolArgsDelta`; a retry resets the window.
  Missing usage output tokens or a window under 0.05 s gives `null`.
- Window: first generated delta → `Done`, except it falls back to the request window (`wire_started` when set for the
  succeeding attempt, else attempt/request start → `Done`) when (a) there is no first-output time, (b) usage reports
  `reasoning_tokens > 0` and streamed reasoning delta chars / 4 < 0.5 × `reasoning_tokens` (hidden/summarized
  reasoning), or (c) the first-output window implies > 3000 tok/s. `first_output_at` is still the actual first delta.
- Persist `first_output_at` (wall-clock timestamp of the first generated delta) and `output_tps` (nullable REAL) on
  `turn_request`; both appear in request summaries / `turn.summary` alongside the existing request fields.
- Live event: `request_speed` with data `{request_id, tokens_per_sec, estimated}`. While streaming, an estimate
  (accumulated delta characters / 4 over the window since the first delta) is emitted at most once per second with
  `estimated: true`. On `Done`, one final event carries the exact value with `estimated: false` (nullable), also durable
  through the request summary. The event is live-only (`id: null`).
- Measured once in the central runtime stream path, not per adapter.

## Steps

- [x] Core: schema columns, migration, runtime measurement, persisted summary fields, live ephemeral event, codec shape,
      docs (`docs/stream-events.md`, `docs/llm-providers.md`, `docs/api.md`) and tests.
- [ ] TUI: show live response speed during streaming and per-request `output_tps` in request summaries (paired with Rune).
- [ ] Rune: same client surface as TUI (paired in one change).
- [ ] Verify paired client screenshots and manifest checks.

## Not verified

- No live provider call was made; Core is covered by scripted unit/runtime tests.
