# 25/25 — Six improvements from the 2026-12-25 research

**Status:** Approved by the user 2026-12-25 ("Do 1-6"); paused the same day. Evidence and ranking:
[research](../planning/improvements-2026-12-25.md).

| # | Improvement | State |
| --- | --- | --- |
| 1 | Try the real app before a release | Not started; done once by hand |
| 2 | Full disk: warn early, do not fail everyone | Core on `25/final`; clients not started |
| 3 | Core pauses | First round on `25/final`; ordered publish path planned |
| 4 | "Needs me": one list across projects | Core half WIP on `25/needs-me`; clients not started |
| 5 | Proof with "done" | Core on `25/final`; clients not started |
| 6 | Fast worktree and model lists | Done on `25/final` |

## 1. Try the real app

- [ ] A scripted run against a scratch Core with a scripted model: web at 1440 and 600, phone at 390, terminal client. Start,
  send, queue, steer, interrupt, untagged Mermaid, Continue, new session ten times, location line in a worktree, Manager call
  start, reload; console free of errors and panics. In WebKit as well as Chrome.
- [ ] Part of the release step (and `nexus check` if it stays under a few minutes).
- Start from `reports/25-live-check-tools` and `reports/25-webkit-tools` (local) and the [live check results](09-integration.md).

## 2. Full disk

- [x] Core: free space of home and temp checked every minute; `disk` in `GET /api/info` and `nexus doctor`; global event
  `disk.space`; no new turns below 2 GB; a turn stopped by a full disk ends as `disk_full` and can be continued.
- [ ] Rune and TUI: a banner below 10 GB naming the free space and, on request (`?disk_folders=1`), the largest build
  folders; **Continue** after `disk_full`. Phone: the banner only.

## 3. Core pauses

- [x] Retention holds the writer lock in steps of milliseconds instead of up to 2.5 s; session creation, file events, scans
  and voice probing off the loop. Retention running constantly with 50 events/s: total waiting about five times less.
- [ ] Measure on the real Core after a restart (was 569 waits, 176 s, in the whole log).
- [ ] The rule "the loop never waits for the writer" does not hold yet: prompts, turn start, state events and most routes still
  publish on the loop. Design and order of steps: [71](../71-core-loop-stalls.md). After 0.25.

## 4. Needs me

Decided design: a session needs you when it is `waiting` (approval, question, blocked sub agent), `failed` or `finished` and
not looked at since, or ready for `review` (idle, in a worktree that is changed or ahead and not merged), in that order. Seen
is stored in Core, so every device agrees. Unseen results are not archived automatically.

- [~] Core (`nexus/attention.py`): `attention` on session rows, `GET /api/attention`, `POST /api/attention/seen`, event
  `session.attention {id, attention}`; 7 tests pass; snapshot with 2,000 sessions 13 to 14 ms. Open: the last suite run had 13
  failures and 2 errors, not triaged (some are missing submodules); `review` looks at the root's folder only; recovered turns
  may show as failed after the upgrade.
- [ ] Rune: one list from the header, grouped by reason, across projects; open, mark seen, mark all seen; keyboard.
- [ ] Phone: failed and finished join Needs you on Sessions. Sidebar marks in Rune and TUI use the same source.

## 5. Proof with "done"

Decided design: record what really ran, never claim more. Results are `passed`, `failed`, `running` or `unclear` with a reason;
`stale` when the code changed since. It is footer information like time and cost, not timeline content, and the model does not
get it.

- [x] Core (`nexus/checks.py`): foreground, background, inside `code`, sub agents; everything since the user's last message;
  `checks` in turn summaries, `GET /api/session/{id}/checks`, event `session.checks`; project `[checks]`.
- Read-only over 14 days: 5,152 check runs recognised (40 of 40 sampled were real); about 1,400 failed, most of them in
  commands that exited 0 because of a pipe; about 1,750 unclear.
- [ ] Rune and TUI turn footer: for example `cargo test passed · ruff failed`, `no checks ran`, `changed since`; the popover
  shows command, folder, commit and time.
- [ ] Consider telling agents to stop hiding exit codes behind `| tail` (prompt change, needs the user's OK).

## 6. Fast lists

- [x] Worktrees: with 19 worktrees and a call every 10 s, p50 3.5 s to 0.03 s (busy machine); agents always read fresh.
- [x] Models: p50 604 ms to 2 ms once loaded; the first call still waits for OpenDesign (about 0.6 s).
- [ ] Clients ask for worktrees on every snapshot and Git event (1,175 calls in 3.3 h): ask less often.
