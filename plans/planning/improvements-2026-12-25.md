# What to improve in Nexus next (research, 2026-12-25)

User request: "Continue to research to improve how nexus work in everyway". Four read-only studies: agent runs over 14 days,
Core health on this machine, what the user asked for repeatedly over 21 days, and other coding agents. **Proposals 1–6 were
approved by the user the same day and moved to [25/25](../complete/25-release/25-daily-use-improvements.md); 7–9 are not approved.**
Items already planned elsewhere are linked, not repeated.

## Ranked proposals

| # | Proposal | Evidence | Size | Status |
| --- | --- | --- | --- | --- |
| 1 | **Try the real app before a release.** One scripted run of the built web app, terminal client and phone layout against a scratch Core: start, send, steer and interrupt, diagram, Manager call start, reload, browser console clean. Part of `nexus check` or the release step | 2026-12-25: about 7,000 passing tests; the live run then found that diagrams never drew on the web and that starting a Manager call crashed it (since 12-19). Earlier reports of the same kind: minimised browser, black screen, sub agents launched twice | M | New |
| 2 | **Full disk: warn early, do not fail everyone.** | Three episodes (12-05, 12-10, 12-19) failed 20 running turns at once; Rust build folders reach tens of GB | S | [9.21](../complete/09-backlog.md) |
| 3 | **Core pauses.** Move retention and event writes off the loop; then the separate blocking probes | 569 waits in 3.3 h, 176 s in total, longest 10.2 s; 27 sampled at `storeio.acquire`, 10 with retention as the writer | M | [71](../complete/71-core-loop-stalls.md), reprioritise |
| 4 | **Needs me: one list across projects.** Waiting, failed, finished and not looked at, ready to review; open or act from there; desktop and phone | Merge status, scope and "is it done" recur in about half of the root sessions (keyword signal, not a count of complaints); Claude Code and Jules have such a view | M | New |
| 5 | **Proof with "done".** A finished task shows which checks ran, on which commit, with exit codes; "not checked" when none did | Same as 1 and 4; [81](../complete/81-session-outcomes.md) already warns that a completed turn is not proven work | M | Extends 81 |
| 6 | **Worktree list and model list are slow.** Cache worktree state per repository; time the model route by stage first | `project_worktrees` p50 0.95 s, 1,175 calls; `models` p50 0.6 s, 611 calls | S | New |
| 7 | **Long provider retries.** Show and bound them; offer another model after a few minutes | 192 min of scheduled retry delay in 14 days, up to 39 attempts for one request; 25 streams died after HTTP 200 (119 min) | S–M | [81](../complete/81-session-outcomes.md) A1/A2 |
| 8 | **Browser screenshots fail often.** Find the cause of the errors, stop repeat requests after a timeout | 880 calls, 12% errors, p95 5.0 s | S | New |
| 9 | **Dollar cap for a session tree.** Estimated cost with a warning and a stop | Token limits exist, dollar limits do not | M | New; estimates only |

## Checked and not worth doing now

- **Another round of token saving.** Shell output is re-sent most (about a third of input by a rough estimate), but 98.4% of
  input is served from the provider's cache, so the money is much smaller than the token count. Measure after 2026-12-27 as
  [89](../complete/89-token-efficiency.md) plans, then decide.
- **Repeated file reads:** solved (6 exact repeats in 14 days, against 1,416 in the older sample).
- **A new scheduler, forced agent teams, hidden context sharing:** already covered, or against decisions.

## How far to trust this

- The disk item was reported by the study as today's failures; checking the turns showed December 5, 10 and 19.
- The study of user requests counted keywords; themes are useful, numbers are not.
- The product comparison had no working web search and read few products; Codex and Zed were not covered.
- Core's numbers come from the build running since 08:32 on 2026-12-25, without that day's changes, under heavy build load.
