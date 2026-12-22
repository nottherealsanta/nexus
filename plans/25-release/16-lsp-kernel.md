# 16 — Code lookups through language servers, from the kernel

**Status:** Not started. **After:** [15](15-ripgrep-setting.md) for the executable lookup and the Settings rows. 16.0
and 16.1 can start at once.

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
6. **Limits:** start on first use; stop after 10 idle minutes; at most 4 servers, stopping the least recently used idle
   one first. If all are busy, return `unavailable`. 16.0 may change these numbers.
7. **Only the user's own config names commands.** Project files cannot, and Nexus does not run a server found inside
   the project folder: otherwise opening a repository could run its code.
8. **Rust does not run project code by default:** build scripts, proc macros and check-on-save are off. Generated code
   and macro results may be missing, and `note` says so. A user can turn them on.
9. **Permissions:** the call is checked as `lsp` and also as `read` on `path`, so `"read(*.env)" = "deny"` holds. Every
   result file is checked against the read rules too: denied files are dropped and counted in `note`; files that would
   ask are returned without `text`. A lookup never opens a prompt for each result.
10. **No downloads.** Settings shows each install command to copy, as in 15.

## Language table

```toml
[lsp]
enabled = true
idle_minutes = 10
max_servers = 4

[lsp.servers.python]
enabled = true
command = ["pyright-langserver", "--stdio"]
extensions = [".py", ".pyi"]
root_markers = ["pyrightconfig.json", "pyproject.toml"]
initialization_options = {}
settings = {}
env = {}
```

| Language | Candidate | Order |
| --- | --- | --- |
| Python | Pyright or ty; 16.0 picks | First |
| Rust | rust-analyzer | First |
| TypeScript, JavaScript | typescript-language-server or vtsls; 16.0 picks | Second |
| Go, C/C++, Swift | gopls, clangd, sourcekit-lsp | Third |
| Anything else | The user's own entry | Works once 16.2 lands |

## Steps

### 16.0 Probe the servers (no product code)

A throwaway script runs each first- and second-order candidate on this repository and one small fixture. Record in this
file: version; supported actions; time to first correct answer, cold and warm; peak memory; how "finished indexing" is
reported; push or pull diagnostics; which root works. For Rust also: does `cargo metadata` use the network or change
`Cargo.lock`; does it write to or lock the user's `target/`; one server for several Cargo workspaces or one each (this
repository has several); what is lost with decision 8.

**Done when:** the table above names one server per language, with measured numbers. Installing the candidates needs the
user's approval.

### 16.1 Client — `nexus/lsp/client.py`

`Content-Length` framing in bytes, requests and responses, cancellation, timeouts, position encoding (UTF-16 unless
negotiated), and answers to server requests (`workspace/configuration`, `client/registerCapability`,
`window/workDoneProgress/create`). Unknown requests get a proper error so that no server hangs. stderr goes to a bounded
log.

**Done when:** tests against a scripted fake server cover split and joined messages, non-ASCII and emoji positions,
cancellation, a crash mid-request, malformed output and an unanswered request.

### 16.2 Manager — `nexus/lsp/manager.py`, `servers.py`, `config.py`

- **Lifecycle:** decisions 5 and 6. Concurrent first calls start one server. A crash fails the current calls clearly;
  the next call restarts it, with growing waits after repeated failures. Servers get their own process group, killed
  after a polite shutdown, and always with Core. Precedents: MCP (`mcp/manager.py`) for single start and waits,
  `bash_jobs.py` for process groups.
- **Finding the server:** the lookup from 15, then a `--version` check. `~/.cargo/bin/rust-analyzer` can exist as a
  rustup proxy without the component installed.
- **Fresh files:** before each lookup, compare open documents with the disk and send changes. While a server runs, hold
  a `file_watch.py` lease and forward changes as `workspace/didChangeWatchedFiles`; this covers `bash` and Git. `edit`,
  `patch` and `write` also notify the manager directly, because the watcher is delayed.
- **Readiness:** follow the server's progress messages. Wait up to 20 s by default within the cell's own time limit,
  then return `indexing`.

**Done when:** tests cover shared start, idle stop, the server limit, crash and restart, two worktrees, Core shutdown
leaving no processes, and a lookup straight after an `edit` and after a `git checkout` returning the new line.

### 16.3 Kernel function — `nexus/lsp/lookup.py`, `kernels.py`, `runtime.py`, `tools/code.py`

The function above, with decisions 1, 2 and 9.

**Done when:** tests show it runs in a cell and under `asyncio.gather`; it is absent from the provider's tool list; an
existing session's stored definitions are byte-identical; a shared kernel uses the calling sub agent's folder and
permissions; denied files never appear; cancelling a cell cancels the request but not the shared server.

### 16.4 Settings and doctor

Under Tools, in the TUI and Rune together: a **Language servers** switch, then one row per language with an on/off
switch, its state (`Not installed`, `Ready to start`, `Indexing`, `Running · 640 MB`, `Failed: reason`), **Copy install
command** when missing, and **Stop** when running. `nexus doctor` lists the same. New Core status and stop routes; the
rows come from Core, so a user's own language appears too.

**Done when:** manifest check, both client suites, and paired screenshots of every state.

### 16.5 Trial, then the default

Before this step `[lsp] enabled` ships as `false`. Compare LSP on and off on the same tasks in this repository: find all
callers of a common name, trace a type across files, change a signature and update its callers, plus one plain text
search as a control. Cover one strong and one cheap model. Measure correct answers, model steps, tokens, wall time, and
whether the model chose `lsp` unprompted. **These are real model calls: agree the models and number of runs with the user
first.**

**Turn it on by default if** answers are no less correct, median model steps on the lookup tasks fall by at least 25%,
and the control does not get worse. Otherwise ship it off and record why here.

### 16.6 More languages

TypeScript/JavaScript, then Go, C/C++ and Swift: a table entry, an install command and one real-server test each,
skipped when the server is missing. Any quirk that needs code is recorded here.

## Order and ownership

16.0 and 16.1 run in parallel; then 16.2, 16.3 and 16.4 in order; then 16.5 and 16.6. One builder at a time owns
`kernels.py`, `runtime.py` and `config.py`. 16.4 edits the same Settings files as 15, so it starts after 15 merges.
0.25.0 needs 16.0–16.5; 16.6 can follow in a later release.

**Docs:** `docs/tools.md` (function, permissions), `docs/config.md`, `docs/daemon.md` (processes), `docs/agents.md`
(shared kernels), `docs/api.md` (routes).

## Risks

- **Memory:** servers can be large and each worktree needs its own. The limits, idle stop, and memory shown in Settings
  are the controls; 16.0 gives real numbers.
- **Models may ignore it.** They reach for `bash` first today, and kernel-only is one more step away. 16.5 measures this.
- **Wrong answers that look complete:** partial indexing, missing build output, dynamic Python. `status` and `note`
  must say so.

## Questions for the user

1. Rust: keep project build scripts off by default (decision 8)? Assumed **yes**.
2. Install: copy the command rather than have Nexus install servers (decision 10)? Assumed **yes**.
