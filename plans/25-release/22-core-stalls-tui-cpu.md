# 22 — Core stalls and TUI CPU

**Status:** Done (2026-12-23), merged and pushed (`9247290f`). 22.11 fixed 2026-12-24 (branch `25/w4-core`, not merged). Open follow-ups: the two real-use rows below. **Depends on:** none; 22.4 follows [14](14-tui-remove-manager.md). **Blocks:** 09.

User request (2026-12-23): find out whether Python slows Nexus down, fix what does, remove the wake word and the Manager
from the TUI, and measure the TUI's CPU again.

## What was measured

Source: `~/.nexus/nexus.db`, 14 days to 2026-12-23: 2,999 completed turns, 62,771 steps, 273 hours of turn time.

| Where turn time goes | Share |
| --- | --- |
| Model requests | 61.71% |
| Tools only | 37.77% |
| Neither (mostly Core) | 0.52% |

| Interval | p50 | p90 | p99 |
| --- | --- | --- | --- |
| Turn start → first request | 44 ms | 291 ms | 1,502 ms |
| Request start → wire | 3.4 ms | 17 ms | 726 ms |
| Request end → first tool | 30 ms | 60 ms | 166 ms |
| Last tool end → next request | 29 ms | 48 ms | 183 ms |
| Provider time to first byte | 3,116 ms | 9,956 ms | 40,967 ms |

- **Event loop:** 3 stalls in 67 minutes (`/api/debug/perf`): 3,515 ms and 1,608 ms in `runtime.delete_project` →
  `Store.delete_project`, 169 ms in `manager/topics.py ensure` → `Store.set_topic`.
- **TUI (pid 72449):** about 19% of one core over 78 minutes. In a 5 s `sample`, drawing was 20% of main-thread samples
  and the wake-word detector 7% of its own thread. Removing the wake word alone may therefore not be enough.

- **Longer view (`daemon.log`, last 24 Core runs):** 1,965 stalls, 636 s in total. The 67-minute sample was unusually
  calm. By sampled stack:

| Stall time | Count | Longest | Site |
| --- | --- | --- | --- |
| about 301 s | 715 | 4,186 ms | `llmhub/providers.py copilot_uses_responses`: parsed the 8 MB models.dev file on every call (22.0) |
| 58 s | 442 | 590 ms | no stack sampled |
| 21 s | 6 | 10,126 ms | `runtime._job_finished` → sync `bus.publish` |
| 21 s | 48 | 1,620 ms | `Store.turn_summary` ([71](../71-core-loop-stalls.md), rank 1) |
| 20 s | 60 | 1,682 ms | `Store.set_topic` (22.2) |
| 5 s | 2 | 3,515 ms | `Store.delete_project` (22.1) |

**Decision:** Core stays in Python, as decided 2026-11-17 ([decisions](../decisions.md)). The stalls are SQL on the event
loop, which another language would not fix.

## Ruled out

- **Moving the turn-start history load to a reader thread.** Reading and decoding the largest stored session (5.1 MB,
  198 messages) takes 4.7 ms; the slowest measured (821 messages) 8.6 ms. It does not explain slow turn starts.

## Steps

