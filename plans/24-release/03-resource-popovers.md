# 03 — Subagents as a resource chip; wider, more readable resource popovers (Rune + TUI)

**Status:** Done (2026-12-20): nexus-interface `6c50ed5`, nexus-rune `7ca4c08`, nexus-tui `acfd446`.

**After:** 00. **Parallel with:** 02, 05, 01. **Then:** 04 (same files; same agent is fine).

## User request (2026-12-20)

> Instead of the sub-agents being on the right sidebar, give it the same view as tabs and shells. But change how all
> of them work: make them wider and more readable.

## Current state (scout)

- Tabs/shells/kernels: location-line **chips** (`nexus-rune/src/resources_ui.rs` `chip` l.22, `indicators*` l.69–
  126) open an anchored popover **420 px wide** (`.width(420.0)` l.96, l.119) titled by `Kind::title()`
  (`resources.rs:50`); the full dialog is 680 px (`resources_ui.rs:532`). Rows: `entry` l.221 (compact), `details`
  l.268, `rows` l.307, sections l.205.
- `Kind::Subagents` already exists in `resources.rs:39-56` (`subagents()`), and on the phone `session.subagents` opens
  resources — so the resources view already knows how to list children.
- Subagents today: right sidebar section (`RIGHT_W` 300 px, `nexus-rune/src/ui.rs:47–59`; selection in `app.rs:160,
  1226–1258`, `settings.rs:97–120`), plus a Subagents section under the left session list (`ui.rs:844–902`). TUI:
  right-sidebar section, `right_subagents` (`nexus-tui/src/app.rs:1338, 10307–10362`; `render.rs:4471, 4821+`).
- Manifest: `session.subagents` = "Open Subagents in the right sidebar"; `session.resources`. Scenarios:
  `grandchild-subagent.json`, `subagent-done.json`, `terminal-dock.json`.

## Design (decided)

- Add a **Subagents chip** to the location line next to the kernel/shell/browser chips, shown when the viewed root
  has children; label `working/total subagents` (for example `1/17 subagents`) with a live dot while any child works
  (working means status working or busy, the same count as the popover's `N working`; `0/17` when none work). It opens
  the same anchored popover as the other chips, listing the tree (nested children with status, model, last activity;
  no parent/back row — going back to the root stays possible from the session list); pressing a row opens that
  session; keyboard navigation as for the other kinds. The popover header shows `Subagents · working/total`.
- Remove the **right-sidebar** Subagents section in both clients; `session.subagents` now opens the Subagents
  popover (update manifest text). Keep the left-sidebar Subagents list under the session list (not part of the
  request) — report if it looks redundant, do not remove it.
- **All resource popovers (kernels, shells, browser tabs, subagents):** wider — anchored popover ≈ 560 px (clamped to
  the window minus margins), dialog ≈ 760 px; more readable — body font size instead of META for row titles, one
  title line + one muted detail line per row, more row height/padding, monospace only for ids/commands, aligned state
  marks, clearer section headers with counts, details panel with label/value rows. Same in the TUI: popover width to
  ~70 columns (clamped), two-line rows, consistent padding.
- No new data from Core.

## Also: remove the root agent's row from the left-sidebar Subagents section (user request 2026-12-20)

The user struck out the first row of the left sidebar's **Subagents** section — `↑ <root agent's title>` (e.g.
"↑ Create Parallelized Release Plan…") above the sub agent rows. Remove it.

- Rune: `subagents_section` (`nexus-rune/src/ui.rs:844–` ; the row keyed `"subagents-parent"`, label "Back to
  parent, …", `↑` glyph, `on_press` → `app::open_session(root)`), plus its keyboard-focus handling
  (`focused_session_row == "subagents-parent"`, and the session-list navigation that steps into it, see the comment at
  `ui.rs:803`). Update tests that expect the row.
- TUI: remove the matching root/back row from its Subagents section (parity).
- Getting back to the root agent stays possible via the session list (the root is its own row there) and the
  sub agent header's back arrow (`subagent_heading`, `ui.rs:1207–1266`) — check both still work; do not add anything
  new.
- Done when: screenshots of the section in both clients show only the header (`Subagents · N active`) and sub agent
  rows; keyboard navigation through the session list and Subagents section still works (test).

## Follow-up (user decision 2026-12-21)

- Remove the parent/back row from the Subagents popover in both clients (it listed the root agent first), including
  its hit target and keyboard cursor slot, so selection starts on the first subagent. Going back to the root agent
  stays possible from the session list.
- Show the chip as `working/total subagents` and the popover header as `Subagents · working/total`, where working is
  the popover's existing `working` count (status working or busy); `0/N` when none work. Keep the live dot on the
  chip.
- Tests: TUI `the_strip_counts_child_sessions_and_the_list_opens_one` (plus `the_subagents_chip_and_header_show_zero_working`);
  Rune `the_subagents_chip_counts_children_and_opens_the_list`, `subagent_rows_name_the_working_agent_first`,
  `subagents_popover_lists_the_viewed_sessions_children`.

## Also: snappy slash-command and file suggestions (user request 2026-12-20)

> When the suggestions come up as I type, the animation is very not good. Same for the file suggestions. Remove the
> animation and just make it snappy.

- Rune: the composer's completion popups (slash commands and `@` file/mention suggestions) use
  `completion_popup` / `completion_overlay` in `nexus-rune/src/ui.rs:3275–3294`: a 100 ms slide-up through a clipped
  band (`Transition::move_edge(Bottom)` + `offset`, `Curve::tween(0.10, …)`), and the list itself is
  `animated_changes()`, so rows animate as the filter changes on every keystroke. Tests `slash_popup_is_an_overlay`,
  `mention_popup_is_an_overlay` (`ui.rs:4684–4690`).
- Decision: **no animation at all** — the popup appears, changes and disappears instantly (always the current
  Reduce Motion path), and filtering while typing swaps rows instantly (`instant_changes`, no `animated_changes`).
  Keep the overlay placement (the list must not move the composer or timeline). Remove the now-unused slide code and
  update the doc comment. Check other composer pickers that share it (model, skills, `#` etc.) behave the same.
- TUI: no animation found in `nexus-tui/src/composer.rs`; confirm there is no delay/redraw lag in its suggestion list,
  otherwise nothing to change.
- Done when: a test asserts the completion popup has no transition/animated changes; a typed sequence (`/`, `/se`,
  `/ses`, `@`, `@src/`) shows the final list on the next frame (screenshot or frame dump per step).

## Done when

- Paired Rune/TUI screenshots (dark + light): location line with the Subagents chip; each popover kind open
  (kernels, shells, browser tabs, subagents) at the new width; right sidebar no longer has a Subagents section.
- Slash and file suggestions open and filter without animation (section above).
- `session.subagents` opens the popover in both clients (test); phone behaviour unchanged (still resources view).
- `cargo test` both clients, `interface/check_manifest.py` green; docs (`docs/` page for the sidebar/resources)
  updated. Merged, pins bumped in one Prime commit.
