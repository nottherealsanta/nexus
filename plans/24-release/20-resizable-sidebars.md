# 20 — Drag to resize the left and right sidebars, remembered (Rune)

**Wave B** (after 00; nexus-rune branch rebases onto 11 before merging). Parallel with the others, but coordinate with
03 (it removes the right sidebar's Subagents section; this step only changes the sidebar's width).

## User request (2026-12-20)

> In the Rune client, make the left and the right sidebar draggable to resize, and the resized size should be
> remembered.

## Open decision (ask the user before merging)

The user named Rune only. AGENTS.md: a client-specific difference needs the user's approval and a porting-ledger row.
Default for this step: **Rune only**, and ask the user whether the TUI should get mouse-drag resizing of its
sidebars too (the TUI computes `left_width` itself, `nexus-tui/src/app.rs:1326, 10243`; terminals support mouse
drags, in whole columns). If the user says Rune only, add the porting-ledger row; if both, the TUI part is a follow-up
task in this step.

## Current code (read 2026-12-20)

- Fixed widths: `nexus-rune/src/ui.rs:47–50` `RAIL_W = 40`, `LEFT_W = 272`, `RIGHT_W = 300`; 7 uses across `src/`.
- `right_docked()` (`ui.rs:55–59`) folds the Inspector when the conversation would go under
  `CONVERSATION_MIN_W = 560`, using `LEFT_W`/`RIGHT_W`.
- Split panes already have draggable dividers (`ui.rs:1054–1078`: `.handle_key(format!("divider-{id}-{index}"))`,
  `.divider_width(1.0)`, `.divider_color(t.border_strong)`) — reuse that look and drag handling where possible.
- Open/closed state is a setting (`appearance.sidebar`, `settings.rs:1148, 1184`); layouts persist locally in
  `rune-layouts.json` (`layout_store.rs:33, 67`).

## Design (decided)

- A drag handle on the inner edge of each sidebar (the left sidebar's right edge, the right sidebar's left edge):
  ~6 px hit area, 1 px visible line, `col-resize` cursor, the line highlights on hover/drag like the split dividers.
- Limits: left 200–480 px, right 240–560 px, and never so wide that the conversation column drops below
  `CONVERSATION_MIN_W` (clamp during the drag). Double-click the handle resets to the default width.
- Live resize while dragging (no ghost); the timeline reflows as it goes. Replace `LEFT_W`/`RIGHT_W` uses with the
  current widths everywhere, including `right_docked()`.
- Remember: one width per sidebar, global (not per project), stored locally on the device with the other local UI
  state (next to `rune-layouts.json` / the layout store), restored on start and after reopening a closed sidebar.
  Web/PWA stores it the same way the web build stores layouts. Not synced through Core.
- Keyboard/accessibility: the handle is focusable with role "separator" and arrow keys resize in 16 px steps.
- Phone: not applicable (no sidebars).

## Done when

- Tests: drag changes width within limits; clamp keeps the conversation ≥ 560 px; double-click resets; width is saved
  and restored across restart (scratch home); `right_docked()` uses the live width.
- Screenshots: default, narrow and wide left/right sidebars (dark + light); macOS and web smoke check.
- The user's TUI decision recorded here (and a ledger row if Rune only). `cargo test` green; merged, pin bumped.
