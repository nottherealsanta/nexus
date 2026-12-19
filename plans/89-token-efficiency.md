# 89 — Token efficiency without losing quality

**Status: planning** (user request 2026-12-19). Nothing is implemented. This file replaces
`70-subagents-across-handoff.md` (now §6 here, decisions kept) and takes over the token items from
[09 §9.5](09-backlog.md) and the deferred item 9 of [74](complete/74-tool-usage-improvements.md). Trials of any default
change use the harness in [75](75-harness-lab.md).

Goal: spend fewer tokens on context that does not help solve the task, with no measurable loss of task success.
Every change keeps the rules in `AGENTS.md`: one timeline equals model context, clipping is announced, canonical context
is never rewritten in place, and the request prefix is not changed mid-session.

## 1. Baseline (week 2026-12-12 → 19, `~/.nexus/nexus.db`, read-only)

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

## 3. Bounded forks, used more; build launches quick and scout

Decisions (user, 2026-12-19): forks should be used more, through guidance; only `build` forks; `build` may also
launch `quick` and `scout`. That makes two levels below the orchestrator:

```mermaid
flowchart TD
  O[orchestrate] -->|session| B[build]
  O -->|session| S1[scout / quick]
  B -->|fork, max 16 steps| F[fork of build]
  B -->|session| S2[quick / scout]
```

1. **Step cap on forks.** Add `max_steps` to `fork` (default and maximum **16**). At the cap the fork gets one final
   "report now" turn without tools and returns its answer. Code: fork dispatch in `runtime.py` (~3714–3804), the
   `fork` tool schema.
2. **Report length: guidance plus a small cap.** The fork task message asks for a dense report (findings, paths,
   line numbers, the decisive output lines; no raw dumps). A fork report is clipped at **4,000 chars** with the usual
   clip notice (`_child_report`, ~1884–1906; `CHILD_RESULT_CHARS` 30,000 stays for named children).
3. **Only `build` forks.** No change to `orchestrate.md` (it keeps `session`, not `fork`).
4. **`build` launches `quick` and `scout`.** Add `session` (and `message_session`) to `build.md` `control:`, limited
   to the agents `quick` and `scout`. Core today refuses any launch from a child; change that rule to: a child may
   launch only if its agent grants `session`, only agents on its allowlist, and the launched child can launch nothing
   (depth limit 2 below the root; forks and quick/scout children launch nothing). Report routing, interrupts,
   archive and the session tree must work one level deeper: check `_notify`, `Store.children`, recovery and the
   inspector. Clients: the session tree, child cards and the rail must render a grandchild; mock scenario and
   screenshots in TUI and Rune (parity).
5. **When to fork vs `quick` vs `scout`** — guidance in `build.md`, the `fork` and `session` tool descriptions:
   - **fork** when the work needs what you already know (files read, the bug, the plan) and is a short exploration:
     try a direction, check a hypothesis, look through several files whose raw content you will not need again. It
     shares your cache, so it starts cheap; you keep only its report.
   - **quick** when the task is self-contained and can be said in a few lines without your context: run the tests
     or a build and report failures, run a batch of `code` cells (on your kernel, §4.5), a mechanical edit.
   - **scout** for read-only discovery across an unfamiliar area where you need paths, quotes and facts.
   - **inline** only for a single small read or command whose output you will use directly.
   - Ask every child for a dense report; never paste its report back into a long reply.
6. **Fork cache check.** Record per fork the cached share of its first request; warn in diagnostics when it is under
   90% (prefix drift).

Acceptance: forks stop at 16 steps with a report; a fork report over 4,000 chars is clipped with a notice; parent
context after a forked exploration grows by the report only; build can launch quick and scout, and nothing below them
can launch; first-request cache share ≥ 95% in a fixture test of the prefix bytes; both clients show a grandchild.

## 4. Bash and code output

1. **Run noisy commands in a `quick` child.** Guidance for orchestrate and build (now possible, §3.4): tests,
   builds, `nexus check`, log digging go to a `quick` child that returns failures, counts and the decisive lines.
