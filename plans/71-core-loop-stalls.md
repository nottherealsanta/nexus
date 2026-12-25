# Core loop and store-lock stalls

Status 2026-12-12: **in progress.** Steps 1 and 2 are merged to `main` (`3668f3cb`, `f4edbd5a`): the loop lock-wait detector below is live, and per-step steering and the read-only input queries no longer wait for the writer. **Next: the ranked fixes in "Live check 2026-12-12" below, starting with `turn_summary`.** For later checks follow "Checking in a new session".

## Round of 2026-12-25 (branch `25/core-stalls`)

That round made a handoff's new session visible before its summary was saved; fixed in `6f66a1cf` (handoff creates the session
and its first messages without yielding). Open, for after 0.25: a prompt sent while `session.handoff` is being published can log
a false "the new session did not start", and with sub agents (a contended `report_lock`) the new session can still show empty
for a moment.

Retention was the writer behind the worst waits. Longest lock hold per maintenance call on the 1.1 GB bench fixture
(cold copy, four passes), before to after: image migration 1428 to 5 ms, turn-link backfill 499 to 6 ms, tool-output
dedupe 250 to 9 ms, protected-session scan 133 ms to off the lock, wire-expiry scheduling 116 to 2 ms, reclaim 63 to
30 ms. `compact_session` held it for seconds on a cold cache while looking for unannounced messages (fixed: that look is
now off the lock; 200 calls p95 about 5 ms, max 9 ms). `create_session_ready`, async runtime publishes and
file-watch events now commit on the writer thread. Bench loop-stall totals were not comparable (load average 12 to 32,
and the in-process client decodes 16 MB responses on the measured loop).

Still on the loop: synchronous publishes in `_begin_turn`, `prompt`, `_publish_message`, state-event publishes,
`code` kernel publish callbacks and most `server.py` routes; `session_json` reads that are not read methods;
`update_session`, terminal saves, `begin_external_mutation`; gzip (already level 1); the startup source fingerprint.
So "the loop never waits for the writer lock" does not yet hold.

## Ordered async publish (not started; not for this release)

The remaining loop waits are synchronous durable publishes, mainly in turn start and turn end.

