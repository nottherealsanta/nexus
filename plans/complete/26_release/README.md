# Release 0.26: the Core in Rust

**State:** merged to `main` and released as 0.26.0 on 2026-12-27, on the user's go after a day's trial. Live calls to Claude,
Copilot and Codex pass; [status.md](status.md) lists what is not verified.

**Request (user, 2026-12-25):** rewrite the Core completely in Rust, in a branch; everything must work; watch disk
space, compile time and test time; some parts, such as the kernel, may stay Python.

## Done when

1. A Rust binary named `nexus` replaces `python -m nexus serve` and the CLI, with the same commands.
2. It opens an existing `nexus.db`, `config.toml` and `auth.json` unchanged. The HTTP API, event stream and
   `daemon.json` are the same, so the TUI, Rune and NSH work without a change.
3. The parity harness (below) passes against both Cores, and `cargo test` passes for the workspace.
4. No Core module is left in Python except the sidecar parts listed here.
5. The launcher, installer and docs use the Rust binary.

Anything not reached or not verified is listed in [status.md](status.md), not glossed over.

## Decisions

| Decision | Why |
| --- | --- |
| The Python source is the specification; behavior does not change. A deliberate change gets a porting ledger row | "Everything must work" |
| Schema version stays 1, with the same tables, FTS5 index, triggers, event ids and stored bytes | User databases must open unchanged |
| Dynamic data stays `serde_json::Value` with `preserve_order`, as Python uses dicts; typed structs only where Python has dataclasses | Key order is part of the prompt cache prefix; few derives also compile faster |
| Two JSON encoders: orjson-equivalent (`dumps`) and Python `json.dumps`-equivalent (`py_dumps`) | Python uses both, and payload hashes depend on the bytes |
| One worktree and one build folder for all builders; each owns whole crates | One set of artifacts on disk instead of one per builder |
| Unit tests inside each crate, at most one integration test binary per crate | Every test binary is linked separately; that is most of the time and disk |
| Rust process keeps the Python locking protocol for `auth.json` (`auth.lock`, flock, atomic rename) | Both Cores may exist on a machine during the change |
| No real provider calls, no use of the real `~/.nexus`, no restart of the running Core | Standing rules in `plans/README.md` and `AGENTS.md` |

### What stays Python

In `nexus-core/sidecar/` (a small uv project), each behind a process boundary that speaks JSON lines on stdio:

- **Kernel host:** Monty through `pydantic-monty`. Rust owns kernel policy, tool dispatch, approvals and events.
- **Extension runner:** user tools are Python files, so they need a Python interpreter, one process per call.
- **Voice models:** speech-to-text, text-to-speech and turn detection (Torch, MLX, ONNX). Rust owns everything around them.

`browser_exec` drives the external `browser-use` process; that process is not Core and is unchanged.

## Crates (`nexus-core/crates/`)

| Crate | Ports |
| --- | --- |
| `nx-base` | paths, jsonenc, ids, time formats, net, executables, private/atomic files, fnmatch and other Python-compatible helpers |
| `nx-types` | llmhub types, codec, tools/base, snapshot, questions, and the traits between crates (`Provider`, `Tool`, `CoreApi`) |
| `nx-config` | config, permissions, shell_syntax, hooks, agents, agent_overrides |
| `nx-store` | store, storeio, payloads, artifacts, bus, eventlog, live, inputs, retention, db_maintenance, export, inspector_data |
| `nx-llm` | llmhub, auth, catalog, retry, oneshot, counting, cache_warmer, provider_usage, claude_usage, mock |
| `nx-tools` | tools, skills, extensions, bash_jobs, kernels, read_repeat, images, firecrawl, searchservice |
| `nx-files` | files, fs, recent_files, file_watch, content_search, git_*, worktrees, worktree_merge, workspace, diskspace, cargo_env |
| `nx-mcp` | mcp |
| `nx-lsp` | lsp |
| `nx-browser` | browser* |
| `nx-workers` | workers, terminals, `_terminal_child` |
| `nx-recorder` | recorder |
| `nx-voice` | voice (except model inference), manager/live |
| `nx-manager` | manager (except live) |
| `nx-services` | automations, scheduled_sends, attention, push, pair, wake, autoarchive |
| `nx-runtime` | runtime, loop, recovery, continuation, handoff_tail, checks |
| `nx-testdir` | nothing: tests only, temporary folders removed when the test process exits |
| `nx-server` | server, fs_api, terminal_api, recorder_api, web, pwa_host |
| `nexus` (binary) | cli, entry, daemon, client, doctor, update, migrate, perf, bench |

Services that call back into the runtime depend on the `CoreApi` trait in `nx-types`, never on `nx-runtime`.

```mermaid
flowchart LR
  base[nx-base] --> types[nx-types]
  types --> leaf[config, store, llm, files, mcp, lsp, browser, workers, recorder, voice]
  leaf --> tools[nx-tools]
  tools --> runtime[nx-runtime]
  leaf --> services[manager, services]
  runtime --> server[nx-server]
  services --> runtime
  services --> server
  server --> bin[nexus]
```

## Parity harness (`nexus-core/parity/`)

The main proof. It starts a Core (Python or Rust) as a real process with a scratch home, points its providers at a
fake HTTP provider, runs the same scenarios over HTTP and compares normalized results: responses, the event stream,
database rows, and the **exact request bytes** sent to the provider. A Python-made home is also opened by the Rust
Core. Pointing a provider at the fake server uses a development-only setting (`NEXUS10_DEV=1` with
`NEXUS_DEV_PROVIDER_BASE`), the only change made to the Python Core.

Deliberate differences made in Rust after the port (user, 2026-12-27) are declared in `parity/accepted/`, each traced to
a porting ledger row; the recorded Python answers do not change.

## Phases

- [x] 0. Workspace, `nx-base`, `nx-types`, empty crates; the harness recorded against the Python Core
- [x] 1. Leaf crates in parallel
- [x] 2. Runtime, manager, services
- [x] 3. Server and CLI; first complete turn on the Rust Core
- [x] 4. Parity across all scenarios; the TUI and Rune against the Rust Core
- [x] 5. Launcher, installer, workflows, docs
- [x] 6. The user's trial with real providers, then merge
- [ ] 7. Remove the ported Python: `nexus-core/nexus`, `tests`; move the built-in agents and the inspector page to `crates/`,
  and keep the recorded parity answers

## Build budget

Checked at the end of every phase and recorded in [status.md](status.md): build folder size (limit 15 GB; at least
50 GB free on the disk), time for a clean and an incremental `cargo check`, time for the full test run.
