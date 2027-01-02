# 04 — Kernel information on click (Rune + TUI)

**Status:** Done (2026-12-20): nexus-rune `7ca4c08`, nexus-tui `acfd446`; Core adds wall-clock `last_used_at` to kernel metadata (this Prime change).

**After:** 03 (same files). User request (2026-12-20): "show some information when clicked on kernel."

## Current state (scout)

- Rune: a kernel row in the resources popover/dialog shows id, busy/idle, cell count and variable names; pressing it
  calls `toggle_expanded(s, index)` (`nexus-rune/src/resources_ui.rs:317–348`, `kernel_detail` l.166); data from
  `GET /api/kernel?summary=1` (`nexus-rune/src/resources.rs:117–125, 203–228`).
- Core: `GET /api/kernel?summary=1` (no cells), `GET /api/kernel/{id}` (full metadata incl. cells), `DELETE
  /api/kernel/{id}` (`nexus-core/nexus/server.py:2970–2983, 3288–3289`; fields in `nexus-core/nexus/kernels.py:140–148`:
  id, creator, created/last-used, cell count, busy, users, variables, clipped-cell count).
- TUI kernel row click behaviour not verified — check first.
- First, reproduce what the user sees: click the kernel chip and a kernel row in a running Rune with a scratch Core
  that has a kernel. If clicking does nothing visible (e.g. the chip or row is not wired, or the expansion is clipped),
  that is the bug to fix.

## Design (decided)

Clicking a kernel (row in the popover, or the chip when there is exactly one kernel) opens its details panel:
- Header: kernel id, state (busy/idle with live mark), created and last used (relative times).
- Who: creator session and other sessions using it (names, clickable to open the session).
- Variables: names with type/short repr if Core provides them (only what `/api/kernel/{id}` returns; no Core change
  unless a field is clearly missing — report it).
- Recent cells: the last 3–5 cells (code first lines, status, duration if present), fetched with `GET
  /api/kernel/{id}` on open; note clipped cells.
- Action: "Delete kernel" (existing `DELETE`), with confirmation.
Same information in the TUI's details view.

## Done when

- Paired screenshots of the kernel details in both clients (dark + light) with a real scratch kernel.
- Tests: opening details fetches `/api/kernel/{id}` once and renders cells/variables; delete confirms.
- Merged, pins bumped.
