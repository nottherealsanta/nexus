# 16 — Code lookups through language servers, from the kernel

**Status:** Paused 2026-12-25; 16.0–16.4 done, wrong answers found in 16.5a, nearly all fixed on `25/lsp-fixes`. LSP stays off by
default. The user approved implementation on 2026-12-23 and asked for a complete test on 2026-12-25; the 48-run comparison
needs keys from the user.
**After:** [15](15-ripgrep-setting.md) for the executable lookup and the Settings rows.

User request (2026-12-22): agents get LSP **through the `code` kernel only**; the servers run in Nexus Core; one
unified way covers most languages and works with any model.

**Goal:** answer "where is this defined, who uses it, what type is it" in fewer model steps than searching and reading.
Text search stays with `grep`. **Not included:** editor features (completion, hover popups, a Problems panel), rename
or any other write, automatic diagnostics after edits, phone UI.

```mermaid
flowchart LR
  M[Any model] --> K[code cell]
  K --> F[lsp function]
  F --> P[Permission check]
  P --> G[LSP manager in Core]
  G --> A[Python server]
  G --> B[Rust server]
  G --> C[Other servers]
```

## The function

```python
r = await lsp(action="references", path="nexus/tools/base.py", symbol="resolve")
print(r["status"], len(r["items"]))
```

| Action | Needs | Returns |
| --- | --- | --- |
| `symbols` | `path` (outline) or `query` (project search) | name, kind, location |
| `definition`, `references`, `implementations` | a symbol | locations |
| `hover` | a symbol | type and documentation |
| `diagnostics` | `path` | severity, message, location |

- **Naming a symbol:** `path` + `symbol` (`Class.method` works), with an optional `line`. Models never give columns.
  With `line`, use the name on that line; without it, match the file's outline, then the first whole-word use. Without
  `path`, search the project; `language` narrows it.
- **Result:** a dict, not text, so a cell can filter it: `status`, `server`, `items`, `total`, `note`. Each item has
  `path`, `line`, `end_line`, `name`, `kind` and a one-line `text`. `limit` defaults to 50, at most 500; `total` always
  says when there is more. (`bash(capture=True)` is the precedent for returning a dict.)
- **Status:** `ok`, `indexing` (partial results), `ambiguous` (candidates listed), `not_found`, `unsupported`,
  `unavailable` (no server, disabled, or crashed). An empty list is never returned as `ok` while the server is still
  indexing. `unavailable` gives the reason and points to `grep`. Bad arguments raise, like other nested calls.

## Decisions

1. **Kernel only, no tool definition.** Add a kernel-only kind of function beside the tool map in `kernels.py`, with
   its handler passed in by `runtime.py`'s `run_code`. It must use the same path as other nested calls (permission
   check, hooks, `code.call` event, cancellation), so the timeline shows it with no new event type.
2. **Existing sessions keep their request prefix.** The function is described by a short paragraph (at most about 120
   tokens) in the `code` description. Only new sessions get it; stored definitions are never rewritten. Whether LSP is
   enabled and installed is checked when called, so switching it off changes the answer, not the prompt.
3. **One client, one table.** A language is a table entry, not a class. Users can add languages in config.
   Server-specific code is allowed only for a quirk the table cannot express, with a test.
4. **Our own small asyncio client** in `nexus/lsp/`. Use `lsprotocol` (MIT) for types only if it saves code. SolidLSP is
   MIT, but the Serena application is GPL: do not copy from Serena.
5. **One server per language and project root**, shared by all sessions and sub agents working there. Worktrees have
   their own root and so their own server.
