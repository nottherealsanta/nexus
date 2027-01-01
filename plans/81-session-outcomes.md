# 81. Where real sessions lose time or stop

2026-12-12 · Read-only follow-up to [75](75-harness-lab.md). **Research and proposed work only.** This supplements [74's tool study](complete/74-tool-usage-improvements.md) with turn outcomes, timing and recovery. It changes the proposed order of experiments, not product defaults. No raw traces or session identifiers belong in the repository.

**Recommendation:** first reproduce long failures after a stream starts and quota failures before it starts. In parallel, prioritize the wait/cursor part of 74. A lot of apparent tool failures are followed by normal completion. Avoid tuning the harness to make its error counter look good.

## Scope and limits

Read-only SQLite, committed WAL included. All retained turns finished before the investigation began, 2026-11-23 through 2026-12-11 UTC (partial days). Exclude open turns, including work in other sessions already in flight. Count a session once if it has an eligible turn; roots have no parent. This includes archived and automated work where retained. Not a random population, not a head-to-head benchmark, and not a single build or provider. Long tasks, child fan-out, restarts, changing models and tools all affect the mix.

| Cohort | Sessions | Turns | Completed | Failed | Interrupted | Request rows |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Root | 414 | 2,849 | 2,695 | 66 | 88 | 20,388 |
| Child | 864 | 1,625 | 1,475 | 96 | 54 | 74,129 |
| Total | 1,278 | 4,474 | 4,170 | 162 | 142 | 94,517 |

A completed turn means the loop completed, **not** that the output was correct or accepted. Interruptions include legitimate user actions. Children comprise 36% of turns but 78% of requests. Their turn failure rate is 5.9% vs 2.3% for roots, yet their failed-request rate is *lower* (158/74,129 vs 61/20,388). Longer exposure matters. Do not infer that removing delegation would improve outcomes. Compare at equal task difficulty and total budgets, grouping related children with the root task per [77](77-task-continuity.md).

## A. Distinguish three kinds of request failure

94,181 requests completed, 219 failed, 117 were interrupted. 151 of 162 failed turns had at least one failed request; investigate the other 11 separately rather than classifying all as provider failures. Counts below are request rows; one turn can have several. Status describes the recorded response, not necessarily the reason the request failed.

| Recorded HTTP status on failed request | Requests | Distinct turns | Signal |
| --- | ---: | ---: | --- |
| 429 | 128 | 128 | 95 on step one. 56 turns completed, 71 failed, one interrupted |
| 200 | 36 | 36 | All had a first wire event and all ended in failed turns; 24 turns had more than ten steps |
| 400 | 23 | 22 | Separate schema, history and other rejection classes before changing prompts |
| 413 | 20 | 15 | Test encoded body size separately from token budget |
| Other or absent | 12 | — | Seven 500s, two 408s and three without a status |

### A1. Long failures after first event: highest observed failed-request time

Of the 36 failed HTTP 200 requests, 15 lasted under 17 s, 18 lasted 301–338 s and three lasted about 900 s. The long 21 had a first wire event within 30 s, spanned 18 sessions and accumulated **8,326 request-seconds**. These are overlapping durations, not hours saved or observed human waiting. By comparison, all 128 failed 429 requests summed to 727 request-seconds. Time clustering suggests testing deadlines; it does not prove a provider, network or Core timeout. The first event is not necessarily visible text. Some successful requests also lasted over five minutes, even without a failed attempt. **Do not impose a blanket shorter timeout.**

1. In `llmhub` adapters, `loop.py` and `store.py` distinguish elapsed time since dispatch, first wire event, last transport activity, last semantic progress and terminal marker. First audit what existing events already supply. Keep monotonic timing per attempt; persist bounded aggregate durations and terminal category only if needed. No content, credentials, per-token database writes or additional provider requests. Timers reset on a new attempt; never mix prior attempts with final wire timing.
2. In the scripted provider replay identical total durations with different causes: no bytes, keepalives only, slow reasoning, healthy long generation, missing terminal marker, partial tool arguments and user cancellation. Use virtual time at 299/301 and 899/901 seconds. Simulate a slow event consumer separately. Capture which layer terminated first. Add a control with successful gradual output beyond both boundaries.
3. In existing TUI and Rune status surfaces show the current phase and elapsed wait. Distinguish “receiving updates” from “no new response”; never infer a dead model from silence. Make Stop accessible. After failure show completed effects and last confirmed step, with Inspect and safe continuation via [79](79-trust-and-recovery.md). A partial call is never executed. Never auto-retry or switch models after stream output (changed for sub agents on the same model by the user, 2027-01-01: [98](98-harness-reliability.md#decisions)). Preserve the ordered timeline; no synthetic progress messages.
4. Pass: healthy slow streams finish, cancellation stays responsive, no cross-attempt duplicates, partial results remain diagnostic only, and users can tell whether previous work ran. Track stalled request-seconds per 1,000 requests, post-progress failures, task resumption and duplicate effects. Measure root critical path separately from summed child time.

### A2. Pre-stream quota pressure: make existing fallback measurable

All 56 completed turns containing a failed 429 request were children and had a later completed request on a different model in the same turn. This is consistent with fallback helping, not proof a different model solved the same job. The 71 failed turns split into 27 roots and 44 children. The pattern varies by day; only six failed 429 rows occurred from Dec 10 UTC onward in this window.

1. Reconstruct per-request attempts and eligible model choices from existing records where available. Distinguish 429 with a reset hint, known exhausted usage, transient service pressure and unknown. Do not label every 429 an exhausted account or every wait a retry storm. Keep network waits separate: seven ultimately completed requests alone account for 370 failed-attempt rows with recorded delays ≥30 s. Delay fields are not measured sleep time. `loop.py` deliberately waits on a lost connection; its network path is not the normal retry ceiling.
2. For [65](65-auto-model-pick.md), simulate concurrent children choosing a constrained pool. Compare current selection to short-lived, route-scoped reservation and cooldown using known usage and explicit retry hints. A model's failure must not poison unrelated models, credentials or projects. Recheck capability, privacy, budget and frozen fallback eligibility per [76](76-model-contracts.md). No silent root switching, no inferred account reset, no unauthorized credit spend. An unavailable route is not permission to redirect data.
3. Negative controls: only one eligible model, stale usage, simultaneous reset, missing headers, disconnection, cancellation in backoff, visible partial output, model change incompatible with history. Compare first-step 429s, exhausted pools, delay to useful result, verified root outcome and total cost. Reject selection changes that improve child statistics by abandoning difficult tasks or shifting cost to roots.

### A3. Rejections at dispatch

For 413, record encoded request byte counts by section alongside estimated tokens, not the payload. Test images, tool schemas, long histories and small artificial gateway limits with synthetic data. A known hard limit should produce an actionable preflight explanation; an unknown limit should not generate a fabricated estimate of remaining bytes. Offer a compatible new session or explicit handoff, never silent clipping. For 400, classify by adapter and validated error category first; use original and lowered schemas in replay. Do not retry deterministic rejections unchanged. One December day accounts for 13 of the 20 historical 413s; recheck on current builds before investing in route-specific workarounds.

## B. Repeated polling is a better target than a faster poll handler

Of 3,700 `bash_output` calls over 434 turns, 3,173 reported running and 615 of those reported zero characters. In direct call order within each turn, 230 runs of at least three consecutive polls of the same job accounted for 1,567 calls. The longest was 59. In 553 adjacent same-job pairs both were running and text after the changing first line was identical. Median interval between their starts: 3.83 s. 516 also had identical argument strings. These checks can convey liveness; they are not all wasted, nor does each imply a separate model round trip.

- Move 74's wait/cursor trial earlier. Use `bash_jobs.py` as the owner of job state and `tools/bash.py` as the interface. Preserve current behavior for old schemas. A wait completes on new bytes, terminal state, expiry, cancellation or a bounded deadline. Avoid a missed wake-up between checking the cursor and subscribing; a terminal result is observable even when output length is unchanged.
- Replay a silent build, bursty progress, continuous noisy output, a failing pipeline, a truncated log and two simultaneous readers. Include a queued user correction during the wait. Compare immediate polling, wait for change and wait for completion with bounded return; do not force one mode for all jobs. Preserve completion notifications and live log access. No sleeping shell replacement.
- Target ≥50% fewer identical running-result pairs per 100 comparable jobs with no missed final states, duplicate execution or worse time to notice failure. Count intervening model requests and latency directly rather than multiplying poll counts by token averages.

## C. Grade recovery, not just exceptions

94,838 `turn_tool` rows, 1,614 flagged. Of 912 turns with a flagged call, 839 completed, 29 failed and 44 were interrupted. This is not evidence that the agent fixed each problem. In particular, the following counts allow a **different operation** using the same tool.

| Tool | Calls | Flagged | Next direct call same tool, unflagged | Same tool unflagged within next three |
| --- | ---: | ---: | ---: | ---: |
| code | 5,538 | 531 | 337 | 386 |
| browser_exec | 3,891 | 217 | 135 | 184 |
| edit | 6,485 | 183 | 63 | 146 |
| patch | 4,482 | 165 | 36 | 123 |
| read | 13,021 | 128 | 43 | 88 |
| write | 1,359 | 97 | 25 | 58 |
| web_fetch | 119 | 33 | 6 | 8 |

- **Do not roll back [72](complete/72-code-tool-usage.md) based on the pooled count.** Splitting on the implementation commit time (`e5853423`, Dec 10 14:52:15 UTC) gives 520/5,045 flagged before vs 11/493 after. The latter covers just 44 sessions. Commit time is not activation time, session prompts are frozen, and model/task mix changed. Repeat 72's planned follow-up using actual snapshot variants, accounting for nested failures handled as values and the size of printed results.
- **Separate transport from semantics.** Of 46,598 lowercase `bash` rows, 32,925 canonical results began with an explicit numeric exit banner. 1,183 were nonzero and none of those set `is_error`. Nonzero can be expected, e.g. a search with no match. Keep other banner formats unknown. A completed `code` cell can also report nested failures. Do not automatically turn every nonzero status or handled exception into a failed tool call.
- Next compare targeted repair hints vs current messages using local synthetic mutations. Require same intended resource and preserved user edits, count how many reads or retries precede a correct change, and grade end state. For browser and web work test next-step alternatives (semantic observation, fetch retry only if safe, alternate source or honest unavailable result) against [80](80-workload-trials.md). Include tool-switch successes; do not reward repeating the same tool for its own sake.

## Reproduction and reporting guardrails

1. Use the session-investigation skill, SQLite `mode=ro` and `query_only`, current marked home and no migrations, snapshots exported to disk or retention changes. Bind one UTC cutoff before querying. Join each table separately to `turn` by ID and require `turn.finished < cutoff`. Do not cross-multiply request, tool and attempt rows. Count all statuses; keep missing observations unknown.
2. Group direct tool order by turn then `started, rowid` (three missing starts in this sample; tie-breakers are not causality). Read canonical tool results via `message.role='tool'`, session and part call ID, not `turn_tool.output` (empty here) or the originating assistant message. Restrict result matching to relevant calls; do not evaluate arguments or print content. Distinguish `bash` from external `Bash`. Direct counts exclude unrecorded nested activity.
3. Report one week at a time, alongside the pooled view, and separate roots/children, deployed schema revision, model capability class, task length and censored turns. Use session-tree clustered uncertainty. Do not turn this into background telemetry. Retain only aggregate results and synthetic reproductions; no individual prompts, paths, model/account identifiers or provider errors in fixtures.
4. In [75](75-harness-lab.md) add synthetic cases for slow healthy vs truncated streams, quota burst, and a silent job with steering. Establish baseline before testing changes. Deliver A1 and B independently; keep A2 with 65 and C with 72/74. No implementation, policy change, provider spend or new client-specific UI is authorized by this report.