2. **Test/build output filter in `bash`.** Detect test and build runs (cargo, pytest, npm/pnpm test, `nexus check`,
   `uv run pytest`, make) and, above ~4k chars, return failures, error blocks with a few lines of context, summary
   lines and the tail. The full output goes into the existing tree-scoped job store and is retrievable with
   `bash_output` (offset), announced in the result: `[filtered 41,200 → 3,900 chars; full output: bash_output job=… ]`.
   Expected saving: 70–85% of test output. Code: `tools/bash.py` (126–139), `tools/base.py` (`clip`, 20, 93–99).
   Cargo progress folding from 74 stays.
3. **Lower the default bash cap** from 30,000 to ~12,000 chars, head + tail with the middle stored, same retrieval.
4. **`code` prints conclusions.** Mean `code` result is 11.3k chars. Tool description and prompts: filter in the cell
   and print only what the decision needs; lower the default clip to ~10k (clipped stdout stays retrievable as
   `last_stdout`, as today).
5. **`quick` on the same kernel.** Already possible: a waited-on child can pass the parent's `kernel_id` and works on
   the same namespace (`tools/code.py:15–32`, `kernels.py:184–203,307–327`, `docs/tools.md:1197–1201`). Make it
   easy: a `session(..., share_kernel=true)` option that passes the caller's kernel (waited children only, as
   today), and orchestrator guidance to hand heavy cells to such a child. Allow waited forks to borrow too (refused
   today). Coordinate with [73](73-code-shared-tree-data.md).
6. **Bash guidance in the `bash` tool description** (user, 2026-12-19): use `read`/`grep` instead of
   `head`/`sed -n`/`cat` for files (`read` pages cleanly); `git diff --stat` before a full diff, then diff single files;
   quiet flags for tests and builds (`-q`, `--quiet`, `| tail` only after a filter); send long test runs to `quick`.

Acceptance: filtered results always say what was cut and how to get it; a failing test's message and location are
kept in every fixture; re-measure shows bash weighted tokens down ≥ 40%.

## 5. Session length: checkpoint handoff for children

**What a handoff is.** Core asks the model for a structured summary (goal, state, decisions, files and commands, open
questions, next steps), starts a **new session** whose first message is that summary, and links the two
(`continued_from` / `continued_to`). The old session stays as recorded; the new one starts at ~10–20k tokens instead
of hundreds of thousands. It is visible: both clients show the handoff message and can open the original. Today it
happens manually, or automatically for **root** sessions at 80% of the window.

**Proposal.** Extend automatic handoff to child sessions (build mainly), at a lower threshold:

1. Config `[context] child_handoff_tokens` (proposed default **350k**) and `child_handoff_percent` (proposed 60);
   whichever comes first, checked after a completed step that ends a tool round, not mid-call.
