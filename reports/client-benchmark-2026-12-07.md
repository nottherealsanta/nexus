# Client benchmark: NSH vs Rune (2026-12-07)

Release builds of the frozen NSH client (`nexus-nsh`) and the Rune client (`nexus-rune`) compared on one machine,
one Core and the same seeded data. Run on `hamming` (macOS 27, arm64, 10 cores, 60 Hz display) from a throwaway clone;
everything was deleted afterwards. Scripts and raw JSON are kept locally in `reports/client-benchmark-2026-12-07/`
(not committed: `reports/*/` is gitignored).

**Verdict:** at `3a3881b6`, Rune is better than NSH at scrolling and has a smaller native footprint, and the two
are equal when idle and while typing. NSH is still better while a long reply streams (Rune's tail lag and dropped frames).

## Setup

- Scratch `NEXUS10_HOME`, Core started by `scripts/bench_core.py` with a fake provider that streams a scripted reply;
  `scripts/seed_bench.py` seeds a 2,000-message session (Markdown, code, tables, tool calls) plus 10 short sessions.
- Web: headed Chrome 1440×900, temporary profile, driven over CDP (`scripts/bench.py`, `scripts/bench_scroll*.mjs`,
  `scripts/measure.mjs`). Native: `scripts/native_bench.py` (window detection via `CGWindowList`, RSS and CPU via `ps`).
- 3 runs per scenario; the tables give medians. Both clients open the session with the same switcher action
  (⌘K, `bench-long`, Enter), which adds about 0.75 s to both "timeline shown" times.

## Web results at `3a3881b6` (medians of 3)

| Scenario | NSH | Rune |
|---|---:|---:|
| First frame | 283 ms | 246 ms |
| Timeline shown | 1,270 ms | 1,190 ms |
| Idle script / task | 7.1 / 21.3 ms per s | 7.1 / 19.2 ms per s |
| Idle fps / frame p95 | 60 / 18.1 ms | 60 / 18.2 ms |
| Idle renderer CPU | 4.2% | 4.0% |
| Scroll p50 / p95 / p99 | 16.7 / 67.1 / 100.3 ms | 16.7 / 18.3 / 36.5 ms |
| Scroll dropped frames | 139 (44.0%) | 7 (3.6%) |
| Scroll script time | 3,758 ms | 1,714 ms |
| Scroll renderer CPU | 87.9% | 58.0% |
| Scroll layouts | 193 | 1 |
| Preload all 2,000 messages | 21.1 s | 22.5 s |
| Stream frame p50 / p95 / p99 | 16.7 / 18.2 / 18.6 ms | 16.7 / 33.4 / 33.4 ms |
| Stream dropped frames | 5 (1.0%) | 66 (12.8%) |
| Stream lag p50 / p95 / max | 47.8 / 72.0 / 79.6 ms | 77.2 / 726.7 / 939.2 ms |
| Stream script time | 1,850 ms | 5,736 ms |
| Stream renderer CPU | 38.9% | 76.4% |
| Typing p50 / p95 / p99 | 8.2 / 17.6 / 21.1 ms | 8.4 / 16.6 / 18.6 ms |
| JS heap / wasm / RSS | 14.6 / 29.4 / 652 MB | 3.7 / 33.7 / 639 MB |
| Growth, long session → +10 sessions (JS / wasm) | +2.3 / +4.7 MB | −0.3 / 0 MB |

## Native macOS at `3a3881b6` (medians of 3, best effort)

| Metric | NSH | Rune |
|---|---:|---:|
| Cold start to window | 949 ms | 1,120 ms |
| Warm start to window | 358 ms | 207 ms |
| Idle CPU / RSS | 0.2% / 161 MB | 0.0% / 138 MB |
| Streaming CPU | 48.9% | 40.7% |
| RSS after streaming | 191 MB | 139 MB |

Native scroll CPU is inconclusive: wheel events were posted, but without accessibility/screen-recording permission
the run could not confirm that the timeline moved. The windows differed (NSH 1200×800, Rune 1440×900).

## How the numbers were measured

- **Frames:** `requestAnimationFrame` intervals; dropped = intervals over 16.67 ms. Script/task/layout from CDP
  `Performance.getMetrics` deltas; renderer/GPU CPU from per-process CPU time deltas.
- **Scroll:** all 2,000 messages preloaded first (preload not scored), then 50 scripted wheel steps bottom → top.
- **Streaming:** a 1,200-token reply of unique tokens, one 8,000-character paragraph (deliberately harsh for
  Markdown reflow). Emission timestamps compared with visible tokens sampled every 50 ms; Rune's text is read from its
  accessibility DOM.
- **Memory:** forced GC before each read; wasm memory via a `WebAssembly.instantiate*`/`Instance` hook.
- **Typing:** 200 characters at 18 ms per key; keydown → next frame.

## History: before the Rune fixes (`fa866ac0`, single runs)

The first run (stopped part-way; raw data in `results/before-fixes/`) found Rune scrolling at p50/p95 50/100 ms
(about 20 fps even idle) and streamed text not shown until the reply finished (lag p50 4.7 s). Fixes:

- `72d590f6`: a resync flag left set made every SSE stream cancel itself (~300 ms reconnect loop), so live
  deltas almost never arrived.
- `fe3a2ef4`: a view rebuild every second at rest, scroll layout callbacks dirtying the view each frame, sticky
  headers forcing rebuilds, `clock_with` probing the system hour cycle per footer, quadratic `turn_meta`.
- `3a3881b6`: hidden sticky bars kept out of accessibility and input.

## Open

- **Rune streaming tail:** one long growing paragraph costs ~76% renderer CPU, ~30 fps p95 and ~0.7 s p95 lag;
  likely the whole live paragraph is re-laid out per delta.
- **NSH scrolling** stays expensive (whole-timeline layout per frame); NSH is frozen, so this is not planned.
