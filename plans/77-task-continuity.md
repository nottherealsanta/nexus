# 77. Keep the task intact from first read through handoff

2026-12-12 · Proposal, not a new workflow imposed on every prompt. Dependencies: [75](75-harness-lab.md) fixtures, [74](complete/74-tool-usage-improvements.md) outputs, [79](79-trust-and-recovery.md) for actions with effects. A one-question chat should still cost one answer.

## A. Get complete evidence into a small window

**Offline experiment.** In `nexus-core`, enumerate sorted `Path('nexus').rglob('*.py')`, 220 files / 70,833 logical lines in this checkout. Invoke `tools.read.run` with a scratch context, starting at 1 and advancing by exactly the requested limit until EOF (one read for an empty file). Compare distinct numbered rows per file with `read_bytes().decode().splitlines()`. Sum `counting.estimate_tokens` on returned strings only. No model, tool selection cost or reread of gaps.

| Requested page | Calls | Files with absent numbers | Missing rows | Estimated output tokens |
| ---: | ---: | ---: | ---: | ---: |
| 2,000 | 226 | 31 | 21,184 | 652,630 |
| 500 | 291 | 9 | 857 | 950,378 |
| 200 | 480 | 0 | 0 | 967,407 |
| 100 | 828 | 0 | 0 | 971,255 |

This simulates a naive pager advancing by requested rows despite the generic clip notice. It does **not** measure lost production context. Three pages at each setting still had individual line clipping. Returning less can look cheaper simply because evidence went missing. A fixed 100-line limit almost doubles the 200-line calls without improving row coverage here. **Try a contiguous byte/character-bounded page with an exact next offset, not a universally shorter default.** Preserve large reads on short lines. Keep tail views for error logs, where the last line matters.

1. Under 74, have `tools/read.py` count complete formatted lines within `tools/base.py`'s cap including header/footer. Return the actual interval, total, version and next offset. If one long line is partial label its missing span and provide a bounded way to retrieve it, or explicitly state the limitation. Do not label a partial row complete. Directory listings need their own count/cursor. No second generic clip that removes the continuation hint.
2. A fresh version on the next page invalidates the previous coverage; surface it. Never claim a version proves a model read the whole file. Preserve existing read-after-change checks and line edit version validation. No automatic patch on a near match. Direct and nested tool paths must agree about what reached the model; Python-retained content is not automatically observed evidence.
3. Compare head/tail, contiguous and targeted grep + page on the same fixture, equal output allowance. Test first/middle/last sentinel, offset after EOF, huge one-line JSON, CRLF, multibyte and a changed file between pages. Gate: no silent gaps, next offset strictly advances, same-version reconstruction of all non-truncated rows, no worse first-attempt edit accuracy. Count retries, not only returned bytes.
4. Apply a similar contract to jobs: retain bounded log and cursor, report exit and signal separately, surface expiry and skipped spans. Treat shell exit 0 as exit 0, **not** proof the desired tests ran. Test streaming duplicate chunks, cancellation, pipeline failure and zero discovered tests. Avoid rerunning an effect to recover output.

## B. A task record derived from real events

Start with an on-demand read projection, not another event store. In `runtime.py`/`store.py`, join existing turn, input, tool result, artifact and child relationships by stable IDs through one committed watermark. Compute off the event loop using 71's reader discipline. A record refers to the originating request, later committed corrections, workspace identity, evidence IDs, currently unresolved actions and terminal reason. Use an explicit task link when supplied, otherwise a single turn; never infer that two similar prompts are one task. Cache only if profiling justifies it. Invalidate on correction, newer mutation, context deletion, handoff or expiry. Do not retain a hidden copy of deleted text.

| Assertion | Admissible evidence | Downgrade when |
| --- | --- | --- |
| File changed | Successful mutation in this task and observed diff/version | Later edit, different worktree, unverifiable shell mutation |
| Check ran | Command, working directory, completion, exit status and result reference | Killed, partial log, stale workspace or results from another tree |
| Specific tests passed | Recognized runner output with nonzero discovered count and matching revision | Skips only, ambiguous parser, changed sources; show raw outcome instead |
| Research claim | Fetched passage, source, retrieval time, quotation span | Only a search snippet, contradictory source, no retrievable passage |
| Browser action succeeded | Observed postcondition in correct profile/tab after action | Only a click, navigation lost, confirmation timed out |
| Child completed | Terminal report plus available supporting references | External worker lacks evidence, stale or conflicting result |

Keep statuses orthogonal: turn stopped / work claimed / checks observed / user accepted. Never turn an assistant sentence into an independently verified badge. No auto-running tests from project text. The user's request to plan without implementation forbids implementing even in pursuit of a green check. Presentation in [78](78-interaction-quality.md) links back to existing observations. If a model needs new information it arrives as explicit ordered context through normal events, not a private prompt suffix or invisible score.

