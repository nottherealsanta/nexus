# 19 — Sub agent card duration ticks live while it works (Rune + TUI)

**Status:** Done (2026-12-20; nexus-rune `0855671`, nexus-tui `cccc638`).

**Landed:** Both clients start a run at `created.max(last_user_message_at)` and count `now - start` while busy (including waiting on approval/answer, matching the root session's working timer), freezing at `updated - start` when done. Rune passes `s.now` through `rows::build_at` and adds a per-second memo-key tick only to non-stale Running/Waiting child rows (desktop and phone); `model.rs` ignores notice user messages for `last_user` (Core's `last_user_message_at` excludes them). TUI already clocked busy children; it now uses the same run start and exposes `timeline::build_at` for tests. The phone card shares `rows::build_at` and the same tick; no separate phone snapshot was taken.

**Wave B** (after 00; nexus-rune branch rebases onto 11 before merging). Parallel with the others. Small.

## User report (2026-12-20)

A running sub agent's card in the root agent's timeline (`Build  11b rune bump: visual + smoke  Background` /
`DeepSeek V4.1 Flash 1214/low · 2m 10s`) shows a duration that sticks instead of counting up in real time.

## Current code (read 2026-12-20)

- Rune: the card's meta line is built in `nexus-rune/src/rows.rs:740–760`:
  `if !stale && c.created > 0.0 { let duration = c.updated - c.created; if duration >= 0.05 { meta.push(fmt::duration(duration)); } }`.
  `c.updated` only moves when Core sends an update for the sub agent's session, so the number freezes between events
  — e.g. for the whole of a long tool call — and jumps when the next event arrives. Rows are built from the model
  and cached (`rows.rs` has a build-performance test), so a time-based value also needs a redraw tick.
- Card view: `nexus-rune/src/ui.rs` ~2090–2130 (line 2: "meta (model[/effort] · duration)"; `Background` badge
  l.2109). Phone card: `phone_ui.rs` ~744. Test: `rows.rs:1302`
  `child_cards_show_a_duration_only_on_the_latest_run`.
- TUI: sub agent cards in `nexus-tui/src/timeline.rs` / `render.rs`; check how its duration is computed (likely the
  same `updated - created`).

## Design (decided)

- While the sub agent is **working** (its state is busy/working/waiting on its own sub agents), the duration is
  `now - start_of_current_run`, updated once per second. When it finishes, it shows the final `end - start` and stops.
- Start of the current run, not session creation: a continued sub agent (`message_session` follow-up) restarts its
  count from the new turn's start (use the turn/run start Core already sends; if only `created` is available for the
  first run, use it, and report if a continued run has no start time).
- Waiting for approval/answer: keep counting (it is still the run's wall time) — consistent with the root session's
  own working timer; if the root's timer behaves differently, match the root's behaviour and say which.
- Redraw: drive the tick from the existing once-per-second clock the app already uses for live timers (`s.now`,
  relative times); only the visible running cards need it — do not rebuild all rows every second if the row cache
  can keep the text as a live value. Same on the phone card.
- TUI: same rule, using its existing tick.

## Done when

- Test: a working sub agent with no new events shows a duration that increases with the clock; a finished one is
  fixed; a continued one restarts from its new run.
- Short capture (two screenshots ≥ 3 s apart, or a frame-dump pair) in both clients showing the number advance
  during a long `sleep` in the sub agent.
- `cargo test` both clients green; merged, pins bumped.
