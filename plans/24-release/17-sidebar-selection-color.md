# 17 — Selected project tile and session row: a darker gray, distinct from borders (Rune + TUI + interface)

**Wave B** (after 00; nexus-rune branch rebases onto 11 before merging). Parallel with the others. Small.

## User report (2026-12-20)

> The border and the selected colour should not be the same; it does not look nice. Maybe a darker gray for the
> selection — the current selected, both for projects and sessions.

Screenshots: the selected project tile in the left rail ("N", "M") and the selected session row ("Routing Custom
Ports To Subdo…") are filled with a light gray that reads like the dividers/borders around them.

## Current state (read 2026-12-20)

- `interface/theme.toml`: dark `interactive.row_selected = "#363636"` ("selected/focused row, button or option"),
  `interactive.active = "#242424"` (commented "active sidebar block: selected project tile and session row" but not
  used for the selected state), `border.default = "#2a2a2a"`, `border.strong = "#4a4a50"`, `surface.sidebar =
  "#141414"`, `interactive.hover = "#1e1e1e"`. Light: `row_selected = "#deded9"`, `border.default = "#d4d5d2"`
  (also nearly the same), `active = "#ffffff"`, sidebar per `[light.surface]`. `fallback256` palettes mirror these
  (design pass 2 reconciled the counts; per-client count tests exist).
- Rune: project tile `nexus-rune/src/ui.rs:587` (`if current { tile.fill(t.row_selected) } else if keyed {
  tile.fill(t.active) }`); session row `ui.rs:1019–1034` (`fill(t.row_selected)` when selected). `row_selected` is
  also used by many other controls (pickers `ui.rs:3460`, group menu `1476`, archive toggle `749`, buttons `394`,
  `593`, …).
- TUI: same tokens via `nexus_interface::THEME`; find its project-tile and session-row selected fill.

## Design (decided)

- Add a dedicated token `interactive.sidebar_selected` (dark and light, plus `fallback256`) used **only** by the
  selected project tile and the selected session row (Subagents rows in the left sidebar too, for consistency).
  Other `row_selected` uses are unchanged.
- Dark: a darker gray between `hover` (#1e1e1e) and `border.default` (#2a2a2a) is not distinguishable enough;
  target ≈ `#262626`–`#282828` **and** change nothing else, or, if that still reads like the borders in screenshots,
  keep the fill at ≈ `#242424` (the existing `active` value) — the requirement is: clearly different from borders and
  dividers next to it, clearly different from hover, text contrast ≥ 4.5:1. Light: same rule against
  `border.default` #d4d5d2 (e.g. a slightly darker/warmer sand than the sidebar but not the border gray).
- Produce 2–3 candidate values per theme as screenshot pairs (rail + session list, selected + hovered + plain rows)
  and let the user pick before merging. Fix the stale comment on `active` (or retire `active` if the new token
  replaces its intended use; check other uses first: `ui.rs:587, 1022, 1141`).

## Done when

- The user picked the values from the candidate screenshots.
- Token added in `interface/theme.toml` (+ fallback256), validators pass (`interface/check_manifest.py` and the
  theme validator); both clients use it for project tiles and session rows; per-client palette-count tests updated.
- Screenshots dark + light, both clients; `cargo test` both green; merged; interface, TUI, Rune pins bumped in one
  Prime commit.
