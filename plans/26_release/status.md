# 0.26 Rust Core: status

**2026-12-27: re-verified on the branch, with live calls to Claude, Copilot and Codex. Merged and released as 0.26.0.**

## What is proven

| Check | Result |
| --- | --- |
| Rust tests | 983 pass on the merged branch (`d0e73852`), clippy and fmt clean, parity 49 of 49 three times |
| Parity scenarios, compared with the Python Core after normalizing ids, times and measured values | 49 of 49, five runs in a row, provider requests included |
| Routes | All 284 are registered (two are WebSockets). Scenarios reach 281, many only by a refusal or wrong-state answer; the other three download models or a browser |
| The built clients (`nexus check-apps`) | 49 of 49: Rune web 30, Rune phone layout 13 (in Chrome), TUI 6 |
| Live: Claude Sonnet 5.6; Copilot Luna, Sonnet 5.5 and Gemini 4 | Streaming, tools, later turns with cache reads and signed thinking, usage pages |
| Live, on Claude | Image, interrupt, steer, sub agents, handoff, `ask`, fork, permissions, `code`, LSP, worktree, Nexus's own browser, an automation, the Manager by text, SIGTERM and SIGKILL then continue, one session on Rust, Python and Rust again |
| A 36-minute run with a real model | 12 turns; memory settled at about 330 MB, open files flat |
| A copy of the user's 2.4 GB database | Opens; 603 of 610 answers equal, the others are times and log positions each Core writes at startup |
| Real language servers | `ty`, rust-analyzer, Pyright, TypeScript and clangd: every lookup equal to Python, also after an edit, a killed server and shutdown |
| Manager safety | All 14 red-team, 26 authority and 4 consent cases, without a change to the ported code |
| Going back and forth | Four switches between the two Cores on one home: each reads what the other wrote, all answers equal, the database intact |
| Installer | Its test passes; a real install took over from a running Python daemon on the same home |
| An aged database (71 MiB, 428 sessions; `parity/upkeep.py`) | Both Cores delete, compact, archive and keep the same rows, with default and tight limits. 8 SIGKILLs during upkeep: intact each time, same final state |
| 60 minutes under load (mock provider) | 6,199 turns, 1,550 sessions created, 1,538 deleted, no errors; open files and threads flat, memory 77 to 85 MiB from minute 13 on (a 3-hour run beside Python is under way) |
| Release path, arm64 Mac, run locally | Release archives; a fresh install without a checkout; the public 0.25.0 updates itself to 0.26.0 and keeps its session; a build marked 0.24.0 updates itself to the public 0.25.0 |
| Linux | arm64 Debian 13: 976 of 976 tests; 48 of 49 scenarios in each full run, the 49th on its own (below). x86-64 under Rosetta: builds, starts and stops, 9 of 9 scenarios tried |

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

Long history now decodes one row at a time. Unpaged `/message` writes each row into the response buffer instead of
building an array of decoded rows, preserving the whole-response JSON fallback for big integers. Context rendering
moves stored message parts and provider builders move their completed arrays into the body without changing key order.
Older message pages seek on `(session_id, seq)`; session links omit rows that carry neither kind of link.

On the same synthetic database, three runs per release build on fresh scratch Cores, with compression disabled and
19,880 messages in the test session (median wall time and median of sampled peak RSS; not physical footprint):

| Request | Peak RSS before → after | Wall time before → after | Server CPU before → after |
| --- | --- | --- | --- |
| Unpaged `/message` (149 MB) | 405 → 223 MiB | 1,074 → 983 ms | 300 → 190 ms |
| `/context` with a mock provider (147 MB) | 764 → 691 MiB | 1,322 → 1,289 ms | 530 → 510 ms |

Both response bodies matched byte for byte. A deep message cursor went from 0.44 to 0.14 ms in the SQL microbenchmark;
the session-links query went from 1.86 to 0.42 ms. These are not end-to-end speedups for either route.

### Session lists and JSON encoding (second pass)