| # | What | State |
| --- | --- | --- |
| 22.0 | Core: Copilot routing reads the cached catalog. `provider_for` runs for the model and each fallback at every step: 34.6 ms → 0.02 ms per call | Merged 2026-12-23 (`47420bb0`) |
| 22.1 | Core: project and session deletion off the event loop, in bounded writes | Merged 2026-12-23 (`8ff44353`) |
| 22.2 | Core: topic write on the writer thread; `read` loads and splits files in a thread; search index rows looked up by session | Merged 2026-12-23 (`8ff44353`) |
| 22.3 | Record the phases of slow turn starts, and timestamps in `daemon.log`. The 48 past turns of 1 s or more cannot be explained: their events have expired and the log has no times | Merged 2026-12-23 (`8ff44353`) |
| 22.7 | Benchmark and profile a model step on real-size data (`nexus-core/tools/step_bench.py`) | Merged 2026-12-23 (`f2e21fb6`) |
| 22.8 | Core: no history reload per step; turn summary, provider usage, WAL setting and project watch off the store lock | Merged 2026-12-23 (`8ff44353`) |
| 22.9 | Core: cache the parsed config; encode wire payloads with orjson. 4.7 MiB history: 58.2 → 49.5 ms CPU per step | Merged 2026-12-23 (`cf61a6cb`, `dc5da466`) |
| 22.6 | Core: `_job_finished` publishes without blocking the loop | Merged 2026-12-23 (`8ff44353`) |
| 22.10 | Core: store each step's wire request without rewriting links to the whole history (shared groups of 32 messages) | Merged 2026-12-23 (`3e051380`, `19cca8ec`) |
| 22.11 | Core: a second interrupt during the later waits of a turn's cleanup can leave the session busy (exists on main before this work) | Fixed 2026-12-24: cleanup waits absorb further cancels (`tests/test_interrupt_cleanup.py`); not merged |
| 14 | TUI: remove the Manager, calls and wake word ([14](14-tui-remove-manager.md)) | Merged 2026-12-23 (TUI `5c3fc6d`, interface `e2140df`) |
| 22.4 | TUI: stop redrawing when nothing visible changed; cache per-frame work the profile names | Merged 2026-12-23 (TUI `5c3fc6d`) |
| 22.5 | Measure the TUI before 14, after 14 and after 22.4, in the same setup (`nexus-tui/tools/cpu_bench.py`) | Done 2026-12-23 |

### 22.1 Deletion