**Where order matters** (a later event replaces or depends on an earlier one for the same session):
`session.status` and `session.updated` (latest wins; busy after idle must not reverse); `input.added`, `input.updated`,
`input.removed`, `input.held`, `input.delivered`; `permission.asked`/`replied` and `question.asked`/`replied`
(a reply must follow its ask; `_record_lifecycle` upserts either way, clients do not); `message.added` (also
`link_message_event`, and message order is the model's context); `turn.summary` before the idle status;
`bash.started` before `bash.finished`; `session.created` before anything else of that session.

**Why the two attempts were reverted.** Turning `publish` into `await apublish` queues the commit on the writer
thread, while every synchronous `publish` still commits at once. With the writer busy, a later synchronous event
commits first and gets the lower id (idle after busy). It also splits check-then-publish: state read before the
await can be stale when committed; `_run`'s end then published idle and yielded before `set_turn_recovery`, so
a finished turn looked idle with recovery `pending`; a cancel during the await skips the code after it (an
approval registered before the `try` would leak). Server routes were also put back because tests replace
`bus.publish` to observe them; that is a test seam, not an ordering problem.

**Design sketch.** One publish queue owned by the bus. `enqueue(event) -> future` is synchronous and
non-blocking, assigns the order on the loop and submits the commit to the single writer thread (FIFO, so id order
is call order). Every loop-side durable publish goes through it, so nothing can overtake. The payload is built at
enqueue time (a snapshot of state then). Callers that need durability before acting `await` the future, shielded;
delivery stays on the loop in id order (`_pending`). `persist`, `publish_threadsafe` and store writes that
must be atomic with an event (turn start with its mutation key, input claim) join the same queue as one job.
A failed commit must stop later events of that session from being committed as if it had succeeded. Reads that
expect their own write (`log_head` in `open`, `has_event`, pending approvals) need a flush barrier.

**Order of steps.**
1. Tests first: per-session id order and state-after-await under a held writer lock.
2. Add the queue inside `Bus`; `publish` keeps committing inline but refuses to overtake queued jobs.
3. Move whole paths at once, never single events: turn end, then turn start and `prompt`, then inputs, then
   permission and question, then server routes and callbacks (`code` kernel, MCP, logins).
4. Remove inline commit when no loop caller is left; keep it for startup recovery only.

## Live check 2026-12-12 (pid 76379, 23 minutes of normal use, `main` at `bf9b9d6c`)

`/api/debug/perf`: 11 loop stalls (late ≥100 ms: 11, ≥250 ms: 3, ≥1 s: 1; max 1149 ms). Only **one** was a writer-lock wait; the rest were slow work running *on* the loop with the lock already held, which the lock-wait detector does not see. Read the perf `stalls[].stacks`, not only the `event loop waited` lines.

| Rank | Stalls | Site (sampled stack) | Cause | Fix |
| --- | --- | --- | --- | --- |
| 1 | 5 (135–659 ms) | `runtime.py:4588 publish_turn_summary` → `Store.turn_summary` → `_summaries` (`store.py:3654`), at every turn end | The SQL itself (`storeio.py:137` is the execute, lock held). `turn_attempt` has **no index on `turn_id`**: `explain query plan` shows `SCAN turn_attempt` (97k rows in a 1.4 GB database) for `where turn_id in (…)`. `_summaries` also serves `turn_summaries`, `turns_for_messages` and `open_bundle`. | Add `create index if not exists turn_attempt_turn on turn_attempt(turn_id)` (schema + migration), and run `publish_turn_summary`'s read on a reader thread instead of the loop. |
| 2 | 1 (190 ms) | `runtime.py:3160 _refresh_call` → `_agent` → `llmhub/hub.py:49 provider_for` → `providers.py:125 copilot_uses_responses` | `json.loads` of the whole models.dev catalog cache file on each call, on the loop | Cache the parsed Copilot model map (invalidate on the cache file's mtime). |
| 3 | 1 (302 ms) | `runtime.py:1575 create_session` → `store.py:1313` → `_index_title` (`store.py:2248`) | Title search-index write on the loop | Measure; move to the writer or defer the index write. |
| 4 | 1 (226 ms) + the one lock-wait warning (297 ms, holder `store-writer_0`) | `bash_jobs.py:292 _run` → `runtime.py:3140 _job_finished` → `bus.py:105 publish` → `_store_event` | Synchronous durable publish waits while the writer thread commits | The `bus.publish` row of the table: use `apublish` from `_job_finished`. |
| 5 | 1 (220 ms) | `server.py:606 watch_config` → `project_paths` → `Store.projects` | A read on the loop, slow | Run on a reader (`await runtime.read`). |
| — | 3 (108–1149 ms, incl. the 1149 ms one) | no stack captured | Unknown | Watch for a recurrence with a stack. |

The slow requests in the same window were `POST voice_transcribe` (waiting on speech-to-text, low loop CPU) and 3 × `GET project_worktrees`; neither is a loop stall.

Earlier (2026-12-10): a live stall investigation found retention's wire expiry holding the store lock while loop-side SQLite callers waited. A deferred index on `event_body_child(child)` reduces foreign-key work during body deletion; expiry remains bounded to ten events per call. Terminal collection reads run on a WAL reader, and the scheduled auto-archive sweep uses a reader for candidate selection and the writer for its rechecked transition. A prompt publishes its user message before waiting on image-capability lookup.

## Checking in a new session

Run after a few hours of normal, busy use (several sessions, sub agents, long shell output) since the last Core restart. Nothing here needs the earlier conversation.

1. Confirm the Core runs current code: `nexus daemon status` (pid, log path); `git log --oneline -1` on `main` should include `f4edbd5a` or later. Restarting resets the evidence below.
2. Lock waits: `grep "event loop waited" ~/.nexus/logs/daemon.log`. Each line is `event loop waited N ms …; caller: a <- b <- c; holder: thread (id)`. Group by `caller` (count, total and max ms) and by `holder`. Lines from before the current pid's start are from older code; ignore them.
3. Loop health: `curl -s http://127.0.0.1:4747/api/debug/perf` → `stalls` (count and the requests in flight), `loop.max_late_ms`, `loop.late` buckets, and `slow` grouped by route with `cpu_ms` (high route time with low loop CPU is waiting elsewhere, not a loop stall).
4. Map each frequent `caller` to a row in the table below and fix the heaviest first, one row per bounded change with a contention test like `tests/test_loop_lock_stalls.py`. A holder named `store-writer_N` is a writer-thread job (bus commits, retention expiry, archive); `store-checkpoint` is the WAL checkpoint thread; any other name is an off-loop caller to find.
5. If there are still no warnings after busy use: either run a synthetic load (a scratch `$NEXUS10_HOME` Core with mock-provider sessions, sub agents, bash output, steering and a forced retention pass, then steps 2–3), or take the next row by frequency: turn start (row 1) and turn finalization (row 4), which run on every prompt.
6. Record what was found and decided here, with dates.

## Remaining lock audit

`nexus-core/nexus/storeio.py:92-129` serializes every direct connection operation and transaction with the Python writer lock. `nexus-core/nexus/store.py:3684-3707` wraps Store methods: known read methods can use a WAL side reader if contended, but direct `.db` operations and all mutation methods can wait. The following are confirmed call-site families, not a proof of a complete inventory; audit callers of `Store`, `Inputs`, `LockedConnection` and durable `Bus.publish` as work proceeds.

| Site | Frequency and work | Follow-up |
| --- | --- | --- |
| `nexus-core/nexus/runtime.py:3885-3897`, `server.py:2462` | Every sent prompt: start turn, status event | Move acceptance and durable publishing to the writer without changing idempotency, event order or input reservation. |
| `nexus-core/nexus/runtime.py:3364`, `inputs.py:66-75` | Every agent step: enumerate steering via direct connection | **Done 2026-12-12:** `runtime.py` steering callable now uses the read method `Store.pending_steers` (side reader when the writer holds the lock). The claim (`claim_many`, next row) still runs under the writer and re-checks pending, so a stale read is a harmless miss. |
| `nexus-core/nexus/runtime.py:4315`, `inputs.py:137-152` | Each delivered steer: claim input | Move the claim to the writer while preventing edits/removals from racing it. |
| `nexus-core/nexus/runtime.py:4326-4497` | Every turn completion; interruption/error and input cleanup | Move ordered turn finalization and publishes off loop; retain cancellation shielding and recovery ordering. |
| `nexus-core/nexus/bus.py:101-105,127-134` and synchronous `bus.publish` callers in `runtime.py` and `server.py` | Durable events on user actions, approvals, tools and background notifications | Replace loop-side durable publishers with `apublish` or a safe ordered async boundary. The bus lock can also be held by an asynchronous writer commit. |
| `runtime.py` `inputs.list` reads: bash_output steering flag, `release_input`, post-turn queue pick | Per bash_output call, per release, per turn end | **Done 2026-12-12:** `Inputs.has_pending` (existence query), `Inputs.list_read` and `Inputs.queued` use the read methods `Store.has_pending_input`, `pending_inputs`, `queued_inputs` (side reader when the writer holds the lock). Why the post-turn queue pick is safe on a reader: every `pending_input` insert and `input_hold` change (`prompt` -> `Inputs.add`/`hold`, server input routes, manager tools) runs synchronously on the loop thread, committed before the loop continues, with no await between `prompt`'s `busy` check and the add; the writer thread only runs bus/retention/archive jobs that never insert inputs. A side reader on the loop therefore sees every loop-side commit. Revisit if an input write ever moves off the loop. Kept on the writer (`Inputs.list`): the `interrupt`-failure check before publishing `input.held`, the terminal steer-demotion loop and `input.held` re-checks (each followed by a write in the same step), startup/archive/delete/busy checks (other rows). |
| `nexus-core/nexus/inputs.py:50-58,77-152`, `server.py:2483-2512` | Queue, edit, remove and hold inputs | Move direct reads to WAL and writes/publishes to writer; preserve mutation atomicity. |
| `nexus-core/nexus/terminals.py:174-176,270,301,321,359,454-458,490-513`, `terminal_api.py:177-237` | Terminal lifecycle, metadata, rename/control/input; output/lifecycle callbacks | Keep terminal state on loop while persisting without synchronously waiting; move resource lookups to readers. Collection was moved in commit 89246a44. |
| `nexus-core/nexus/runtime.py:2303-2361`, `server.py:2426-2430` | Explicit archive/unarchive requests | Migrate to a race-safe async transition; scheduled archive uses its own async path. |
| `nexus-core/nexus/runtime.py:2250-2285,635-671` | Session/project deletion and associated input reads | Move DB work and event commits to writer; preserve closing reservations and cleanup ordering. |
| `nexus-core/nexus/runtime.py:2622,2649,3047,3749` | Direct SQL in context/cache and turn-related helpers | Determine which callers execute on the loop; reader-thread callers do not wait for the writer lock. |
| `nexus-core/nexus/runtime.py:438-455` | Startup reconciliation | Move or explicitly document startup-only lock and I/O work. |
| `nexus-core/nexus/manager/service.py:837`, `nexus-core/nexus/recovery.py:173,492` | Manager/recovery direct reads | Audit async call paths and move SQLite off loop. |

## Loop lock-wait detector

`storeio.acquire` (used by `LockedConnection` and the Store method wrappers) logs one warning on logger `nexus.storeio` when the event loop thread waits `LOOP_LOCK_WAIT_WARN` (50 ms) or more for the writer lock: `event loop waited N ms for the store writer lock; caller: a <- b <- c; holder: thread (id)`. `caller` is the innermost three frames outside `store.py`/`storeio.py`, which identifies the remaining table rows in a live log (`grep "event loop waited"`); `holder` names the thread that owned the lock. Uncontended and off-loop acquisitions are unchanged. Tests: `tests/test_loop_lock_stalls.py`.

## Measurement follow-ups

The 15-second `GET context`/mock-turn outlier did not recur in six serial small 15-second trials (three each on origin/main and this branch), so its wait is not identified. `Runtime.context_usage` awaits both reader-pool jobs and `window_for`, and the latter can await the shared `catalog.load` network download (30-second HTTP timeout). `context_usage` now logs stages taking at least one second (reader waits, catalog, breakdown and budget); capture those timings and executor queue/worker stacks on the next outlier. Do not infer thread-pool saturation or catalog delay from route time alone. Slow mock turns occurred on both revisions; investigate their variable rate separately with per-turn stages and a larger sample.
