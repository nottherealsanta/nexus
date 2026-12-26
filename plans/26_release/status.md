# 0.26 Rust Core: status

What is done and proven, and what is not. Updated as each phase lands.

## Now (2026-12-26, 07:45): not usable yet

No turn has run on the Rust Core. Two things block it: `nx-runtime` does not compile, and most server routes are missing.

| Crate | State | Tests now |
| --- | --- | --- |
| nx-base, nx-types | Done | 11 + 5 pass |
| nx-config | Done; 880 permission decisions and 340 config edits equal Python | 8 pass |
| nx-store | Ported; Python and Rust read each other's databases. More tests and a large-database check open | 29 pass |
| nx-llm | Ported; not reviewed | 7 pass, too few |
| nx-tools | Ported; tool definitions and 520 edit cases equal Python. More tests open | 15 pass |
| nx-files | Ported | 48 pass, 3 fail |
| nx-mcp | Ported; protocol negotiation and OAuth checks unfinished | 6 pass, 1 fails |
| nx-lsp, nx-workers | Ported; not reviewed | 8 + 5 pass |
| nx-browser | Ported | 60 pass, 3 fail |
| nx-recorder | Ported; no scheduling comparison with Python | 74 pass |
| nx-voice | Ported; not reviewed | 53 pass |
| nx-manager | Partly: no call worker loop, no live-voice glue, no web tools | 12 pass |
| nx-services | Ported; not reviewed | Hangs |
| nx-runtime | **223 compile errors; about 60% of the Python code is missing** | None |
| nx-server | 18 of 282 routes; the rest are listed in `routes::PENDING` | 16 pass |
| nexus (CLI) | In progress | Not run |

The parity harness covers 209 of 284 routes and passes on the Python Core. It has not run against Rust.

## Update (2026-12-26, 13:10): turns run in the runtime, not yet over HTTP

This replaces the `nx-runtime` and `nx-server` rows above.

- `nx-runtime` compiles and its 16 tests pass. Nine scripted turns (text, tool, allowed, denied, interrupted, retry,
  failed, steer, queue) match the Python Runtime. Missing: sub agents, MCP, skills, browser and context in a session, titles,
  `/btw`, handoff, `CoreApi`.
- `nx-server` serves 138 of 282 routes. `nexus serve` is not wired, so no client has run a turn on the Rust Core.
- `nx-manager` and `nx-voice` did not compile when work stopped; both were mid-edit.
- In progress, one builder each: `nx-manager`; `nx-voice`; `nx-runtime` (sub agents, MCP, skills, browser); `nx-runtime`
  (`CoreApi`, titles, `/btw`, handoff); `nx-server` with `nexus serve` and the first parity run.
- Next: the rest of `nx-tools` (its uncommitted kernel tests), the remaining routes, then phase 4.

## Update (2026-12-26, 14:00): turns run over HTTP

- `nexus serve` runs on Rust (`caec43b7`). The parity harness drove real turns through it; no scenario passes yet. In the nine
  scenarios compared in full, provider request bodies are byte-identical to Python's.
- Remaining differences: attention, automations and scheduled sends are not connected; the built-in agents' path is not
  canonical; `check_*` table text; HTTP header order and spacing; version string; 93 of 282 routes are missing.
- Decided: Rust stays 0.26.0 and the harness masks the version; headers are compared sorted, without `connection` and `host`.
- Build folders are 24 GB (limit 15), 74 GB free. To be pruned when a lane is idle.

## Update (2026-12-26, 14:20)

- `nx-voice`: ported, 157 tests pass. Not verified: real models, microphone, WebRTC with a real provider. Peers use host
  candidates only (no STUN or TURN). Ledger rows are still to be written.
- `nx-manager`: ported, 72 tests pass. Not accepted until the red-team, authority and consent cases are ported.
- `nx-runtime`: `CoreApi`, titles, `/btw`, handoff, recovery and shutdown order match Python.
- Found in review: a dropped connection could end a mutation halfway (a handoff stayed marked as running). To be fixed once,
  in the server's dispatch, with a real-socket test.
- In progress: sub agents, MCP, skills and browser in a session; services and session routes; Manager safety tests;
  the Manager connected to runtime, server and voice.

## Update (2026-12-26, 14:45): 28 of 34 parity scenarios pass

| Fails | Cause |
| --- | --- |
| `crash_in_tool` | After a crash during a tool the port is still in use, so the Core cannot restart; being found |
| `misc` | One extra `config.changed` event |
| `catalog_listing` | `type` missing on rows; costs 1.0 instead of 1 |
| `recorder` | Error text for a missing checksum header |
| `manager` | `turn_end` comes before the speech events |
| `info` | LSP routes missing |

