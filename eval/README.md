# Paired outcomes-trial runner (plan 89 W5)

`run_trials.py` runs the same cases against two Prime checkouts — **before**
(e.g. `/Users/santa/repos/nexus-p89-baseline`) and **after** (this worktree) —
and compares pass/fail and token usage. It spawns each checkout's own Core with
the real HTTP API and a fresh scratch home, never touching `~/.nexus`.

```sh
# Mock trials (offline, cost 0)
uv run --project nexus-core python eval/run_trials.py \
  --cases cargo-test-fail,pytest-long-log,repeat-read,fork-explore --reps 1

# Real-provider trial (needs approval and a ceiling)
uv run --project nexus-core python eval/run_trials.py \
  --cases 'real-*' --core-before /Users/santa/repos/nexus-p89-baseline \
  --core-after /Users/santa/repos/nexus-p89-w5-trials \
  --provider-model <provider/model> --reps 1 --max-usd <ceiling>
```

Flags: `--cases` (comma-separated names or globs), `--core-before`,
`--core-after` (defaults: baseline worktree / this checkout), `--reps`
(default 1), `--provider-model` (overrides the case model), `--max-usd`
(ceiling across all runs: before each run, refuses to start another once
`spent + one-run estimate > ceiling`; the estimate is the largest completed
run's cost, and an unknown cost blocks the next run).

Real-provider runs need the provider's key in the environment (for example
`OPENCODE_API_KEY` for `opencode/...` models). The spawned Core gets a scratch
`HOME`; if `CARGO_HOME`/`RUSTUP_HOME` are unset the runner sets them from the
real `HOME` so cargo and rustup still work. The user's `PATH` is preserved and
augmented with `~/.local/bin`, `$CARGO_HOME/bin`, `/opt/homebrew/bin` and
`/usr/local/bin`; both revisions receive the same PATH and tool resolution
(recorded as `core_tools` in `result.json`).

Runs are isolated from Cargo's shared build folder: each scratch
`config.toml` writes `[tools] shared_rust_builds = false`, fixtures are copied
with fresh mtimes (`shutil.copy`, not metadata-preserving `copy2`), and the
spawned Core and grader get a per-run `CARGO_BUILD_BUILD_DIR=<run>/cargo-build`
(which also overrides any ancestor repository `.cargo/config.toml` setting
`build-dir`).

## Case format

A case is `eval/cases/<name>/` with `case.toml`, `grader.py` and `fixture/`.
`fixture/` is copied fresh per run and `git init`ed (with an initial commit).

```toml
prompt = "What the user asks."          # required
model = "mock/eval_pytest_long_log"     # required (or use --provider-model)
grader = "python grader.py {workspace}" # required; run with cwd = case dir
fixture_dir = "fixture"                 # optional, default "fixture"
wall_seconds = 120                      # optional, default 300
max_requests = 12                       # optional, default 40
agent = "build"                         # optional, default "build"
permission = "allow"                    # optional, "ask" or "allow", default "allow"
```

The runner starts `uv run --project <core>/nexus-core python -m nexus serve
--host 127.0.0.1 --port <free port>` with fresh `HOME` and `$NEXUS10_HOME`
under the output directory, creates the project and session over HTTP, sends
the prompt, waits until the session and its subtree are idle (or the wall or
request cap is hit), then runs the grader on the workspace.

Grader environment: `EVAL_WORKSPACE` (absolute workspace path),
`EVAL_FINAL_ANSWER` (path to `final_answer.txt` with the last assistant text),
and the project venv's `bin` first on `PATH`. `{workspace}` in the command is
shell-quoted. A trial passes only when the grader exits 0 and neither cap was
hit.

A failed `turn_request` (status `failed` or an `error`) makes the outcome
`error`; its message is written to `result.json` and printed. If the first
request of a run fails, the runner aborts the whole trial without starting
further runs and exits non-zero. Scratch `nexus-home` and `user-home`
directories are created with mode `0700` (Core requires a private home).

## Outputs

`eval/runs/<timestamp>/<case>/<rev>/` (`<rev>` is `before` or `after`; with
`--reps > 1`, `before-r2`, etc.) keeps:

- `workspace/` — the run's working copy and grader result state
- `nexus-home/` — the retained scratch home (`nexus.db` inside; run
  `NEXUS10_HOME=<that path> scripts/token-usage-report --since ...` to inspect)
- `user-home/`, `core.log`, `final_answer.txt`, `result.json`

The timestamp directory also has `summary.md` (printed table) and
`results.json`.

Usage is read from `turn_request` in the scratch `nexus.db`: requests, input,
cached, output and reasoning tokens, plus per-session totals including
children. Cost is estimated from those tokens with the models.dev prices in
Core's `nexus/llmhub/catalog.py` (mock models price at 0). Missing usage is
counted in `missing_usage`, never silently treated as a measured zero.

## Mock trials

Mock models are `mock/<scenario>` and require `NEXUS10_DEV=1`; the runner sets
it for mock models. The mock scenarios used here live as new files
`nexus-core/nexus/mock/scenarios/eval_*.py`. The baseline checkout predates
them, so the runner puts `eval/scenarios_shim/sitecustomize.py` on
`PYTHONPATH` and sets `NEXUS_EVAL_SCENARIOS` to this checkout's mock scenarios
directory; the shim extends the baseline package path and registers the
scenarios in `CATALOG`. No baseline tracked file is changed.

The mock provider's usage defaults to a chars heuristic. Its two-value
`Usage(tokens)` tuple is stored positionally, so the heuristic output count
appears in `cached_input_tokens` while `output_tokens` is 0; the mock reports
no real cache reads. Compare `input` between revisions.

`child-handoff` is not implemented: Core explicitly disables child handoff for
`mock/` models, and the baseline predates child handoff.

## Real cases

`real-python-bug`, `real-rust-test`, `real-reading-question` and the three
heavy cases (`real-heavy-cargo`, `real-heavy-pytest`, `real-heavy-explore`,
600 s / 80 requests) are ready for an approved real-provider run; their
graders were validated by hand (fail before a manual fix / wrong answer, pass
after). The cargo and pytest heavy graders also hash-check that the tests file
is unchanged.
