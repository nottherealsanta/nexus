# Core loop and store-lock stalls

Status 2026-12-12: in progress; step 1 landed on branch `core-loop-stalls` (loop lock-wait detector; per-step steering enumeration moved to a reader, table row 2 done).

Status 2026-12-10: in progress. A live stall investigation found retention's wire expiry holding the store lock while loop-side SQLite callers waited. A deferred index on `event_body_child(child)` reduces foreign-key work during body deletion; expiry remains bounded to ten events per call. Terminal collection reads run on a WAL reader, and the scheduled auto-archive sweep uses a reader for candidate selection and the writer for its rechecked transition. A prompt publishes its user message before waiting on image-capability lookup. These changes do not remove all loop-side lock waits.

Status 2026-12-12 (step 2): loop-side read-only input queries moved off the writer lock (see the row below). `Inputs.list` now computes `held` once per call instead of per row.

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
