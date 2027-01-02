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
- Dark: darker than today's #363636, as the user asked — candidates around `#222222`–`#262626` (the existing
  `active` value #242424 is one). Requirement: reads as a selection, not as a border/divider next to it; visibly
  different from `hover` (#1e1e1e) — if the two get too close, nudge `hover` darker rather than the selection
  lighter; text contrast ≥ 4.5:1. Light: same rule against `border.default` #d4d5d2.
- Produce 2–3 candidate values per theme as screenshot pairs (rail + session list, selected + hovered + plain rows)
  and let the user pick before merging. Fix the stale comment on `active` (or retire `active` if the new token
  replaces its intended use; check other uses first: `ui.rs:587, 1022, 1141`).

## Done when

- The user picked the values from the candidate screenshots.
- Token added in `interface/theme.toml` (+ fallback256), validators pass (`interface/check_manifest.py` and the
  theme validator); both clients use it for project tiles and session rows; per-client palette-count tests updated.
- Screenshots dark + light, both clients; `cargo test` both green; merged; interface, TUI, Rune pins bumped in one
  Prime commit.

## Landed (2026-12-20)

- User picked **dark `interactive.sidebar_selected = #222222`** with **`interactive.hover = #181818`**, and
  **light `interactive.sidebar_selected = #e5e5e0`** with **`interactive.hover = #f0f0ed`**. Fallback256 maps the
  selections to 235 (dark) and 254 (light); the hover fallbacks are 234 (dark) and 255 (light), distinct from the
  selections; fallback16 and monochrome keep selection and hover on separate tiers.
- Interface `9a5a9ad` (`nexus-interface` main), Rune `1a60c8a`, TUI `db638bb`; pins bumped in Prime.
