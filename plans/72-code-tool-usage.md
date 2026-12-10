# Better use of the `code` tool

Status 2026-12-10: **planning**. This plan comes from a read-only analysis of `~/.nexus/nexus.db`, covering
2026-11-23 to 2026-12-10, every session that used `code` and the direct tool calls around them. Implementation:
`nexus-core/nexus/tools/code.py` (spec and description) and `nexus-core/nexus/kernels.py` (Monty kernels,
`pydantic-monty==1.1.0`). Behavior docs: [docs/tools.md](../docs/tools.md) (code section) and
[docs/agents.md](../docs/agents.md).

## What the sessions show

- **Volume.** There were 5,001 `code` calls in 557 of 1,189 sessions. That is 5.6% of all 88,783 tool calls but
  **26% of all tool output bytes** (67 MB). The median cell makes 4 inner calls, and 87% of cells use `asyncio.gather`.
  The mix of uses is sensible: batched read/grep (1,601 cells), cells that include bash (1,159), read-only (860) and
  grep-only (501).
- **Error rate 10.3%** (513 calls). It is 16% for scout on `copilot/gpt-6-luna` and 7.5% for build. Errors fell
  week over week, from 14.4% to 9.6% to 8.0%.

  | Failure | Count | Notes |
  | --- | ---: | --- |
  | An inner tool error aborts the whole cell | 346 | 272 are a guessed path that does not exist inside `gather`. 269 were followed by another `code` retry. `last_outputs` recovery was used 222 times, and 208 of those succeeded |
  | Live kernel limit | 59 | "delete a kernel first" gave the agent nothing to act on, so it fell back to direct `read`. **Already fixed**: idle kernels are now evicted LRU (`kernels.py:115-140`), and the last such error was on 2026-12-06 |
  | Parse errors | 50 | The message has no line or column, and 39 were retried blind. Causes: a stray `]` after `gather(...)` (24), shell quoting (11), `;` before a compound statement (7) and JavaScript syntax (2) |
  | Python bugs | 34 | 20 are `last_outputs` misuse: it is a dict keyed by call number, but agents slice it or index it from 0. Others treat string results as lists |
  | `NameError` | 19 | Calling `session`, `message_session` or `browser_exec` inside a cell; writing `true` |
  | Monty gaps | 4 | `glob` and `tomllib` modules; `gather()` keyword arguments |

- **Clipping is the biggest silent loss.** 1,093 cells (22%) were clipped. 876 of them lost stdout, up to 224k
  characters in one cell, and 923 results sit at the 30k cap. Typical causes are printing several whole `read`
  results or `cargo test` logs.
- **Underuse.** I counted runs of 4 or more consecutive direct `read`/`grep`/`glob` calls in one turn. There are 715
  such runs, totalling 9,107 calls: build 385, scout 250, orchestrate 63 and quick 17. 341 of these runs (4,514 calls)
  are in the 179 sessions that never used `code` at all, mostly build sessions.
- **Confusion in agents' own text.** Agents say "code tool has no filesystem", but `write` and `edit` work inside a
  cell (87 cells, 1 error). They are unsure whether `json` and `re` exist (they do). They mix up `code` with
  `browser_exec` and treat `last_outputs` as a full, untruncated list.
- **Kernel persistence is barely used for state.** 89% of cells run on a kernel that already ran earlier cells, but
  only about 5% reuse a non-trivial variable from an earlier cell. Persistence mainly serves `last_outputs` and
  helper functions.

## Proposed changes

Every change keeps the frozen request prefix. A tool description or agent prompt is fixed when a session is created,
so changes apply to new sessions only. The bound tool list must be computed at construction and never change
mid-session.

1. **Tolerant gather by default** (`kernels.py`). Bind a built-in `safe(call)` and a `gather_safe(*calls)` into every
   kernel. `gather_safe` returns the error string in place of a failed result. Rewrite the description to lead with
   `gather_safe` for any batch with unconfirmed paths, and keep plain `gather` for when the agent wants fail-fast
   behavior. Target: inner-error aborts drop from 346 toward the ~13 that remain even with a hand-written wrapper.
2. **Index `last_outputs` by call number** (`kernels.py:_keep_outputs`). Store it as a list where index = call number,
   with `None` for failed or not-kept calls, so `last_outputs[3]`, slicing and loops all work. The error footer should
   print one concrete example, e.g. `print(last_outputs[3][:2000])`.
3. **Make clipping recoverable** (`kernels.py:_cell`, result composition).
   - When stdout exceeds the cap, keep the full stdout in the kernel as `last_stdout`, within the `MAX_KEPT_CHARS`
     budget, and say so in the clip notice so the agent can slice it instead of re-running.
   - Clip head and tail rather than head only, if `clip()` does not already.
   - When a single `print` is over about 10k characters, add a one-line hint to print excerpts or use `re`/`splitlines`
     filters.
4. **Better parse errors.** Report line, column and the offending source line from Monty's error, if it exposes them;
   otherwise locate the line with a parse of our own. For the three common causes, append a short hint: unbalanced
   bracket; `;` before `for`/`if`; "this is Python, not JavaScript or shell".
5. **A precise description** (`tools/code.py`).
   - List the tools actually bound for this agent, computed once at construction, and state that `write` and `edit`
     work inside cells.
   - List what is not bound: control tools, `session`, `message_session`, `browser_exec`, `code`.
   - List the available modules (`asyncio`, `json`, `re`, `math`, … — the exact allowlist must be verified against
     pydantic-monty 1.1.0). Note the known gaps: no `glob` or `tomllib`, no `gather` keyword arguments.
   - Note that `glob` returns one newline-separated string.
   - Trim the sharing and kernel_id text that few calls need.
6. **Prompt for batching** (agent prompts for build, scout, quick and orchestrate). Add one line: "three or more
   independent reads or searches → one `code` cell with `gather_safe`, printing only what you need". Scout's tool set
   is already mostly read-only inner tools, so it gains the most.
7. **Polling inside cells.** One cell ran 552 s, looping `bash_output` with `asyncio.sleep(10)`. Document in the
   description that long jobs belong to `bash(background=true)` outside a cell. Optionally cap the number of `sleep`
   calls in a cell.
8. **Docs.** Fix the stale "session trees share a default kernel" sentence in `docs/agents.md:340-345`: sharing needs
   an explicit `kernel_id`. Update `docs/tools.md` for items 1–5.
9. **Measure again.** Check in the analysis queries as a read-only script (`scripts/code-usage-report`, read-only
   SQLite against `$NEXUS10_HOME`). Rerun it two weeks after landing and compare: error rate, aborts on inner errors,
   `last_outputs` errors, clipped-stdout rate, output share of bytes, and direct-call runs.

## Order and checks

Items 1, 2 and 3 are kernel changes with tests in `nexus-core/tests/test_kernels.py`, covering gather_safe, list
`last_outputs`, `last_stdout` and parse-error location. Item 4 depends on what Monty's errors expose; check that
first. Items 5 and 6 are prompt text and should land together after 1–3, so the description matches behavior. Then
come 8 and 9. Gate: `nexus check`.

## Open decisions

- Should plain `asyncio.gather` itself become tolerant (failed calls return an error string), instead of adding
  `gather_safe`? That is simpler for models but hides failures from code that expects fail-fast behavior.
- Should `code` become the recommended default for scout's discovery, or stay one option among several?