- 30 of 282 routes are missing: browser 26, LSP 3, the Manager audio WebSocket.
- Correction to 14:20: the server's dispatch already ran every mutation in its own task (`ead2c261`), so a dropped connection did
  not end a handoff. Real-socket tests now prove it (`2095124c`).
- In progress: the four failures above that are not `manager` or `info`; Manager integration; browser and LSP routes; external
  workers; Manager safety tests.

## Update (2026-12-26, 15:15): 33 of 34 parity scenarios pass

- 33 of 34 pass, five full runs in a row; `info` waits for the LSP routes. `cargo test --workspace`: 951 passed, 0 failed. This
  replaces the table of 14:45.
- Fixed: the listening socket was inherited by a tool's process, so the Core could not restart after a crash; two deadlocks in
  the kernel registry; an external worker started before its state was stored; a settings write was announced twice.
- External workers run as sub agents, compared with Python through a fake ACP agent (no real CLI). No built-in tool of a
  session is unbound.
- Harness: the order in which MCP servers close at shutdown is no longer compared; Python closes them at once.
- 14:46: all builders stopped, provider `opendesign` has no credit (HTTP 402).

**Left, in this order**

1. 26 browser routes, 3 LSP routes, the extension's core URL, reconcile after a settings change (design notes are in the
   builder's handoff). Then `surfaces_parity`: browser, context and LSP compared with Python.
2. Live voice for the Manager: adapters from `nx-voice`, `WS /api/manager/live/audio`, the warm pool.
3. Manager: `test_manager_voice_context`, the rest of `test_manager_turn`, three small differences in `src`; then its safety
   review.
4. `nexus web`, `nexus bench`.
5. A large real-sized database copy, speed against Python, the TUI and Rune against the Rust Core.
6. Porting ledger rows, docs, launcher, installer, release workflows, removal of the ported Python.

## Update (2026-12-26, 16:00): all 34 parity scenarios pass

- Browser routes (26) and the extension's WebSocket, LSP routes (3), LSP reconcile after a settings change, and skill install
  for a session are in (`3faa7160`). Tested without a real browser or language server: token, origin and loopback refusals,
  shared control only for owned tabs, session images, the switch that writes only its own setting.
- One route is left: `WS /api/manager/live/audio`.
- Fixed: a finished handoff could briefly read as running (Python never yields there; Rust has other threads).
- The orchestrator now does the remaining work alone, in the order of the list above.

## Update (2026-12-26, 17:00): every route, live voice, a real database

- Every one of the 282 routes and both WebSockets is served. All 34 parity scenarios pass.
- The Manager is accepted. Its 14 red-team, 26 authority and 4 consent cases, and the store, browser, action, pull and card
  suites, pass without a change to the ported code: no gap would have let it act without the user.
- Live voice is connected for duplex, GPT-Live and cascade, tested end to end with fake services. Found on the way: words for
  GPT-Live went out in any order; the sidecar's turn detection was a rewrite that judged 26 of 120 recordings differently
  (it is Python's own code again); cascade took turns before its models had loaded and ignored its 800 ms pause limit.
- `nexus web` and `nexus perf` work. `nexus bench` is replaced by `parity/bench.py`, which drives any Core over HTTP.

**On a copy of the user's 2.4 GB database** (`parity/bench.py`, 60 sessions, release build): 603 of 610 answers equal Python's; the
others are times and log positions each Core writes at startup.

| | Python | Rust |
| --- | --- | --- |
| Ready | 2.45 s | 2.09 s |
| 8 clients browsing | 248 requests/s | 490 to 511 requests/s |
| Open a session, median, one client / 8 clients | 13.7 / 32.0 ms | 11.4 / 9.3 ms |
| Memory at start / after large answers | 206 / 686 MiB | 131 / 925 MiB |
| List of archived sessions (18.7 MB) | 136 ms | 181 ms |

One request at a time costs about the same, because most of it is SQLite. Follow-up: building one very large answer takes more
time and memory than in Python.

- Binary 55 MB; a release build takes 1.6 minutes. The debug folder is 27 GB and needs pruning.

## Log

- 2026-12-26 00:00 to 00:55: phase 0 landed; the leaf crates started.
- 00:55: the provider's rate limit stopped several builders. `nx-mcp` was left half-edited, so nothing above it could
  compile, and `nx-runtime` was written without a compiler. All work stopped at 03:23.
- 07:25: resumed; `nx-mcp` repaired; every crate but `nx-runtime` compiles.
- 08:22: the rate limit stopped all builders again, with about 12,000 lines uncommitted.
- 13:00: resumed; the runtime work was tested and committed; five builders started.

## Rules learned

- At most five builders at once, and they do not start helpers, because of the rate limit.
- A crate that others depend on is never left uncommitted in a state that does not compile.

## Build budget

`nexus-core/target` is 17 GB, over the 15 GB limit; 82 GB free. `lane-c` is removed once its builders have moved.
