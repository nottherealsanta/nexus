# 02 — Timeline turn dots and scrollbar (Rune + TUI)

**Status:** Done (2026-12-20): nexus-interface `97ea704`, nexus-rune `adc38d4`, nexus-tui `2d662c2`.

**After:** 00 (may start before, merge after). **Parallel with:** 03, 05, 01.

## User request (2026-12-20, voice)

> The scroll bar doesn't look very good. Instead of those dots being on the scroll bar itself, those dots should be a
> little bit towards the left and center. The sizes should change depending on which is being viewed, and when they
> hover it should change a little bit more. In dark mode it should be white for the chat the user is looking at. No
> need to put numbers there; it can just be turns. Every turn, in spite of being steer or via Manager or queued,
> should be given a dot. On the scroll bar we can just have a line, but it should look nice, and it should only
> appear when the user actually hovers over the scroll bar.

## Current state (scout, 2026-12-20)

- Rune: `nexus-rune/src/timeline_rail.rs` — geometry/grouping/labels/activation/stepping/view at `82–96`, `99–156`,
  `217–245`, `478–560`; tests `616–712`. Appears only with ≥ 2 user rows: `if track_h < 3.0 || users.len() < 2 {
  return None; }`. Input is `users: &[(key, number, text)]` → `UserRow`; markers sit on the scrollbar track at the
  row's proportional position; nearby markers are grouped (a group opens a destination list); labels are
  `#n · excerpt`.
- TUI: "message rail", `nexus-tui/src/render.rs:6443–6480`; scrub tests `nexus-tui/tests/shell.rs:2945–2968`.
- Settings: manifest `appearance.turn_rail`, `appearance.scrollbar` (`interface/manifest.toml`).
- Unknown: whether steer, `via Manager` and queued messages reach the rail's user-row input today. Check first.

## Design (decided; confirm the open point with the user only if it blocks)

- **Dots column, not on the track.** A vertical column of dots just left of the scrollbar gutter (≈ 10–14 px left of
  it in Rune), **vertically centred in the timeline viewport**, evenly spaced (one dot per turn in order, not at the
  turn's proportional scroll position). Spacing ≈ 10–12 px; when there are too many turns to fit in ~60 % of the
  viewport height, compress spacing down to a minimum, then window the column around the current turn (fade the
  ends) — never group into numbered clusters.
- **One dot per turn.** A turn = every user-side input that is in the timeline: typed messages, steers, `via
  Manager` messages, and queued messages once delivered (a queued message not yet in the model's context gets no dot
  — one-timeline rule). Make the input list include all of these.
- **Size and colour by state:** the turn currently in view is the largest dot (≈ 7 px) and full-contrast (white in
  dark themes, near-black in light — use a theme token, add one to `interface/theme.toml` if none fits); others are
  small (≈ 4 px) and muted. Turns adjacent to the current one may be one step larger (≈ 5 px) for a "lens" feel.
- **Hover:** the hovered dot grows a bit more (≈ 9 px) with a short eased transition (~120 ms) and shows a tooltip with
  the message excerpt only — **no numbers** anywhere. Click jumps to that turn (existing activation).
- **Scrollbar:** a thin rounded line (≈ 2 px idle width, ≈ 4–6 px while hovered/dragged, thumb in a muted token), only
  visible while the pointer is over the scrollbar gutter or while dragging; fades in/out (~150 ms). No markers on it.
- **TUI parity:** dots column one cell left of the scrollbar column, centred vertically; current turn `●` in the
  strongest foreground, others `·`/`•` muted; mouse hover over a dot highlights it and shows the excerpt in the same
  place the TUI rail shows labels today; scrollbar column drawn only while the mouse is over it (or keep the
  current TUI scrollbar if hover is not reliably detectable in terminals — that needs the user's approval and a
  porting-ledger row; ask, do not decide).
- `appearance.turn_rail` keeps turning the dots on/off; update its manifest description. Add a manifest/scenario
  entry so both clients can be captured with ≥ 8 turns including a steer, a `via Manager` and a delivered queued
  message (new `interface/scenarios/turn-rail.json`).

## Do

1. Find how steer / Manager / queued rows reach the rail in both clients; fix the input to include them.
2. Rewrite the rail view in `timeline_rail.rs` (keep activation/stepping logic and tests, drop grouping/numbers;
   update tests). Then the scrollbar hover-only line.
3. TUI rail in `render.rs` and its tests.
4. Scenario + paired screenshots (dark and light, desktop width, with one dot hovered).

## Also: remove the "· ✕ N failed" tool-group badge (user request 2026-12-20)

The user marked the red `· ✕ 1 failed` after a tool group's title (`▾ Working · ✕ 1 failed`) for removal.

- Rune: `nexus-rune/src/ui.rs:2365–2367`, in the tool-group header:
  `if failed > 0 { head = head.child(text(format!(" · ✕ {failed} failed")).font(META).color(t.error)); }`.
- TUI: find the matching group-header suffix (search `nexus-tui/src/render.rs` / `app.rs` for where the group
  header adds `denied`/`failed` counts) and remove it too (parity).
- Decision: remove only the failed-count suffix from the group header. Keep the per-row failure mark (the `✕` icon on
  the failed `Edit` row, and the `failed` state on expanded rows, `ui.rs:2659`), so a failure stays visible on its own
  row. Leave the `· N denied` suffix as is. Drop the `failed` counter computation if nothing else uses it; update
  tests that assert the badge.
- Done when: Rune and TUI screenshots of a group containing a failed tool show `Working` with no failed badge and
  the failed row still marked; tests updated and green.

## Done when

- Screenshots (Rune dark + light, TUI dark + light) show the centred dots column, the current turn white/largest,
  no numbers, no markers on the scrollbar, and the scrollbar hidden when not hovered; a hover shot shows the larger
  dot, tooltip and the line scrollbar.
- Tool-group headers no longer show `· ✕ N failed` (section above).
- A steer, a `via Manager` and a delivered queued message each have a dot (test in both clients).
- `cargo test` in both clients green; `interface/check_manifest.py` passes.
- Merged to both clients' `origin/main` (and interface), pins bumped in one Prime commit.
