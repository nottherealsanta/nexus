# 89 — Token efficiency without losing quality

**Status: in progress** (decisions: user, 2026-12-19, §10). Landed on `main` 2026-12-19: W1.1–W1.4 (b96028eb,
e35798da, 0119008d), W2.1–W2.4 Core (68535c9a, dbc1efac), W2.5/W2.6 scenario + client tests (pins 919ad054; no
rendering change needed), W3 guidance + `session` `share_kernel` (35c5427b), W4.1–W4.3 carry-over and child handoff
incl. mid-turn step-boundary stop (540ab918, 4358bced), W5.1 `scripts/token-usage-report` (8bc09282), W6.3 grep
per-file cap (18ced38c); W6.2 measured, not pursued; W4.4/W4.5 child-handoff scenario + `continued ×N` chain card
(pins 66c2df57); W6.1 tail handoff Core (11b5bef1) and client divider + carried sub agents listed via
`carried_to` in session JSON (fab29eca, pins 2cb90837); W5.2 mock and W5.3 small real trials (c783137d, results in
§8). The 2026-12-20 → 27 tool-result measurements, and the first round of changes in the Rust Core (Bash cap 8,000, which
replaces decision 5's 12,000; `grep` `context`; job notices without repeats), are in
[Tool output efficiency](../../docs/tool-output-efficiency.md). Next: re-measure after a week of real use of the Rust Core.
A Core started before W2.1 rejects the new `delegates:` key in `build.md`; restart it after pulling.
This file replaces
`70-subagents-across-handoff.md` (its handoff work is §7 here, now with model-chosen carry-over) and takes over the
token items from [09 §9.5](09-backlog.md) and item 9 of [74](74-tool-usage-improvements.md). Trials of a
default change use the harness in [75](75-harness-lab.md).

Goal: spend fewer tokens on context that does not help solve the task, with no measurable loss of task success.
Every change keeps the rules in `AGENTS.md`: one timeline equals model context, clipping is announced, canonical context
is never rewritten in place, and the request prefix is not changed mid-session.

## 1. Baseline (week 2026-12-12 → 19, `~/.nexus/nexus.db`, read-only)

Note: a Codex-only cost is tracked in [92](../92-codex-instructions-cache.md) — the top-level `instructions` field was not
cached and re-billed ~3–4k tokens per request; it is invisible in this baseline only because DeepSeek dominates the totals.

- **22,597 requests; 3.10B input tokens, 98.3% cached; 14.9M output** (6.2M of it reported reasoning). No cache-write
  field is stored (`store.py:150–160`, `llmhub/types.py:182–188`).
- **`build` on `opencode/deepseek-v4.1-flash`: 2.43B input (78%).** Orchestrate/Opus 230M, build/Sonnet 206M,
  scout/GPT-6 Luna 76M.
- Context per request (DeepSeek): median 141k, p90 344k, max 730k. Sessions: median 35 requests, p90 155, max 490.
- **Top 10 sessions (all `build`, 283–490 steps) ≈ 980M tokens, ~30% of the week.** Context grows roughly linearly per
  step, so a session's cost grows with the square of its length. The top 20 builds reached 250k–730k; 19 completed.
  Tool-error rate was *lower* in their second halves (0.54% vs 0.90%), so no quality cliff was seen; `git diff` calls
  rose 27 → 91 between halves.
- **Tool results: 65.2M chars (~16.3M tokens) entered context; weighted by later re-sends ≈ 1.28B token-equivalents,
  ~41% of input** (chars/4 heuristic):

  | Tool | Results | Mean / p90 / max chars | Weighted tokens |
  | --- | ---: | --- | ---: |
  | bash | 13,655 | 2,887 / 8,291 / 30,152 | 918M |
  | read | 2,794 | 2,818 / 8,687 / 29,996 | 201M |
  | code | 1,330 | 11,311 / 21,147 / 25,007 | 119M |
  | others | | | < 15M each |

- 1,102 results carried a clip marker; 123 hit ~30k (mostly `cargo test … | tail`, log dumps). Test/build commands
  (`cargo test`, `pytest`, npm, `nexus check`, `uv run`): 1,599 results, 2.48M chars; a "failures + summary lines +
  last 3 lines" filter keeps 30% overall and 16% of the ten largest.
- Shell reads instead of `read`: `head -` 4,209, `sed -n` 2,797, `cat` 1,384 (overlapping, not all waste); `git diff`
  582. Repeated identical `read`s: 506 extra calls, ~43M weighted tokens (~1.4%).
- Forks: 1 ordinary fork + 2 BTW forks. The ordinary fork's first request was **97.5% cached** (121k of 124k), later
  requests 95.6%; 6 steps cost 785k input for a 1,322-char report.
- Handoffs: 1 root handoff in the week. Auto handoff is root-only at 80% of the window
  (`runtime.py:3056–3116`, `config.py:35,80`); DeepSeek/Sonnet/Opus windows are 1M (models.dev), so it fires at 800k
  and children never hand off.
- First-request size (prefix + assignment): quick ~7.0k, scout ~5.8k, build ~10.4k tokens.

Re-measure with the same queries after each step lands (`scripts/tool-usage-report`, `scripts/code-usage-report`).

## 2. How the costs work (decisions rest on this)

- A result entering context at step *k* is re-sent on every later step. Cached input is much cheaper than uncached,
  but not free, and it is still most of the bill here because almost all input is cached.
- **Removing old results in place breaks the prompt cache** (every request after the edit is a cache miss from that
  point) and the one-timeline rule. So context only shrinks at a visible boundary: a handoff to a new session.
- **Fork vs inline exploration.** A fork shares the parent's cached prefix, so its steps cost about what the same steps
  would cost in the parent. The difference is afterwards: inline, every tool result stays in the parent forever; with
  a fork, only the short report does. So a fork is cheaper than exploring inline whenever its results are larger
  than its report and the parent has more steps left, which is almost always. The one fork this week returned 1.3k
  chars after six steps of exploration.
- **Fork vs `quick`/`scout` child.** A fresh child starts at ~6–7k tokens, not the parent's 100k+, and can run on a
  cheaper model, but needs a written assignment and lacks the parent's context. Rule of thumb: fork when the work
  needs what the parent already knows and takes a few steps; fresh child when it is self-contained or long.

## 3. Shape of the work

```mermaid
flowchart TD
  A[W1 Tool output: bash, code, read] --> M[W5 Measure + trial]
  B[W2 Delegation: build forks, launches quick/scout] --> D[W4 Handoff: model-chosen carry, child handoff]
  C[W3 Guidance: tool descriptions + agent prompts] --> M
  B --> C
  D --> M
```

W1 and W2 are independent (different files) and can run in parallel worktrees. W3 lands after W2 (it names tools W2
creates). W4 needs W2's durable routes. Every step is Core-first with tests; client work is only in W2.6 and W4.5.
Tool descriptions and agent prompts are frozen into a session's snapshot (`runtime.py:1339–1393`), so all of this
applies to **new sessions only**; existing sessions keep their definitions.

## 4. W1 — Tool output

### W1.1 Kernel output store (Core, `kernels.py`)

Decision: large bash and code outputs are kept **as a variable in the session's `code` kernel** so the model can search
them with Python string operations instead of re-running or paging.

- New `Kernels.store_output(root, key, text) -> StoredRef | None`. Takes the session's kernel lock, creates the kernel
  lazily if needed (`select()`, `kernels.py:184–203`), restores the worker, assigns `outputs[key] = text` (a plain
  `dict` in the namespace, created on first use), checkpoints, releases. Reuses the internal `worker.feed_run()` path
  that already sets `last_stdout`/`last_outputs` (`kernels.py:582–605`).
- Keys: `"bash:<call_id>"` and `"code:In[<n>]"`; also `outputs["bash:last"]` / `outputs["code:last"]` aliases.
- Bounds: one entry ≤ 1,000,000 chars (same as the bash job store, `bash_jobs.py:33–36`); total store ≤ 3,000,000
  chars per kernel, oldest entries evicted first; respects the 64 MiB Monty memory limit and the 10 s feed limit
  (`kernels.py:35–40`). Eviction deletes the key; a later lookup fails with a normal `KeyError`.
- Lock wait ≤ 2 s (a cell may be running in a parallel call). On timeout, no kernel error, or when the agent has no
  `code` tool: return `None`, and the caller falls back to the existing `bash_output` archive.
- Tests (`tests/test_kernels.py`): store and read back from a later cell; aliases; eviction order and total bound;
  lock timeout fallback; lazy creation; works for a child that borrows the parent kernel (the store goes to the
  kernel that would run the session's own cells, not the borrowed one, unless the child is on a shared kernel by
  design — then it goes to the shared kernel; test both).

### W1.2 Bash: own cap, test/build filter, stored output (Core, `tools/bash.py`)

- **Bash-only cap 12,000 chars** (head + tail via `clip(limit=12_000)`); the shared `MAX_OUTPUT_CHARS` (30,000,
  `base.py:20`) stays for every other tool.
- **Test/build filter, on by default.** Recognize the command (first word after `cd … &&`, `uv run`, `npx`, env
  assignments): `cargo test|build|check|clippy|nextest`, `pytest`, `python -m pytest`, `npm|pnpm|yarn test|run build`,
  `vitest`, `jest`, `go test`, `make`, `nexus check`, `scripts/nexus check`, `tsc`. When output > 4,000 chars, keep:
  failure and error blocks (lines matching `error`, `FAILED`, `failed`, `panicked`, `Traceback`, `assert`, `E `, `---- `
  test headers) with 3 lines before and 8 after, merged; summary lines (`test result:`, `N passed`, `Tests:`,
  `warning: N warnings`, exit status); the last 20 lines. Order kept, gaps shown as `… [n lines omitted]`. Cargo
  progress folding (`bash.py:64–70`) runs first. If nothing matches, fall back to head + tail clip.
- **Store the full output** whenever the shown text differs from the raw text (filtered, folded or clipped): first
  `Kernels.store_output("bash:<call_id>")`, and always the existing `bash_output` archive (`bash.py:115–139`,
  `runtime.py:3314–3333`). The result ends with one notice line:
  `[filtered 41,200 → 3,900 chars; full output in code as outputs["bash:call_17"] (also bash_output job=… offset=0)]`
  or, without a kernel, `[… full output: bash_output(job_id=…, offset=0)]`.
- `capture=True` callers inside `code` get the raw text (unchanged).
- Tests (new `tests/test_bash_output.py`): cargo/pytest/npm fixtures from real logs (failing test name, message and
  `file:line` always kept); a passing run collapses to summary + tail; non-test command → plain 12k clip; notice
  text and the stored value equal the raw output; fallback when no code tool.

### W1.3 Code output: 10k and stored (Core, `kernels.py`, `tools/code.py`)

- Lower the printed-stdout clip from 20k to **10,000** (5k head + 5k tail) and the final result clip to 12,000
  (`kernels.py:582–605, 633`). Move the `last_stdout` threshold to the same 10,000 so nothing between 10k and 20k is
  clipped without being kept.
- Full stdout above the clip goes to `outputs["code:In[n]"]` (W1.1); `last_stdout` stays as an alias for
  compatibility. Notice: `[stdout 48,000 → 10,000 chars; full text in outputs["code:In[7]"] and last_stdout]`.
- Tests: `tests/test_kernels.py` — 10k boundary, 10–20k now retained, alias, notice.

### W1.4 Repeated identical reads return a short line (Core, runtime wrapper around `read`)

Decision: on (user, 2026-12-19; reverses the 2026-12-12 "keep repeated reads").

- `read` has no view of the conversation (`tools/base.py:44–53`), so the check runs in the runtime's tool dispatch
  (`runtime.py` near the tool executor, ~3448–3472), which has the session's live messages.
- Condition: an earlier `read` result **in this session's live model context** with the same canonical path, the same
  `[version …]` (whole-file SHA-256 prefix, `read.py:25–27, 59–72`) and the same normalized `offset`/`limit`, and
  the earlier result was not an error, not clipped and not an image. The file is read and hashed as usual first;
  only the body is replaced by:
  `[version a1b2c3] unchanged since your read at call call_42; content omitted (same lines 1–400 of 920)`.
- Any doubt (different range, version differs, earlier result clipped, after handoff in the new session, earlier
  message removed by anything) → full content. Forks: the inherited context counts as live context.
- Tests (`tests/test_tools.py` or new `tests/test_read_repeat.py`): same read twice → short line; file edited → full;
  other range → full; fork after parent read → short line; new session after handoff → full.

### W1 validation

`cd nexus-core && uv run pytest -q tests/test_kernels.py tests/test_bash_jobs.py tests/test_bash_output.py
tests/test_tools.py tests/test_snapshot.py`, then `nexus check`. Docs: `docs/tools.md` (bash cap, filter, notices,
`outputs`, code clip, repeated reads).

## 5. W2 — Delegation: build forks and launches quick/scout

Decisions (user, 2026-12-19): forks used more (guidance); only `build` forks; `build` launches `quick` and `scout`; at
most two levels below the root; a fork runs at most 16 steps; fork report ≤ 4,000 chars.

```mermaid
flowchart TD
  O[root: orchestrate or build] -->|session| B[build child]
  O -->|session| S1[scout / quick]
  B -->|fork ≤ 16 steps| F[fork]
  B -->|session| S2[quick / scout]
  F -.-x|nothing| X[ ]
  S2 -.-x|nothing| X
```

### W2.1 Per-agent delegate allowlist (Core, `agents.py`, `builtin_agents/*.md`)

- New frontmatter key `delegates: [quick, scout]` (list of agent names). Default when `session` is granted: the
  global `DELEGATES` (`agents.py:55–69`). `message_session` stays derived from `session` (not a `control:` value).
- `build.md`: `control: [fork, session, automation]`, `delegates: [quick, scout]`. `orchestrate.md`: unchanged
  (`session`, default delegates). `quick.md`, `scout.md`: no control.
- `_session_spec`'s `agent` enum is built from `AgentSet.delegates(agent)` filtered by the allowlist
  (`runtime.py:1328–1369`), not every mode-eligible agent.
- Tests (`tests/test_agents.py`): parse, default, unknown name rejected at load with a clear error.

### W2.2 Depth rule (Core, `runtime.py`)

- Depth = number of `parent_id` hops to the root (forks count). Control tools are exposed when depth 0, **or** depth 1
  and the agent grants them (`enabled_tool_names`, `runtime.py:1021–1069, 1080–1083`). Depth ≥ 2 and forks get no
  `session`/`fork`/`message_session`. `automation` stays root-only.
- `_launch` (`runtime.py:3714–3753`) enforces the same at execution time: caller depth, its grant, and the target
  agent in its allowlist; refusal messages name the rule (`sub agents of sub agents cannot launch`, `build may launch
  quick or scout`).
- A child `build` can fork (today all children are refused). The fork is depth 2 and launches nothing.
- Tests (`tests/test_children.py`, `tests/test_fork.py`): root build → quick ok; child build → quick/scout ok, → build
  refused; grandchild → anything refused (schema and runtime); child build → fork ok; fork → anything refused.

### W2.3 Fork limits (Core, `runtime.py`, `loop.py`)

- `fork` gains `max_steps` (integer, default **16**, maximum 16). 16 is the total including the final no-tool report
  step that the loop already reserves (`loop.py:344–357, 398–409, 433–437`, `STEP_LIMIT_NOTICE`): 15 working steps +
  1 report. The existing fork call/time budgets in the fork marker (`runtime.py:190–211`) stay; the marker text is
  updated to say 16 steps and to ask for a dense report.
- Fork report cap: new `FORK_RESULT_CHARS = 4_000` in `_child_report` (`runtime.py:4046–4072`) for forks only;
  named children keep `CHILD_RESULT_CHARS = 30_000`. Clip notice as today.
- Tests (`tests/test_fork.py`): stops at 16 with a report; `max_steps=4` honored; >16 rejected; 5,000-char report
  clipped to 4,000 with notice; named child report unchanged.

### W2.4 Depth-2 plumbing (Core)

- `_session_busy` checks the whole subtree, not direct children (`runtime.py:790–804`).
- **Durable report routes** (was plan 70 §2.D): store the pending child → parent route on the child session row
  (`report_to`, `report_pending`), set at background launch, cleared at delivery; `recovery.py` rebuilds `notify` on
  startup (`runtime.py:402–405`, `recovery.py:147–162`). Store migration in `store.py`.
- Interrupt, archive, delete: already recursive (`store.py:1467–1511`, `runtime.py:4854–4869`); add tests with a
  grandchild.
- `_child_size` footer: add the subtree's total (`size: context 12% full, 30 steps; with its sub agents 2.1M tokens`)
  so a parent sees what a build child plus its quick/scout children cost (`runtime.py:4012–4044`).
- Inspector: list grandchildren in the tree (`Runtime.tree()` is already recursive; check the inspector view).
- Tests: background grandchild reports to the build child, not the root; restart with a pending grandchild still
  delivers; root interrupt cancels grandchildren; busy state.

### W2.5 Interface scenario (`interface/` repository)

- `scenarios/grandchild-subagent.json`: root orchestrate → build child (working) → quick grandchild (done, report
  delivered) and a fork (running). Validators pass (`check_manifest.py`, scenario schema).

### W2.6 Clients (TUI + Rune, parity skill)

- Child cards and child notices already render per viewed session (`nexus-tui/src/app.rs:4290–4314`,
  `render.rs:13930–13958`, `timeline.rs:953–998, 3550–3586, 4215–4227`; Rune `model.rs:840–844`,
  `resources_ui.rs:228–251`, `rows.rs:260–286, 630–659`, `app.rs:1241–1261`). Expected change: none or small; the
  work is to prove it with the new scenario, screenshots in both at the standard sizes, and fix what reads badly.
  Navigation root → child → grandchild is already tested in Rune (`tests/headless_smoke.rs:122–171`) and TUI
  (`tests/behaviour.rs` ~3460, `tests/shell.rs` ~5095); extend both with the scenario.

### W2 validation

`cd nexus-core && uv run pytest -q tests/test_children.py tests/test_fork.py tests/test_agents.py
tests/test_context_sessions.py`; recovery test file; client test suites; screenshots via the TUI and Rune screenshot
skills; `nexus check`. Docs: `docs/agents.md` (delegates, depth, fork limits), `docs/daemon.md` (session trees, durable
routes), `docs/tools.md` (fork/session schema).

## 6. W3 — Guidance (tool descriptions and agent prompts)

All text lands after W1/W2 so it describes real behavior. Short, concrete, no duplication between tool description and
prompt (tool description says how the tool behaves; the agent prompt says when to use it).

- **`bash` description** (`tools/bash.py:249–265`, user decision: guidance goes here):
  - Read files with `read`, search with `grep`/`glob`, not `cat`/`head`/`tail`/`sed -n`.
  - `git diff --stat` first, then diff the files you need; do not re-diff unchanged work.
  - Run tests and builds with quiet flags; output is filtered and the full text is kept in `outputs[...]` — search it
    in `code` instead of re-running.
  - Long test or build runs whose output you only need summarized: give them to a `quick` sub agent.
- **`code` description** (`tools/code.py:7–33`): print conclusions, not data; large bash and code outputs are in
  `outputs` (keys, aliases); filter there.
- **`fork` description** (`runtime.py:1085–1142`): what it inherits (your whole context, shared cache), limits (16
  steps, 4,000-char report), when to use it.
- **`session` description**: a fresh child does not see your context; write a complete short task; `share_kernel`
  if it should work on your variables (W3 adds the option: passes the caller's kernel to a waited child, as today's
  explicit `kernel_id` does, `tools/code.py:15–32`).
- **`build.md`**, new section *Fork, quick, scout or inline*:
  - **fork** — needs what you already know and is a short exploration: test a hypothesis, compare two approaches,
    look through several files whose raw content you will not need again. Ask for findings, paths, line numbers and
    the decisive lines.
  - **quick** — self-contained, can be said in a few lines: run the test suite and report failures, run a batch of
    `code` cells on your kernel (`share_kernel`), a mechanical edit across files.
  - **scout** — read-only discovery in an unfamiliar area: paths, quotes, facts.
  - **inline** — one small read or command whose output you use directly.
  - Keep your own context small: you pay for every result on every later step.
- **`orchestrate.md`**: tests, builds and log digging go to `quick`; builds can now use quick/scout and forks, so give
  build tasks that may be explored that way; a child's size footer now shows its subtree cost.
- **`quick.md`, `scout.md`**: report densely; never paste raw output longer than the decisive lines.
- Tests: `tests/test_snapshot.py` (new sessions get the new text, existing snapshots unchanged); `interface`
  manifest checks if any wording is shown in clients.

## 7. W4 — Handoff: model-chosen carry-over and child handoff

**What a handoff is.** Core asks the model for a summary (goal, state, decisions, files and commands, open questions,
next steps; `oneshot.py:34–50`), starts a new session whose first message is that summary, and links them
(`continued_from` / `continued_to`, `runtime.py:3038–3116`). The old session stays as recorded. Today: manual, or
automatic for roots at 80% of the window; children never hand off. Problems carried over from plan 70: children of the
old session are unreachable from the new one (`message_session` checks `child.parent_id == parent_id`,
`runtime.py:3806–3836`) and background reports go to the old session (in-memory `notify`).

### W4.1 The model chooses which sub agents to carry (Core, `oneshot.py`, `runtime.py`)

Decision (user, 2026-12-19): the model decides; Core does not write a fixed roster.

- The handoff request gets the candidate facts appended to `HANDOFF_INSTRUCTION`: the old session's direct children
  that are running, have an undelivered report, or are idle and were active in the last 50 steps — ID, agent, title,
  state (at most 30 rows, "and N more").
- The summary must end with one line: `Carry sub agents: ses_a, ses_b` or `Carry sub agents: none`.
- Core parses the line, keeps only IDs from the candidate list (others ignored and noted), and appends a Core-written
  block to the new session's first message (same message; prefix untouched):
  `Sub agents carried: ses_a (build, "Fix X", running) …` and `Not carried: ses_c (scout, running → interrupted)`.
- Carried children: their routes move to the new session (`notify`, durable `report_to`), and `message_session` from
  the new session reaches them (ownership walks the `continued_from` chain; `parent_id`/`parent_call_id` are never
  rewritten).
- **Not-carried running children are interrupted** at handoff (they would otherwise spend tokens reporting to a
  session nobody drives). Idle ones are untouched.
- Missing or unparsable line → carry every running child and every child with an undelivered report (safe default),
  and say so in the block.
- Tests (`tests/test_context_sessions.py`, `tests/test_children.py`): carry subset; invalid ID ignored; none; missing
  line default; interrupted not-carried; carried child's report reaches the new session once; new session can
  `message_session` a carried child and not an unrelated one; race of a child finishing during handoff (under the
  session lock).

### W4.2 Child sessions hand off (Core, `runtime.py`)

Decision (user, 2026-12-19): a child hands off at **350,000 input tokens or 60% of its model's window**, whichever is
first. Config `[context] child_handoff_tokens = 350000`, `child_handoff_percent = 60` (`config.py:35,80`). Roots stay
at `handoff_percent = 80`. Forks never hand off (16-step cap).

- Check point: after a step's tool results are appended and before the next request (not mid-call), using the last
  request's `input_tokens`. The root-only gate in `_auto_handoff` and `handoff()` (`runtime.py:3056–3116`) is lifted for
  depth-1 and depth-2 named children.
- The continuation keeps the child's place: same `parent_id`, `continued_from` = old child, `parent_call_id` null;
  the logical child is the head of the chain. Its first message is the summary + W4.1 block; Core then starts its next
  turn with `Continue the task from the handoff above.` so the work does not stop.
- **One report:** the old child ends in state `handed_off` and produces no report; the parent route (in memory and
  durable) moves to the continuation. A waited launch (`wait=true`) keeps awaiting and resolves with the continuation's
  report. `message_session` and the parent's child card resolve an ID through `continued_to` to the newest session
  (avoid relying on `parent_call_id`; `_child_for_call` returns the first match).
- The child's own sub agents are carried by W4.1, the same as for a root.
- Nothing new enters the parent's context; the parent's card shows the chain (W4.5).
- Tests: threshold by tokens and by percent; continuation continues; parent gets exactly one report (wait and
  background); `message_session` with the original ID reaches the continuation; restart during a child handoff;
  fork never hands off.

### W4.3 Handoff instruction wording

Add to `HANDOFF_INSTRUCTION`: keep exact paths, commands and IDs; say which checks passed and what is unverified;
end with the carry line. Test the parse on real summary samples.

### W4.4 Interface scenario

`scenarios/child-handoff.json`: build child handed off once (old + continuation), carried quick grandchild, one
not-carried interrupted scout.

### W4.5 Clients (TUI + Rune, parity)

- The parent's child card shows the newest session of the chain with `continued ×1`; opening it opens the newest;
  the handoff message (summary + carried block) renders in the continuation's timeline in both clients.
- Screenshots in both with W4.4; extend the nested-navigation tests.

### W4 validation

`cd nexus-core && uv run pytest -q tests/test_context_sessions.py tests/test_children.py tests/test_fork.py` plus
recovery tests; client suites and screenshots; `nexus check`. Docs: `docs/api.md#handoff-titles-and-btw`,
`docs/agents.md` (children across a handoff, child handoff), `docs/daemon.md`.

## 8. W5 — Measure and trial

1. **Baseline script.** Turn this plan's SQL into `scripts/token-usage-report` (read-only, `sqlite3 -readonly`): §1's
   tables, weighted tool cost by tool, fork cache share, handoffs, top sessions. Rerun after each W lands, on
   comparable weeks.
2. **Mock trials first** ([75](75-harness-lab.md) runner): fixtures for a failing cargo test, a long pytest log, a
   repeated read, a forked exploration, a child crossing 350k. Pass = same outcome as before, fewer input tokens.
3. **Real-provider trial** of the new defaults on 75's paired cases — needs the user's approval and a cost ceiling
   first. Report success, input/cached/output tokens, time, per verified solve.
4. **Targets:** bash weighted tokens − 40%; code − 30%; top-10 session tokens − 30%; no drop in task success.

**Results 2026-12-19** (runner `eval/run_trials.py`, `eval/README.md`; before = c81a73c7 in a detached worktree
`~/repos/nexus-p89-baseline`, after = main). Mock (input tokens are a chars heuristic, no cache): cargo-test-fail
10,177 → 6,611 (−35%), pytest-long-log 8,215 → 6,702 (−18%), repeat-read 49,546 → 28,464 (−43%), fork-explore
12,649 → 8,676 (−31%), all outcomes identical; child-handoff not scriptable (Core disables child handoff for mock
models; baseline predates it). Real, user-approved, `opencode/deepseek-v4.1-flash`, ≈ $0.09 total of a $5 ceiling,
input tokens summed over 3 reps: heavy-cargo 270k → 233k (−14%, 3/3 pass both), heavy-pytest 280k → 306k (+9%, 3/3
both; "after" makes 1–3 more requests reading files with `read` instead of one `cat`), heavy-explore 450k → 322k
(−28%, 1/3 pass both); three small cases +2–9% from the longer descriptions (~750 tokens per request). No drop in
task success. These tasks are 5–17 requests, too short for the re-send savings the plan targets; the decisive check
is `scripts/token-usage-report` on a real week after the 2026-12-19 Core restart, against §1. Found while running:
with an ancestor `.cargo/config.toml` `build-dir` (plan 36 shared builds), a copy that preserves source mtimes
(`cp -p`, `rsync -a`, restored snapshots) can reuse another checkout's artifact and report stale results; normal
`git checkout` writes fresh mtimes. Not changed; reported to the user.

## 8a. Ideas taken from omp (`~/repos/oh-my-pi`, 19.8.3; user selection 2026-12-19)

Scout survey of omp's context-saving features. Selected by the user: the three below. Rejected: in-place pruning
or blanking of old tool results (`packages/agent/src/compaction/pruning.ts:38–107`; breaks one timeline and the
prompt cache), dropping replayed reasoning blocks (Claude signs thinking), hashline edits (our `edit` already takes
`version` + line ranges), tool-description stripping, cross-worktree prompt block ordering, child-output artifacts,
snapcompact bitmap history.

### W6.1 Handoff that keeps a recent tail (after W4)

- omp compacts at an announced boundary keeping a recent tail verbatim (`docs/compaction.md:92–124, 558–573`), and
  starts the summary speculatively in the background when context is within `clamp(threshold × 0.125, 8,192,
  32,000)` tokens of the threshold, committing it when the threshold is crossed (`docs/compaction.md:561`).
- For us: a handoff's new session starts with the summary **plus the last few complete turns of the old session
  verbatim** (whole user/assistant/tool exchanges, never a split tool call/result pair), bounded by tokens, so the
  model does not lose the exact state it was in. Still a new session at a visible boundary; the old one is unchanged.
- Speculative summary: for automatic handoffs, start the summary request in the background in the lead band and use
  it if the threshold is crossed with nothing material since (else re-summarize the delta or redo it).
- **Decided (user, 2026-12-19):** tail = up to 3 complete turns or 20k tokens, whichever is smaller; shown as
  ordinary messages under a `Carried from ses_… (last N turns)` divider, so the timeline still equals model context;
  **no speculative summary** (summarize only at the threshold).

### W6.2 Read shaping (measure first)

- omp's open-ended read defaults to 300 lines and offers a syntax-aware summary of code files (guarded at 2 MiB /
  20,000 lines; `docs/tools/read.md:126–130`, `packages/coding-agent/src/tools/read-summary.ts:20–62`). Ours:
  `DEFAULT_LIMIT = 2000` lines, 30,000 chars (`tools/read.py:19`); `read` was ~201M weighted tokens (6.5%).
