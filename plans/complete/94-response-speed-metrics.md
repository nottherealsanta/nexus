# Response speed metrics

Status 2027-01-02: **complete**. The client steps had landed on 2026-12-20 without being ticked here.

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
- [x] TUI: live speed beside Working, and `Speed: N tok/s` in Turn details, weighted over the turn's requests (2026-12-20,
      `2965e76`, `c47e9be`).
- [x] Rune: the same (2026-12-20, `231f3d7`).
- [x] Manifest and theme checks, and the clients' focused tests, pass (2027-01-02).

## Not verified

- Paired screenshots. The scripted Core used for them is the Python one, which does not send `request_speed`. Checked
  instead on the real Rust Core (2027-01-02): live events arrive while streaming, and 9,311 of 9,409 requests completed in
  24 hours have an `output_tps`.
