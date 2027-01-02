# 99. Harness reliability: what past sessions lose time to

**Status: landed on `main` 2027-01-01, not released; measure after a week of use** (user, 2027-01-01: build all ten
items; the retry rule below approved).

Read-only study of `~/.nexus/nexus.db`, 2026-12-15 to 2027-01-01 unless stated. In 98 delegating root sessions
something ran for 263 h; for 187 h (71%) only sub agents ran. Much of the avoidable loss is in the harness: where sub
agents start, how they wait and how they recover. Builds on [81](complete/81-session-outcomes.md) and
[89](complete/89-token-efficiency.md).

## Items

| # | Item | Baseline | State |
| --- | --- | --- | --- |
| 1 | `session` takes a `directory`, so a builder starts in its worktree | 463 edits refused as outside the workspace in 333 sessions, 412 aimed at a worktree | on `main` |
| 2 | Rate-limit hold: a root that hits a 429 keeps sub agent reports and resumes once at the reset | 27 failed Opus root turns in 10 days; one wait of 4.3 h until the user typed "continue" | on `main`, with Rune's notice |
| 3 | `quick` may take 40 steps instead of 20 | 119 of 269 turns (44%) ended on the cap | on `main` |
| 4 | `bash_output` can wait for the exit or for a text | 1,685 of 2,223 waits woke early; ~45 h of commands contained a `sleep` | on `main` |
| 5 | A sub agent's step is requested again when its stream breaks; 520/524 are retryable | 66 read timeouts (42 on 2026-12-22); the next request completed in 54 | on `main`, both clients |
| 6 | Assignments name the check that would fail | 16 of 26 defective or short results in 120 sampled follow-ups: missing or misdirected check | prompt changed |
| 7 | Small work is done directly | scout's judgement: at least 10 of 14 small delegated requests needed no sub agent | prompt changed |
| 8 | Requirements settled before launch | 38 of 120 sampled follow-ups changed or added requirements | prompt changed |
| 9 | No ending with requested work left over | 26 of 55 "continue" messages since 2026-12-08 followed a completed turn | prompt changed |
| 10 | Say what to restart; Rune warns when the app itself is old | about half of 10 reviewed "I can't see it" cases (partial review) | on `main`; banner seen in a headless render of the real binary, not in a live window |

Items 1–5 were checked directly against the database and code; 6–8 rest on a scout's reading of samples.

## Decisions

- **Retry after partial output (user, 2027-01-01).** Replaces "never auto-retry after stream output" in
  [81](complete/81-session-outcomes.md) §A1 for one case: a **sub agent** whose provider stream breaks may have that step's
  request sent again, on the **same model**, a bounded number of times. The partial response is discarded with a visible
  notice. Tools run only after a complete response, so nothing has to be undone. Roots keep the old rule.
- The workspace guard and exact `patch` matching stay as they are.
- New tool options and prompts reach new sessions only; running sessions keep their frozen definitions.

## Order

Items 1, 4 and 5 are independent and are built in parallel. Item 2 follows, because it shares the turn and child-report
code with 1 and 5. Item 10 is in `nexus-rune`.

## Found on the way (not in scope yet)

- Commands that Core runs inherit a soft limit of 256 open files. `cargo test -p nx-server` then fails 32 of 51 tests
  for no reason of its own and passes with `ulimit -n 8192` (2027-01-01). Core could raise the soft limit for the
  commands it starts.

## Measure afterwards

At least one week after release, same queries: refused edits per builder session, share of `quick` turns on the cap,
early wakes and `sleep` hours, failed turns by class and time to the next completed request, and "continue" after a
completed turn.
