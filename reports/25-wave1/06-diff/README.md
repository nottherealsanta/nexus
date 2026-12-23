# 06 — Diff viewer (Rune) screenshots

Captured 2026-12-23 against an isolated scratch Core from `reports/25-baseline/seed.sh` (port 47961), with an
extra committed-then-edited `src/long.rs` (for collapsed unchanged regions) and the extra single-file edit turn
from `seed_edit.py` (so the tool-edit tab is distinct from the multi-file view). No provider calls, no real home.

| File | State |
| --- | --- |
| `side-by-side-{light,dark}.png` | Git diff of `src/long.rs`: side-by-side, word highlights, collapsed regions, `+3 −3`, position `2 of 3` after one next-change tap, remembered split layout; current change 2 keeps its red/green lines and has accent bars at the left of both columns |
| `inline-{light,dark}.png` | Same diff with remembered inline layout: word highlights, collapsed regions, `Expand N lines` plus ±20; current change 1 has a left-edge accent bar |
| `expanded-{light,dark}.png` | Same side-by-side diff after tapping `Expand 22 lines`: the whole leading region is visible; current change 1 has accent bars in both columns |
| `tool-edit-{light,dark}.png` | `Open diff` on the single-file edit row: `main.rs`, stored hunks only, `+1 −1`, `1 of 1`, honest "only stored hunks" note, accent bars on the current change |
| `multi-file-{light,dark}.png` | `Open changes` on the activity row: stacked collapsible `nexus-core/nexus/loader.py` and `nexus-core/tests/test_loader.py`, per-file `+N −M`, total `+12 −1`; current change 1 is marked by accent bars instead of olive/brown tint |
| `narrow-{light,dark}.png` | 860 px window with remembered split: inline is forced and the toggle says `Inline · side-by-side needs ≥1100 px` |

Re-run with `reports/25-wave1/06-diff/capture.sh "$ROOT"` after seeding; for the single-file edit turn, with the
scratch Core stopped run `seed_edit.py <session>` (it uses the scratch `NEXUS10_HOME`).