6. **Limits are about memory, not only a count.** ty and TypeScript use 100–200 MB; one Rust workspace uses 2.4–2.9 GB
   (16.0). Start on first use; stop after 10 idle minutes (Rust 5). Before a start, stop the least recently used idle
   servers while the total measured memory is above `max_memory_mb` (default: a quarter of the machine's memory) or
   there are `max_servers` (6). If everything left is busy, return `unavailable`. One server larger than the budget may
   still run, alone.
7. **Only the user's own config names commands.** Project files cannot, and Nexus does not run a server found inside
   the project folder: otherwise opening a repository could run its code.
8. **Rust does not run project code by default:** build scripts, proc macros and check-on-save are off. Generated code,
   proc-macro symbols and `cargo check` errors are missing, and `note` says so. A user can turn them on. `cargo metadata`
   still runs; it must never change the user's `Cargo.lock` (16.2).
9. **Permissions:** the call is checked as `lsp` and also as `read` on `path`, so `"read(*.env)" = "deny"` holds. Every
   result file is checked against the read rules too: denied files are dropped and counted in `note`; files that would
   ask are returned without `text`. A lookup never opens a prompt for each result.
10. **No downloads.** Settings shows each install command to copy, as in 15.

## Language table

```toml
[lsp]
enabled = true
idle_minutes = 10
max_servers = 6
# max_memory_mb: default is a quarter of the machine's memory

[lsp.servers.python]
enabled = true
command = ["ty", "server"]
extensions = [".py", ".pyi"]
root_markers = ["ty.toml", "pyproject.toml"]
initialization_options = {}
settings = {}
env = {}
ready = "immediate"        # or "server_status" (rust-analyzer), "progress"
```

| Language | Server | Order |
| --- | --- | --- |
| Python | `ty server` (user, 2026-12-22) | First |
| Rust | `rust-analyzer`, options in decision 8 | First |
| TypeScript, JavaScript | `tsc --lsp --stdio` from a global TypeScript 7 or later | Second |
| Go, C/C++, Swift | gopls, clangd, sourcekit-lsp | Third |
| Anything else | The user's own entry | Works once 16.2 lands |

vtsls is the documented alternative for projects that TypeScript 7 cannot load.

## Steps

### 16.0 Probe the servers (no product code) — done 2026-12-22

Measured on a copy of this repository on a 32 GB Mac with a throwaway client. One widely used symbol per language, with
every expected location checked by text search; ty was also compared with Pyright 1.1.414 (15 of 15 the same). The disk
cache was not cleared, so a first run after a reboot will be slower. Times are from process start.

| Server | First answer | Complete answer | Later lookups | Memory | Diagnostics |
| --- | --- | --- | --- | --- | --- |
| ty 1.5.0 | 15 of 15 | 0.15 s | 9 ms | 167 MB | pull |
| TypeScript 7.1.2 `--lsp` | 17 of 17 | 0.12 s | 3 ms | 116 MB | pull |
| vtsls 0.3.0 (TypeScript 5.9.3) | 4 of 17 | 0.58 s | 3 ms | 697 MB | push |
| typescript-language-server 6.1.0 | 4 of 17 | 0.96 s | 2 ms | 697 MB | push |
| rust-analyzer 1.100.0, `nexus-tui` | 0 of 12 | 3.7 s | 2 ms | 2.4 GB | pull |

What it means for the build:

- **An early answer can be empty or partial with no error** (rust-analyzer, vtsls). rust-analyzer reports readiness
  as `experimental/serverStatus` with `quiescent: true`, but only if the client declares
  `experimental.serverStatusNotification`. Before that it can also fail with `-32801 content modified`: retry.
- **typescript-language-server does not start** with TypeScript 7, which no longer ships `tsserver.js`.
- **rust-analyzer may be on no `PATH`:** with Homebrew's rustup only `rustup which rust-analyzer` finds it.
- **Rust with project code on:** 34 s, 4.9 GB peak and 862 MB written to `target/`. With decision 8: no `target/` use and
  no network with a warm cache.
- **One Rust server per Cargo workspace.** One server for all eight used about 5 GB, and neither setup found the callers
  in `nexus-tui` and `nexus-rune` of a function in a shared crate, because they are separate workspaces.
- **File changes:** ty and rust-analyzer give old answers for changed, unopened files until they get
  `didChangeWatchedFiles`. Open files need changes sent as ranges; vtsls crashed on one without.
- **`implementations` in ty includes the declaration itself:** drop it in `lookup.py`.
- ty and rust-analyzer choose UTF-8 positions if offered; vtsls stays on UTF-16. Support both.

**Not measured:** other operating systems, very large repositories, more than a few symbols per language, and TypeScript
7's handling of changed files. The tests in 16.2 cover the last one. TypeScript 7 left with exit code 1 on shutdown, with
no process left over.

### 16.1 Client — `nexus/lsp/client.py` — done 2026-12-23

`Content-Length` framing in bytes, requests and responses, cancellation, timeouts, position encoding (UTF-16 unless
negotiated), ranged document changes, push and pull diagnostics, and answers to server requests
(`workspace/configuration`, `client/registerCapability`, `window/workDoneProgress/create`,
`workspace/diagnostic/refresh`). Unknown requests get a proper error so that no server hangs. stderr goes to a bounded log.

**Done when:** tests against a scripted fake server cover split and joined messages, non-ASCII and emoji positions,
cancellation, a crash mid-request, malformed output and an unanswered request.

### 16.2 Manager — `nexus/lsp/manager.py`, `servers.py`, `config.py` — done 2026-12-23

- **Lifecycle:** decisions 5 and 6. Concurrent first calls start one server. A crash fails the current calls clearly;
  the next call restarts it, with growing waits after repeated failures. Servers get their own process group, killed
  after a polite shutdown, and always with Core. Precedents: MCP (`mcp/manager.py`) for single start and waits,
  `bash_jobs.py` for process groups.
- **Finding the server:** the lookup from 15, then a `--version` check. For Rust also ask `rustup which rust-analyzer`; a
  proxy in `~/.cargo/bin` can exist without the component. For TypeScript require version 7 or later.
- **Roots:** the nearest marker above the file; for Rust, the Cargo workspace that owns it. A Python worktree without its
  own `.venv` uses the main checkout's, or third-party imports would not resolve.
- **`Cargo.lock`:** `cargo metadata` rewrote it in the probe when local crate patches were linked
  (`nexus components link`). Solved in 16.2: rust-analyzer runs with `cargo.extraArgs = ["--locked"]` (with build scripts
  off), so metadata cannot rewrite the lockfile; a stale lockfile stays unchanged and the workspace still loads. A server
  status that reports the `--locked` refusal becomes `unavailable` with the reason.
- **Fresh files:** before each lookup, compare open documents with the disk and send changes. While a server runs, hold
  a `file_watch.py` lease and forward changes as `workspace/didChangeWatchedFiles`; this covers `bash` and Git. `edit`,
  `patch` and `write` also notify the manager directly, because the watcher is delayed.
- **Readiness:** as the table's `ready` says. Wait up to 20 s by default within the cell's own time limit, then return
  `indexing`.

**Done when:** tests cover shared start, idle stop, the server limit, crash and restart, two worktrees, Core shutdown
leaving no processes, and a lookup straight after an `edit` and after a `git checkout` returning the new line.
Real-server tests, skipped when missing: no `ok` with an empty list during a cold Rust start, and `Cargo.lock` unchanged.

### 16.3 Kernel function — `nexus/lsp/lookup.py`, `kernels.py`, `runtime.py`, `tools/code.py` — done 2026-12-24

The function above, with decisions 1, 2 and 9.

**Done when:** tests show it runs in a cell and under `asyncio.gather`; it is absent from the provider's tool list; an
existing session's stored definitions are byte-identical; a shared kernel uses the calling sub agent's folder and
permissions; denied files never appear; cancelling a cell cancels the request but not the shared server.

**Decided while building:**

- With no rule, `lsp` runs without asking, like `read`, and forks may use it. A session without the `read` tool gets
  `unavailable`, because results contain file text.
- Without `path`, ripgrep first picks the projects whose files contain the name (at most 4), so unrelated servers never
  start. This checkout has 13 candidate projects. A name in both `nexus-rune` and `nexus-tui` starts two Rust servers:
  8 s and 5.4 GB measured for `CodeEditor`; a Python name takes 0.1 s and 50 MB.
- An outline of `runtime.py` first blocked Core's event loop for 3 s; files are now split into lines once, off the loop
  (about 25 ms).
- The `code` description mentions `lsp` even while it is off by default (decision 2), so a model may try it and get
  `unavailable`.

### 16.4 Settings and doctor — done 2026-12-24

Under Tools, in the TUI and Rune together: a **Language servers** switch, then one row per language with an on/off
switch, its state (`Not installed`, `Ready to start`, `Indexing`, `Running · 640 MB`, `Failed: reason`), **Copy install
command** when missing, and **Stop** when running. `nexus doctor` lists the same. New Core status and stop routes; the
rows come from Core, so a user's own language appears too.

**Done when:** manifest check, both client suites, and paired screenshots of every state.

Both clients were also driven against a real Core with ty and rust-analyzer: live state changes, Stop, each switch
ending its processes, an older Core, and doctor showing the same rows. Turning a language off or LSP off stops its
servers. A language has one row for all its projects. The phone's Settings has no Tools section, so it shows nothing.

### 16.5 Trial, then the default

Before this step `[lsp] enabled` ships as `false`. Compare LSP on and off on the same tasks in this repository: find all
callers of a common name, trace a type across files, change a signature and update its callers, plus one plain text
search as a control. Cover one strong and one cheap model. Measure correct answers, model steps, tokens, wall time, and
whether the model chose `lsp` unprompted. **These are real model calls: agree the models and number of runs with the user
first.**

**Turn it on by default if** answers are no less correct, median model steps on the lookup tasks fall by at least 25%,
and the control does not get worse. Otherwise ship it off and record why here.

**Harness ready 2026-12-24, no live runs yet; the user will run it later.** Agreed: `claude/claude-sonnet-5-6` and
`opendesign/deepseek-v4.1-flash-eco`, 4 tasks, LSP on and off, 3 runs each (48 sessions). The off arm also drops the
`lsp` paragraph from the `code` description, so it measures agents as they were before 16.3. Prompts, ground truth and
the decision rule are frozen. From `nexus-core`, with `CLAUDE_CODE_OAUTH_TOKEN` (from `claude setup-token`) and
`OPENDESIGN_API_KEY` exported; never copy `auth.json`, because refresh tokens rotate:

```sh
uv run python tools/lsp_trial.py run --live --limit 4   # both models; prints usage and a projection
uv run python tools/lsp_trial.py run --live             # the rest; finished sessions are skipped
uv run python tools/lsp_trial.py report --out ~/nexus-lsp-trial/live.jsonl
```

**Result (2026-12-25): language servers stay off by default.** The user cut the trial to 12 short Sonnet 5.6 sessions with
Nexus's own sign-in (`--claude-auth nexus --model claude/claude-sonnet-5-6 --task callers --task type_trace --task control
--runs 2`), run on `main` with the fixes of 16.5a. All 12 were correct, $0.48 together, no server left running.

| Task (median of 2) | Steps on / off | Time on / off | Cost on / off | Used `lsp` |
| --- | --- | --- | --- | --- |
| callers | 4.5 / 5 | 15.4 / 19.1 s | $0.066 / $0.075 | 2 of 2 |
| type_trace | 3 / 2 | 13.5 / 7.5 s | $0.034 / $0.024 | 1 of 2 |
| control (text search) | 2.5 / 2 | 5.1 / 4.7 s | $0.020 / $0.019 | 0 of 2 |

The rule needed 25% fewer median steps on the lookup tasks; they rose from 3 to 3.5. Two runs per case cannot show a small
difference, and Sonnet already solves these tasks without it: this says nothing about harder lookups, the signature change (left
out as too long) or cheap models. It stays available in Settings.

**First live sessions (2026-12-25, user's request; not the trial).** Two new Sonnet 5.6 sessions on the real Core, LSP on,
prompts from the harness in a checkout of the pinned commits, `lsp` not mentioned: `callers` 20 of 20 in 11.9 s and
`type_trace` 16 of 16 in 16.4 s, both 4 steps, nothing missing or extra. Both called `lsp` unprompted and checked it with
`grep`. This has no LSP-off arm, so it says nothing yet about savings. Seen on the way:

- A directory as `path` raised "no such file" and cost one step. Fixed in `0a0d7dfb`: a directory limits the search,
  and a missing path returns `not_found` instead of failing the cell.
- rust-analyzer used 2.3 GB for `nexus-tui`; ty used 0.2 GB. Idle servers stop after 10 minutes.
- Before this, rust-analyzer could answer empty for good when a project file changed during its first load (7 of 120
  starts); fixed the same day (`5be7fb79`), so the trial should run on that commit or later.

### 16.5a Complete functional test (2026-12-25)

Every action, path form, symbol kind, freshness, concurrency, limit and permission case against real ty and rust-analyzer.
**Verdict: do not turn on by default yet.** Rust answers were right; Python could be incomplete or old and still say `ok`.
Passed: honest `indexing`, time limits, parallel sessions and worktrees, crash and restart, shutdown, permissions. Peak memory:
ty 143 MB, rust-analyzer 2.3 GB (`nexus-tui`) and 2.9 GB (`nexus-rune`); first Rust lookup 5–12 s, later ones under 1.2 s.

Fixes, merged to `main` 2026-12-25:

- [x] New, renamed and deleted files reach the server (ty never saw new ones)
- [x] Changes made outside Nexus's edit tools are found before a lookup (median 2.4 ms on `nexus-core`)
- [x] Python references include import lines
- [x] `implementations` on a call site keeps the definition
- [x] Inherited members, `pkg.mod.CONSTANT`, `Class.method` queries, Rust fields and re-exports resolve
- [x] Rust `diagnostics` always answers `partial` and points to `cargo check`; a timeout while loading says `indexing`
  (30 of 30 runs, and 14 of 14 under load)
- [x] A file of another language is refused without starting a server
- [x] Every reference is counted; smaller output
- [x] Full suite; the `test_file_mutations` failure was a test that replaced the clock for the whole process
- [x] Matrix rerun (`reports/lsp-full-test-2026-12-25/rerun/`, local), large Rust projects included: 4 of 12 Python symbols were
  incomplete but `ok`; `references` now answers `partial` with the number of other `.name` lines it cannot tie to the symbol
- Limits: that check covers `references` only, and it is over-cautious for method names several classes share

### 16.6 More languages

TypeScript/JavaScript, then Go, C/C++ and Swift: a table entry, an install command and one real-server test each,
skipped when the server is missing. Any quirk that needs code is recorded here.

## Order and ownership

16.1 can start at once; then 16.2, 16.3 and 16.4 in order; then 16.5 and 16.6. One builder at a time owns
`kernels.py`, `runtime.py` and `config.py`. 16.4 edits the same Settings files as 15, so it starts after 15 merges.
0.25.0 needs 16.1–16.5; 16.6 can follow in a later release.

**Docs:** `docs/tools.md` (function, permissions), `docs/config.md`, `docs/daemon.md` (processes), `docs/agents.md`
(shared kernels), `docs/api.md` (routes).

## Risks

- **Rust memory:** 2.4–2.9 GB for each client here, again for each worktree. Several sub agents in Rust worktrees will
  reach the budget, and some lookups will return `unavailable`. The budget, idle stop and Settings are the controls.
- **Callers in another workspace are not found.** For Rust results `note` says which workspace was searched, so an agent
  uses `grep` for the rest.
- **Models may ignore it.** They reach for `bash` first today, and kernel-only is one more step away. 16.5 measures this.
- **Wrong answers that look complete:** partial indexing, missing build output, dynamic Python. `status` and `note`
  must say so.

## Answered by the user (2026-12-22)

1. Rust build scripts stay off by default (decision 8).
2. Settings copies the install command; Nexus does not install servers (decision 10).
3. The candidate Python, Rust and TypeScript servers may be installed on this machine for 16.0.
4. Python uses ty rather than Pyright. A user can still configure Pyright in the language table.