Compared with `e406f8f5` on the synthetic fixture above. Three runs per release build, medians, compression off,
fresh scratch Core per case. Warm means one identical list request first. Server CPU comes from `ps` (10 ms resolution).
All response lengths and hash prefixes matched.

| Request | Sampled peak RSS | Wall time | Server CPU |
| --- | --- | --- | --- |
| First list including archived sessions (18.4 MB) | 266 → 157 MiB | 2,170 → 2,107 ms | 480 → 370 ms |
| Warm list | 297 → 185 MiB | 98 → 83 ms | 100 → 80 ms |
| Unpaged `/message` | 223 → 223 MiB | 964 → 912 ms | 190 → 150 ms |
| `/context` with a mock provider | 692 → 623 MiB | 1,286 → 1,013 ms | 510 → 240 ms |

Lists now encode one session at a time and decode one uncached snapshot at a time, skipping unused top-level prompt
and tool-definition fields. JSON scans long unescaped runs in blocks. The context result includes faster mock tool
result formatting; it does not predict a live provider's speed. Rust tests 988 passed, parity 49/49, fmt and Clippy clean.

### Provider request construction (third pass)

Compared with `3c8c4d7c` on full `/context`, same measurement method, using `parity/harness.py` scratch homes,
fake credentials and catalog. The production adapters built the requests offline; no inference or real network
latency was measured. Each run used the same 19,880 messages except Messages, which used the first 12,000 in a
scratch copy because the full fixture exceeds the adapter's 128 MB limit. Response lengths and the first 16 hex
digits of SHA-256 matched the baseline in all cases.

| Adapter (response size) | Sampled peak RSS | Wall time | Server CPU |
| --- | --- | --- | --- |
| Responses (146.6 MB) | 606 → 413 MiB | 1,011 → 992 ms | 220 → 190 ms |
| Chat Completions (145.9 MB) | 599 → 406 MiB | 1,005 → 978 ms | 220 → 190 ms |
| Messages (88.3 MB) | 417 → 283 MiB | 630 → 615 ms | 160 → 130 ms |
| Mock (147.1 MB) | 621 → 430 MiB | 1,056 → 1,019 ms | 250 → 230 ms |

Context reads just roles and parts, moves parsed values into messages, then releases each message as the adapter
builds its wire representation. Messages checks its byte limit without serializing a throwaway request. Live event
recording also moves the request payload through the codec and timing update; the above benchmark does not measure
that path. Rust tests 989 passed, parity 49/49, fmt and Clippy clean.

### Less tool output (2026-12-27)

