# Core loop hygiene — 2026-11-28

Scope: plan 50 phase 1, following the wire-request compression/checkpointer work already in the working tree.

## Live evidence before this change

Read-only `uv run nexus perf --json` showed 11 recent stalls, six with stack samples:

- `/context` built provider request bodies on the loop; one image preparation stalled it for 1,720 ms.
- Turn event publishing compressed payloads under the bus lock (130–156 ms).
- `note_wire` waited for the store lock (170 ms).

## Changes

- Turn event bookkeeping uses the writer facade and asynchronous durable publishing. Each event is shielded as a
  unit; interrupt cleanup waits for it, including repeated cancellation while closing a question/provider stream.
- Selected steers are reserved before yielding to delivery; pending reservations are released during cleanup.
- Live deltas with no checkpoint due remain inline; no task is scheduled per token on that path.
- Payload preparation and compression normally happen before the bus lock. Components removed between preparation
  and commit can still require fallback compression under the lock.
- Session context bodies build on reader threads; legacy snapshot reconstruction is separated from body building.
  Draft bodies and estimates build on worker threads.
- Asynchronous child creation probes connected providers off-loop. External worker process-start records are written
  off-loop with cancellation-safe completion before process cleanup.

## Validation

- `uv run ruff check nexus tests`: passed.
- Final whole-Core run: `uv run pytest -q -p no:cacheprovider` — 2,390 passed, 21 skipped, four upstream MCP
  deprecation warnings, exit 0. The final storage-thread test file (including tests added during that run)
  was also checked separately: 19 passed. `git diff --check`: passed.
- Final focused regression pass: 216 passed (`test_store_threads`, `test_children`, `test_fork`,
  `test_inputs_integration`, `test_ask`, `test_interrupt_prompt`, `test_zmx_workers`, `test_zmx_runtime`).
  Covers worker-thread identities, slow compression without blocking live publishers, legacy context reconstruction,
  interruption during message saving, provider probing, and reserved steer delivery.
- An initial whole-Core run found a question-interrupt regression (2,384 passed, one failed, 21 skipped).
  Fixed: repeated cancellation interrupted provider-stream closure before dangling tool results were saved.
- A subsequent whole-Core run passed 2,388 tests with one ACP recovery-record test failure and 21 skips.
  The test assumed the fixture's process marker meant Nexus had already persisted the CLI session identity.
  Threaded record writes made that race visible; it now waits for the actual recovery record's session id before
  asserting its contents. Focused `test_zmx_runtime` and interrupt/storage checks pass.
- `uv run nexus bench run --scale small --seconds 6 --no-maintenance --json`: passed, scratch synthetic fixture,
  51 sessions, 216 turns, 1,500 files. During streaming load: loop lag p95 0.5 ms, p99 10.7 ms, maximum 38.4 ms;
  zero samples above 50 ms and no watchdog stalls. `/api/bash` p95 0.4 ms; `/api/kernel` p95 0.1 ms.
  Full context cold request still took 727.5 ms (off-loop); no claim that body generation itself is instantaneous.

## Initial live check after user restart

The user restarted Core on 11-28. Read-only `uv run nexus perf --json` reported the new Core PID 44314:
115 watchdog ticks, maximum loop lateness 46.5 ms, no stalls above 100 ms, and no slow requests above 250 ms.
Context: three requests, mean 45.2 ms / maximum 63.5 ms. Session open: two requests, maximum 44.9 ms;
the new TUI recorded opening 200 messages in 48.1 ms. This is a short initial sample, not the week-long gate.
Historical TUI entries before Core's `since` timestamp were excluded from this assessment.

## Remaining

This is not all of item 1. Turn startup/finalization, session mutations, Manager, approval/input control paths,
terminal/usage services, and some store lookups remain synchronous. The global R2 enforcement cannot be enabled
until these migrate. No watchdog exemptions were removed without fixing their causes. Large-fixture and week-long
live acceptance gates remain unverified; the user's restart and initial live check are recorded above.