- Step 1: extend `scripts/token-usage-report` to split `read` cost by whether the call gave `limit`, and by result
  size (≤ 400 lines vs more), to see what a lower default would save.
- Step 2 (if worth it): open-ended default 500 lines with the existing continuation footer; optional
  `outline=true` (Python/Rust/TS/JS: top-level and class/impl members with line numbers) for large code files.
- **Measured 2026-12-19 (week 12–19, read-only):** 2,794 reads, 200.7M weighted tokens. Open-ended reads 54%
  (108.7M); results ≤ 300 rows 52%, 301–500 rows 28%, 501–1,000 rows 20%, none above 1,000; 34 results hit the
  30,000-char clip (35.1M, 17%). Of 28 open-ended reads over 500 rows, 16 were followed by an offset read of the
  same file (.py 12, .rs 4). A 500-line default would save ~6.4M weighted tokens (0.2% of input), 300 lines ~17.2M
  (0.55%) before the extra follow-up reads. **Not pursued**: too small for the risk of more paging. Revisit an
  outline mode only if large-file reads grow.

### W6.3 Grep shaping

- omp caps multi-file grep at 10 matches per file (single file 50) and pages at 20 files
  (`packages/coding-agent/src/tools/grep.ts:79–98`). Ours: one global `max_matches` (default/max in `tools/grep.py:28`).