The Rust Core now differs from Python on purpose in three places (user: Rust only): Bash results clip at 8,000
characters, `grep` takes `context`, and a finished job's notice leaves out output `bash_output` already returned.
[What was measured, and what was not built](../../docs/tool-output-efficiency.md#first-round-what-landed-and-what-did-not).
Parity still compares with the answers recorded from Python; the differences are declared in `parity/accepted/`, and any
other one fails. Rust tests 991 passed; parity 49/49 (29 with only request sizes and token estimates differing beyond the
declared texts), Python 49/49. No parity scenario reaches the 8,000 limit or the shorter notice; Rust tests cover them.

## How to try it

```sh
cd ~/repos/wt/26-rust-core
scripts/nexus restart                       # builds the Core (about 2 minutes the first time), then takes over the daemon
scripts/nexus status                        # and use the TUI or Rune as always
NEXUS_CORE=python scripts/nexus restart     # back to the Python Core: same home, same database
```

`nexus voice init` was run for the Python Core. The launcher installs the same runtime into the sidecar when it syncs.

## The first real trial (2026-12-27)

About 35 minutes on the user's home, all Claude: 7 turns in two sessions, no failed or retried request, cache reads held, two
interrupts continued cleanly, database intact, 272 MB (peak 354). It found faults that no test had, all fixed on the branch:

- **Speech-to-text could never work with the Cohere model.** One digit of a pinned SHA-256 was mistyped in the port, so the
  downloaded model counted as invalid. The other 24 pinned hashes and revisions equal Python's. A test now checks the
  pinned values against any model that is on the machine.
- **The voice runtime was missing.** The launcher skipped the sidecar when the binary was current, and a sync for a scratch
  home removed voice from the environment all homes share.
- **Every log line was dropped.** About 190 warnings and errors had no subscriber; they now reach `daemon.log`.
- **Each readiness check read and hashed the whole model** (565 MB); the port had left out Python's memory of verified files.
- **Unchanged transcription states were stored every 5 seconds.** Now only changes are.
- **`worktree` could not delete a worktree with submodules**, as in Python. Now it can, when nothing would be lost.

Checked with a scratch Core, the real models and copies of the user's two recordings, then on the user's own Core after a
restart: both recordings return to `complete` with one event each, and a synthesized sentence is transcribed word for word.
998 Rust tests and 49 of 49 parity scenarios pass.

On that build the user then ran Codex (GPT-6.1 Terra, medium): 4 turns in two sessions, 21 requests, none failed or retried,
with cache reads, tools, a directory change and LSP. The sign-in file was rewritten as the first request started, so the token
refresh most likely works too. Speed is within the range Python had with this model.

## What re-testing found (2026-12-26 and 27)

Fixed, all in Rust only:

- `nexus models | head -1` panicked when the reader left.
- An external worker's turn could fail as "unanswered permission" after the permission was approved.
- An interrupted worker turn could record the worker's reply to the cancel (no test of its own).
- Manager cards, tool events and messages could overtake the preview before them.
- An automation's first message could come before `automation.fired`.

- `nexus update` could not check for updates: GitHub refuses a request without a `User-Agent`, and `reqwest` sends none where
  `httpx` always does. Every client that leaves the machine now sends what Python sends.
- The live voice call setup followed redirects, which could have passed the sign-in headers on.
- The Core did not build under CMake 4, which GitHub's macOS runners ship (`nexus-core/.cargo/config.toml`).

The other intermittent failures were faults in tests, scenarios or the harness; each was traced to its cause.

Open; only the last two come from the port:

- An unknown model with an effort set answers "unsupported effort", not "model not found". Both Cores.
- `web_search` says "no matching results" when the search engines refused the request. Both Cores.
- `nexus check` needs numpy for the Python voice tests and installs it only for a home where voice is set up.

- A remote `search_url` or duplex voice server gets no `User-Agent`, unlike from Python. Rust only.
- Children of Core inherit descriptors that macOS's network library opens without close-on-exec (`com.apple.netsrc`); Python
  closed every extra one. None of Nexus's own files is passed on. Inside a Nexus shell it fails the test
  `children_started_by_bash_kernel_and_terminal_inherit_only_their_own_descriptors`; close them first. Rust only.

The Linux differences are explained; none was a fault in the Core:

- Three tests assumed macOS's Git, bash wording and last float digit of a search score. Fixed.
- `hooks`, `events_resume` and `recording_recovery` depended on how long a Core runs: Python takes 2.65 s to stop, Rust
  0.02 s, and timers fire meanwhile. Fixed in the scenarios and the harness. Parity no longer counts the recorder's
  repeated announcements of an unfinished transcript.
- `fork_handoff` failed because the recording's random port equalled a `content-length`. The harness no longer masks that.

## Not verified

- Codex: a new sign-in, images, interrupts, sub agents and its other models. A device sign-in that nobody approves times out
  cleanly.
- OpenCode and OpenDesign turns: both accounts refused for billing. Real rate limits. Sign-in with any provider.
- Real voice: text-to-speech, microphone, GPT-Live, the cascade server. A network that blocks direct WebRTC connections.
- The browser through the extension; a real external worker (Antigravity, Claude Code).
- The phone layout in WebKit; a real iPhone; x86-64 Linux on real hardware, and its full test run.
- On GitHub: the Linux and Intel builds, the runner images, the release PR and the upload of the files.
- A real MCP server, push service or voice model download since they got a `User-Agent`.
- Days of uptime; upkeep on a database of several GB, or with the disk nearly full; SIGKILL during `nexus db compact`.

## Left

1. Some days of daily use on the release.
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