## C. Handoff and durable work

`Runtime.handoff` currently asks the model for a summary and creates another root; `continuation.reconcile` handles an interrupted context instead. Preserve that distinction. `inputs.py` keeps pending text out of context until committed. Do not conflate diagnostic compaction with removing canonical messages.

1. Keep [89 §6](89-token-efficiency.md) as the owner of child roster and routing. Add a bounded Core-authored section **within** the visible handoff message: original request reference, most recent explicit constraints and corrections, workspace/branch at last observation, confirmed effects, last check and revision, open failures, unanswered questions and next proposed action. Separate model summary from observed facts; quote untrusted text as data. Mark omissions with counts and resolvable references. Never copy provider-private reasoning or grant decisions as permission.
2. Take a committed watermark before summary generation. Recheck at commit, including newly arrived steering, reports and changed directory. If changed, include deterministic deltas or abort visibly; no silently lost input or extra paid retry. One successor per source transition, durable destination before notifying children. Failures leave the original resumable. Revalidate live claims in the current workspace before acting. Do not hand off a CLI-owned session.
3. Test fixed budgets (e.g. 512, 1,024, 2,048 estimated tokens) versus current summary at equal total cost. Place important facts early, middle and late, then change one constraint. Score retained facts, obsolete facts repeated, first valid action and wasted reinspection. A summary losing a denial or the newest instruction fails. When essentials do not fit, pause for user choice rather than silently omit them.
4. **Longer-term memory only after this works:** trial user-pinned project decisions with source, scope, expiry and revoke, no background vector upload. Prefer already versioned project docs and skills. Review in starting context, deliver visibly at session creation, no retroactive prefix mutations. A directory or project switch does not import private state. Compare against no recall and grep-only; reject if stale facts, maintenance effort or confidentiality costs outweigh repeated work saved.

## D. When to use another agent

- Default experiment: solo vs one read-only reviewer vs two independent scouts vs current Orchestrate. Match **aggregate** request, token and wall limits. Disjoint exploration and independent verification are good candidates; one fragile change to shared state is not. Include trivial tasks to measure overhead. Require improvement over solo on the target class before recommending delegation.
- Give each assignment a scope, allowed tools, expected result, stop condition and evidence format. Parent owns integration. One writer per overlapping file set; use existing worktree controls only when approved. Compare base revisions before applying, reject dirty collisions, never discard another worker's changes. A worktree is not a sandbox.
- Reserve each child's allowance atomically from a root budget before launch; include retries, forked prefixes, nested calls, fallback, titles and handoffs. Release unused reservations on terminal state exactly once. Track estimated versus measured usage, never promise a hard currency ceiling without enforceable upper bounds. Unknown price or CLI usage → disable hard-spend mode for that route. On exhaustion stop new dispatch, preserve evidence and allow user control. Do not kill unrelated jobs.
- A report starts with outcome, references, unresolved conflicts and confidence limits. Measure concise vs full reports on recall. Keep [73](complete/73-code-shared-tree-data.md)'s in-memory publications explicitly ephemeral; only durable references survive restart. No double delivery on handoff/reconnect. Do not send unrelated private child context to siblings.
- Keep sequential tool execution as the correctness baseline. Only trial concurrency for proven independent, bounded read-only operations after measuring existing `code` batching. Preserve live order, canonical result association and approval boundaries. No automatic concurrency for arbitrary shell, MCP, or browser actions.

## Verification and rollback

Add synthetic cases in `test_children.py`, `test_recovery.py`, `test_prefix_stability.py`, input and mutation tests. Crash before and after handoff commit and report delivery, race a queued message and change workspace. Compare visible transcript, next serialized request, report count and file hashes. A task projection must be discardable and rebuildable; disabling it cannot change execution. Keep old handoff messages readable. Update [loop](../docs/loop.md), [daemon](../docs/daemon.md), [tools](../docs/tools.md) and [API](../docs/api.md) when implemented.

**Research:** [Lost in the Middle](https://arxiv.org/abs/2307.03172) motivates position tests, not a universal context limit. [Context engineering](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents) and [writing tools](https://www.anthropic.com/engineering/writing-tools-for-agents) motivate targeted retrieval and actionable truncation. [Long-running harnesses](https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents) use explicit incremental progress; prefer visible event-derived records here rather than automatic commits. [Multi-agent research](https://www.anthropic.com/engineering/multi-agent-research-system) makes token expenditure an important confound; compare equal totals before rewarding fan-out.