- Add a per-file cap for multi-file content searches (10 per file, announced: `… n more matches in this file`),
  unchanged for single-file searches and `output=files|count`. Low payoff (grep < 15M weighted tokens), low cost.

## 9. Smaller levers (not scheduled)

- **Reasoning effort:** reasoning is 41% of output tokens; test `build` at a lower effort on 75's cases.
- **Code mode measurement** (from 09 §9.5): compare real-provider tasks for correctness, requests, tokens and elapsed
  time ([docs/agents.md](../../docs/agents.md#choosing-code-mode)); the live `~/.nexus/agents/build.md` needs the same
  guidance as the built-in.
- **Store cache-write tokens** (versioned usage change) so cost can be priced, not just counted.
- **Fork cache check:** record each fork's first-request cached share; diagnostic warning under 90% (prefix drift).

## 10. Decisions

User, 2026-12-19:

1. Forks used more, through guidance; only `build` forks; fork `max_steps` 16 (Core: total including the final
   report step); fork report by guidance plus a 4,000-char cap.
2. `build` launches `quick` and `scout`; two levels below the root; nothing below them launches.
3. Bash and `git diff` guidance in the `bash` tool description.
4. Child handoff at 350k tokens or 60% of the window.
5. Bash cap 12,000 and the test/build filter on by default; large bash output stored as a kernel variable.
6. Code output capped like bash (10k shown) and stored as a kernel variable.
7. At handoff the model decides which sub agents are carried.
8. Repeated identical reads return a short line.
9. From omp: add a handoff that keeps a recent tail (with a speculative summary), read shaping after measuring,
   and a per-file grep cap (§8a). Not taken: in-place pruning, reasoning dropping, the other omp ideas listed there.

Orchestrator choices made while planning (change on request): `outputs[...]` dict with `bash:`/`code:` keys and 3M
char bound; filter threshold 4k; not-carried running children are interrupted; missing carry line carries all running
children; durable report routes are in scope (plan 70 decision 2026-12-08).