2. The child's continuation keeps its identity for the parent: same parent route, `message_session` reaches it,
   its report goes to the parent once (needs §6's lineage and routing).
3. The parent sees one short line in the child's card, not a new launch.

Threshold reasoning: in the top 20 builds, the 50% point of the session was at 180k–380k context and the end at
250k–730k. A handoff at 350k removes the most expensive tail (late steps at 400k–730k each) while letting most
sessions finish without one; no degradation was measured before 730k, so this is a cost choice, not a quality one.
DeepSeek's 1M window makes 150k too early (user, 2026-12-19). Root sessions stay at 80% unless trials say otherwise.
Expected saving: with context growing steadily, a session's second half carries about two-thirds of its tokens; after a
handoff at 350k those steps restart near 20k, so the top sessions would cost roughly half (estimate; measure in 75).

Risks: summaries lose detail (mitigate with §6 roster, Core-written facts as in [77](77-task-continuity.md), and the
old session remains readable); the handoff request itself costs one large call.

## 6. Sub agents survive a handoff (was plan 70)

Needed before orchestrators or children hand off automatically. Unchanged from plan 70 (2026-12-08):

**Why.** At handoff an orchestrator loses its children: the summary may drop them; `message_session` accepts only
`child.parent_id == parent_id` (`runtime.py:3589–3591`); background reports route through the in-memory `notify` map
to the old session (`runtime.py:404–405, 3698–3708`). After a daemon restart `notify`/`inboxes` are gone too
(`recovery.py:147–162`). Idea taken from OpenCode's `<subagents>` block at compaction
(`references/opencode` `packages/core/src/session/compaction-subagents.ts:13–107`).

- **A. Core-written roster** appended to the new session's first message (same message, prefix untouched): every
  running child, child with an undelivered report, or failed/interrupted child; then up to 10 recent idle ones; 20
  rows at most with "and N more". Row: ID, agent, title, state, `_child_size` line (one query for all rows).
- **B. Continuation inherits the children:** `message_session` accepts children of any session in the
  `continued_from` chain; at handoff `notify` entries move to the new session; later reports go to the newest
  continuation. `parent_id`/`parent_call_id` are never rewritten.
- **C.** One line in `HANDOFF_INSTRUCTION` (`oneshot.py:34–49`): name the sub agents open work depends on, by ID.
- **D. Durable report routes:** store pending child → parent routes and rebuild `notify` on startup.

Steps: roster builder `Runtime._child_roster` + tests (`tests/test_children.py`); roster in the handoff path + §C
(`tests/test_context_sessions.py`, manual and automatic, running and idle children); inherited ownership + notify move
(test that unrelated sessions still cannot reach them; do the move under the session lock); TUI + Rune check via a mock
handoff scenario and screenshots; durable routes; docs (`docs/api.md#handoff-titles-and-btw`, `docs/agents.md`, the
`message_session` description). Validation: `cd nexus-core && uv run pytest -q tests/test_children.py
tests/test_context_sessions.py`, then `nexus check`.

Decisions (user, 2026-12-08): ownership inherited — yes; automatic handoff with running children — proceed, reports go
to the new session; durable routes — in scope. **Open:** roster size (proposed: all active + 10 recent idle, 20 max).

## 7. Smaller levers

- **Repeated identical reads** (74 item 9): return `unchanged since your read at call N (version X)` when the earlier
  result is still in context. ~1.4% saving. The user chose to keep repeated reads on 2026-12-12; needs the user to
  reopen it.
- **Reasoning effort:** reasoning is 41% of output tokens; measure whether `build` at a lower effort keeps success on
  the 75 fixtures.
- **Code mode measurement** (from 09 §9.5): compare real-provider tasks for correctness, requests, tokens and elapsed
  time ([docs/agents.md](../docs/agents.md#choosing-code-mode)); the live `~/.nexus/agents/build.md` needs the same
  guidance as the built-in.
- **Store cache-write tokens** (versioned usage change) so cost can be priced, not just counted.
- **Per-session cost line** in the child size footer (cached / uncached / output) so the orchestrator sees what a
  child really cost.

## 8. Order

1. §4.2–4.4 and §4.6 (bash filter, caps, prompt nudges) — small, biggest tool-result win.
2. §3 (bounded forks, build launches quick/scout, fork-vs-child guidance) and §4.1/§4.5 (quick for noisy runs,
   shared kernel option).
3. §6 (sub agents survive a handoff), then §5 (child checkpoint handoff).
4. §7 as measured.

Every default change: mock tests first, then a [75](75-harness-lab.md) paired trial (success, tokens, time) before it
becomes the default; real-provider trials need the user's approval. New schemas and agent text apply to new sessions
only.

## 9. Decisions

Taken (user, 2026-12-19): forks used more through guidance; fork `max_steps` 16; report length by guidance with a
4,000-char cap; only `build` forks; `build` launches `quick` and `scout` (two levels); bash and `git diff` guidance in
the `bash` tool description.

Open:

1. Child handoff threshold: 350k tokens / 60%?
2. Bash default cap 12,000 and the test filter on by default?
3. Roster size (§6): all active + 10 recent idle, 20 max?
4. Reopen repeated-read suppression (§7)?
5. `code` default clip ~10k?