- One big delete on the writer thread is not a fix: it holds the store lock (synchronous callers on the loop wait) and
  the single writer thread (every other session's events wait).
- Delete the sessions' heavy rows first, in batches, each its own writer job (`store.w`), so other writes run in between.
  The existing cascade then removes the small remainder in one last job.
- `search_index` (FTS5) has no index on `session_id`, so each topic, title and session delete scans all of it. A plain
  `search_index_row` table maps sessions to row ids, kept in the same transaction.
- Batches are bounded by time (about 15 ms), not only by row count: real rows vary too much in size.
- Check pending inputs before the first batch. Sessions being deleted stay in `closing_sessions` throughout, and new
  sessions in a project being deleted are refused, so the extra awaits do not open a race.
- The same path serves `delete_session`, which has the same cascade on the loop.
- A crash part-way leaves the project or session listed; deleting it again finishes the job.

### 22.2 Topic write and `read`

- `Topics.ensure` awaits `store.w.set_topic`.
- `tools/read.py`: directory listing, `read_bytes`, hashing, decoding and splitting run in `asyncio.to_thread`. Output
  is unchanged byte for byte.

### 22.4 TUI redraws

**Measured 2026-12-23 (200x60 terminal, 60 s, median of 3), before → Manager removed:** idle 0.50 → 0.57%; new-session page
1.59 → 1.51%; new-session page while another project's session runs 20.80 → 20.73%; visible session streaming 24.74 →
24.99%. Removing the Manager does not lower these; the benchmark cannot arm the wake word, so its own cost is not in them. In
the third case the TUI draws about 72 frames a second for a session that is not on screen: incoming sync messages cause
the redraws, not the 125 ms tick. The fix is therefore to ignore hidden sessions' stream events when deciding to redraw,
and to cap message-driven redraws at 30 a second.

The scout's earlier findings, from the code: with the wake word armed, the Manager indicator redraws
the whole frame every 33 ms while idle, which 14 removes. What it expected to remain after 14:

1. `App::tick` redraws every 125 ms while any session runs, including ones not visible. Redraw only for a visible
   running mark.
2. `rail_counts` scans every session for every project tile on each draw. Count once per frame.
3. Every sync message invalidates the new-session page's context rows. Key them on their own data.

Runs after 14 because both edit the main loop and `render.rs`. Scope comes from the redraw scout's evidence. Visible
output and animation that shows real activity stay the same.

## Done when

- [x] Deleting a project with a large event history causes no loop stall of 100 ms or more, and another session's durable
  event commits during the deletion (test).
- [x] Topic write and `read` do no SQLite or file work on the loop (tests).
- [x] A slow turn start records which phase held it.
- [x] 14's own checks pass.
- [x] TUI CPU recorded here for all three builds: idle, new-session page, and a session streaming.
- [x] `nexus check` passes (exit 0 in 1,050 s on `9247290f`); merged to `main`; pins bumped.

## Checks on the merged Core work

Full Core suite on the combined branch with every component and the voice extra: 3,447 passed, 4 failed. Three are the
`test_subscription_usage` PTY cases, which fail at random on `main` too. The fourth, `test_nsh_launcher`, tried to download
components in the test worktree and passes once they are there. The later logging commit (`eee30393`) was checked with 159
focused tests, not a second full run. `nexus check` then passed on the merged `main`.

**Going back to an older Core:** it cannot read long requests stored after 22.10. It raises `unknown request manifest node
'chunks'` for those diagnostic payloads instead of returning wrong data; conversations are stored separately and unaffected.

**Final TUI run:** 60 s, median of 3, old and shipped builds interleaved while other sessions were building (load up to 8.7).
Its "before" is lower than the 20.8% and 24.7% measured earlier because the benchmark now turns completion sounds off, so
compare only within a run. Redraws fell from 5,374 to 1,528 a minute with a hidden session running, and from 6,566 to 1,828
while streaming.

## Scoreboard

A step is done only when its "after" is measured in the same setup as its "before". Deletion and index rows are measured
on a private clone of the real database (1,628 sessions and 484,000 events in the largest project), not a small seeded one:
the first version of 22.1 passed on seeded data (longest batch 8 ms) and failed on the clone (1,698 ms).

| Measure | Before | Target | After |
| --- | --- | --- | --- |
| Copilot routing, per call | 34.6 ms | < 1 ms | 0.02 ms (`47420bb0`) |
| Delete the largest project: longest block | 16,593 ms | ≤ 50 ms | p50 17 ms; longest 76 and 83 ms in two runs, up to 757 ms with other jobs loading the disk. Target missed; accepted because it runs off the event loop. The whole delete takes 25–35 s in the background |
| Delete a 2-session project: total | 18 ms | ≤ 30 ms | 24 ms |
| Search index delete for one session (topic, title, session delete), uncached | 706 ms | ≤ 5 ms | 2.1 ms (whole topic write) |
| Benchmark, new session with Copilot routing: request end → tool / tool end → request, median | 44.6 / 47.8 ms | < 5 ms each | 1.9 / 2.9 ms (`47420bb0`) |
| Benchmark, 4.7 MiB history: request end → tool / tool end → request, median | 7.1 / 8.3 ms | ≤ 4 ms each | 1.1 / 1.6 ms (combined) |
| Benchmark, 4.7 MiB history: 84 steps, wall time | 5.7 s | | 3.2 s (combined) |
| Benchmark, new session: worst loop stall | 419 ms | < 100 ms | 29 ms (combined) |
| Store one step's wire request, 360 messages | 33.6 ms | ≤ 10 ms | 7.7 ms |
| WAL written per step, 360 / 800 messages | 3.2 / 4.6 MB | at least 5x less | 0.5 / 0.6 MB |
| Benchmark, 4.7 MiB history: Core CPU per step | 60 ms | ≤ 25 ms | 34.4 ms with 22.1–22.9 (59.5 ms before, same runs); 31.1 ms with 22.10 (32.8 ms before it, same runs). Target not met; the profile puts about 9 ms of it in a frame that includes the mock provider |
| Config read, per call | 1.61 ms | < 0.1 ms | 0.06 ms (`cf61a6cb`) |
| Prepare a 4.8 MiB wire request, before compression | 11.8 ms | < 5 ms | 3.2 ms (`dc5da466`) |
| Real use: Core overhead per step, median (both gaps) | 59 ms | ≤ 15 ms after a Core restart | |
| Loop stalls per hour of real use, ≥ 100 ms and ≥ 1 s | taken from `daemon.log` once it has timestamps | ≥ 1 s: none | |
| TUI CPU, new-session page while another project's session runs | 13.7% | ≤ 3% | 3.3% (range 2.3–3.4); just over the target |
| TUI CPU, visible session streaming | 19.2% | ≤ 12% | 6.7% (range 6.4–9.9) |
| TUI CPU, idle session / idle new-session page | 0.55 / 0.66% | no worse | 0.77 / 0.59%; within the spread of the runs (0.40–0.97%) |
| TUI CPU, real use | about 19% of a core (wake word on) | measure after the update | |
