# 0.26 Rust Core: status

**2026-12-26, evening: complete on the branch and ready to try. Not merged.** It has not talked to a real provider yet.

## What is proven

| Check | Result |
| --- | --- |
| Rust tests | 973 pass, in a fresh worktree too (two had passed only in the folder they were written in) |
| Parity scenarios, compared byte for byte with the Python Core | 37 of 37, provider requests included; the browser, context and LSP inside a session since 2026-12-26 |
| Routes | All 282 and both WebSockets |
| The built clients (`nexus check-apps`) | 49 of 49: Rune web 30, Rune phone layout 13 (in Chrome), TUI 6 |
| A copy of the user's 2.4 GB database | Opens; 603 of 610 answers equal, the others are times and log positions each Core writes at startup |
| Real language servers | `ty`, rust-analyzer, Pyright, TypeScript and clangd: every lookup equal to Python, also after an edit, a killed server and shutdown |
| Manager safety | All 14 red-team, 26 authority and 4 consent cases, without a change to the ported code |
| Going back and forth | Four switches between the two Cores on one home: each reads what the other wrote, all answers equal, the database intact |
| Installer | Its test passes; a real install took over from a running Python daemon on the same home |
| Linux | Type-checks and lints for x86-64; **never run** |

## Speed, on that database (`parity/bench.py`, 60 sessions, release build)

| | Python | Rust |
| --- | --- | --- |
| Ready | 2.45 s | 2.09 s |
| 8 clients browsing | 248 requests/s | 490 to 511 requests/s |
| Open a session, median: 1 client / 8 clients | 13.7 / 32.0 ms | 11.4 / 9.3 ms |
| Memory: at start / after large answers | 206 / 686 MiB | 131 / 925 MiB |
| List of archived sessions (18.7 MB) | 136 ms | 181 ms |

One request at a time costs about the same: most of it is SQLite. The gain is under load.

Large answers were improved after that table. On a synthetic database (930 MB, 4,824 sessions, `nexus.bench.fixture`):

| | Python | Rust before | Rust now |
| --- | --- | --- | --- |
| List of all sessions (16.4 MB), median | 136 ms | 250 ms | 101 ms |
| Memory after the large answers | 1,693 MiB | 2,210 MiB | 1,013 MiB |
| Memory under load | 2,288 MiB | 3,350 MiB | 1,492 MiB |
| 8 clients browsing | 16 requests/s | 31 requests/s | 41 requests/s |

Then memory again (`26/memory`), measured as macOS's physical footprint, which leaves out pages already given back:

| Moment | Python | Rust before | Rust now |
| --- | --- | --- | --- |
| After listing 4,824 sessions ten times | 1,164 MiB | 464 MiB | 170 to 310 MiB |
| Peak: `/context` of a 147 MB session (mock provider) | 1,893 MiB | 1,202 MiB | 927 MiB |
| Peak: all messages of that session | 1,563 MiB | 741 MiB | 621 MiB |
| Settled, 8 s after all of it | 1,422 MiB | 316 MiB | 209 MiB |

Lists share equal snapshot parts between sessions, large answers are freed while they are written, and a request is
measured without building it. `MIMALLOC_PURGE_DELAY=0` lowers the peaks further (711 and 403 MiB) but costs lists 10%.

Lists keep snapshots without the prompts and tool definitions they never read, and the binary uses `mimalloc`: macOS's
allocator held 1.2 GB with 150 MB in use.

## How to try it

```sh
cd ~/repos/wt/26-rust-core
scripts/nexus restart                       # builds the Core (about 2 minutes the first time), then takes over the daemon
scripts/nexus status                        # and use the TUI or Rune as always
NEXUS_CORE=python scripts/nexus restart     # back to the Python Core: same home, same database
```

`nexus voice init` was run for the Python Core. The launcher installs the same runtime into the sidecar when it syncs.

## Not verified

- Any real provider: sign-in, token refresh, streaming, rate limits, usage pages.
- Real voice: models, microphone, GPT-Live, the cascade server. A network that blocks direct WebRTC connections.
- A real browser (Nexus's own engine, and through the extension; the parity scenario replaces browser-use); a real external worker (Antigravity, Claude Code).
- The phone layout in WebKit; a real iPhone; Linux at run time; the release workflow.
- A long run: days of uptime, database maintenance over time.

## Left

1. The user's trial, then merge and release.
2. Remove the Python Core (plan step 7).

## What the port taught

- Tokio tasks started one after another do not run in that order; asyncio's do. It cost GPT-Live its sentence order.
- What Python does between two `await`s nobody sees halfway. In Rust another thread can: a finished handoff read as running.
- A part "kept in Python" must be the original code. A compact rewrite of turn detection judged 26 of 120 recordings differently.
- Scenarios compare what is asked for. That nothing started the disk monitor showed only in a comparison of the startup lists.
- Python's `sum` of floats corrects rounding errors; Rust's does not. A session cost read 0.018227999999999998 (`compat::py_sum`).
- "All tests pass" held only in the folder they were written in: one fixture held its path, another was ignored by git.
- A flaky test was a real bug about as often as not. Each was followed to its cause.
- A build folder grows by gigabytes an hour (36 GB at one point); a clean build with all tests takes 6.5 GB and about two minutes.
