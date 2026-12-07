# 68 — Three browser modes, shared control, Agentation-style comments

State: **Planning, decisions taken** (user, 2026-12-07). Builds on [67](67-cef-browser.md) (CEF engine, macOS).

## The three modes

| # | Mode | What it is | Today |
| --- | --- | --- | --- |
| 1 | **Shown Nexus browser** | Nexus's CEF browser, shown to the user as a Rune tab (or the standalone `--browser-window` for TUI-only users). Agent and user both use it; the user can comment. | Works on macOS (67 steps 1–6) |
| 2 | **Background Nexus browser** | Same engine, profile and tabs as mode 1, just not shown. A full browser, not a degraded headless one; it can be shown at any time. | Same engine on macOS CEF; legacy path's `--headless=new` cannot be shown (67 step 7/8) |
| 3 | **User's browser** | Nexus controls the user's own Chromium-based browser (Chrome, Brave, Edge, Arc, Vivaldi, Chromium…) chosen in Settings. | Google Chrome only (`browser: "chrome"`, `find_browser(chrome_only=True)`) |

## Decisions (user, 2026-12-07)

- **D1 Visibility.** Nexus browser pages start **hidden** (mode 2). The agent shows one with `show_browser()` (or by bringing a tab to the front). When shown with the Rune macOS app connected, the page opens as a focused Rune Browser tab and no standalone window; without the app, the standalone window opens.
- **D2 Control is shared, no handover.** Remove *Take control / Hand back* and the "Hand the browser back?" approval. If the user has used a tab within ~1.5 s, an agent action waits until the user pauses (soft yield), then runs. No buttons, no prompts. A faint agent cursor/highlight shows where the agent acts. (Chosen over fully concurrent control so agent clicks never land mid-typing.)
- **D3 Comment mode input does not reach the page.** While comment mode is on, Rune stops forwarding pointer/keys to the page. Rune draws the hover, drag rectangle and markers natively and asks Core what is at a point or inside a rectangle. (Fixes: dragging in comment mode clicked and dragged the page.)
- **D4 Agentation-style toolbar** (ref: github.com/benjitaylor/agentation), top centre of the browser tab: a collapsed pill that expands; click = element, drag = the elements inside the rectangle (the area itself if it is empty), Cmd-click multi-select, annotate selected text, pause animations/videos, numbered markers, a pending list, **Send all**. Rune macOS browser tab and the standalone window only.
- **D5 User browser = attach to the running browser with the real profile.** The user enables the browser's own remote debugging once (Chrome 136+ blocks `--remote-debugging-port` on the default profile; the in-browser remote-debugging toggle with its consent prompt is the path). No separate profile and no extension. Brand support varies and must be verified per brand.
- **D6 Settings for mode 3:** a list of detected Chromium browsers plus a custom executable path. Rows in `interface/manifest.toml`, rendered in TUI and Rune.
- **D7 Tool naming:** `browser: "nexus" | "user"`; `"user"` means whichever browser Settings selects. The existing approval rule (grant or `always_allow_…`) carries over with the setting renamed. The tool schema change lands at declaration time only (prefix rule in AGENTS.md).

## Steps

1. [ ] Show/hide semantics (D1): pages start hidden; Rune tab on show; standalone window only without the app. *(in progress with the item-2 build: Rune tab instead of the standalone window)*
2. [x] Soft-yield shared control (D2): Core `browser.py`/`runtime.py` control state and approval removed; Rune `browser_ui.rs`, `browser_live/viewer.rs` input gating; agent-activity marker; docs/tools.md handover section rewritten. Core waits while the session's tab has user input within 1.5 s and fails after 30 s of continuous input; `browser.activity` drives the marker and the yield pill; the extension bar and background worker no longer take or hand back. The TUI's hand-back approval-card variant is gone too.
3. [ ] Native comment mode + Agentation toolbar (D3, D4): Core hit-test endpoints (point, rect, text selection, pause animations); Rune `browser_comment.rs` overlay/toolbar/pending list; picker JS reduced to what is still needed.
   - **Core side done (2026-12-07).** `browser_hittest.py` / `browser_hittest.js` run a guarded hit tester in the
     `nexus-hittest` isolated world on Core's engine CDP connection (no DOM, no input forwarding, main world cannot
     call it). Routes next to the picker, loopback + main token like `/pick`: `POST …/hit-test/point {x,y}`,
     `…/hit-test/rect {x,y,w,h}`, `…/selection {start?,end?}` (sets the page selection from caret points without a
     mouse event, so it works with forwarded input off), `…/animations {action: pause|resume|state}`. Responses are
     viewport CSS px with `latency_ms` (in-page) and `roundtrip_ms` (CDP included). `…/comment` now also renders
     `kind: "group"` (1–20 elements) and `kind: "text"` selection pins in the existing chip style; element and
     region pins are unchanged. Docs: tools.md, api.md. Real-engine probe in `tests/test_browser_hittest_real.py`.
   - **Rune toolbar branch (2026-12-07).** A collapsible native comment toolbar adds the pending list, animation controls and send/clear actions; integration with the parallel native overlay work remains to be merged and verified.
   - **Rune side next.** While Rune draws the overlay natively the page-side picker UI is redundant: once it
     switches, delete the hover highlight, drag rectangle, pin boxes/badges, mouse/click/key listeners, scroll/resize
     redraw and `browser.pick` emission from `browser_picker.js`, and the `/pick` mode/clear routes if nothing else
     uses them; keep only what voice/comment delivery still needs.
   - **Rune interaction work (2026-12-07):** the native overlay handles point, rectangle/group, Cmd-click group,
     and Option-drag text pins; surface input including IME and wheel is blocked during comment mode. Scrolling is
     deliberately disabled until native viewport pins can track page scroll. The legacy viewer input queue must be
     removed by step 2 so input queued before entering comment mode cannot arrive afterward. The user accepted this
     temporary race on 2026-12-07 while step 2 is pending. Toolbar and picker cleanup remain separate work.
4. [x] User browser (D5–D7): brand detection (macOS first), Settings rows, `"user"` tool value, attach via the running browser's remote debugging, clear errors. All eight macOS profiles are covered with mock endpoints; live attach and each brand's toggle remain unverified. Custom executables use an explicit user-data directory (user decision 2026-12-07).
5. [ ] Docs: docs/tools.md, porting-ledger rows for the removed handover and `chrome` → `user`.

## Not verified

- Which brands expose the in-browser remote-debugging toggle (Brave, Edge, Arc, Vivaldi) — check on real installs in step 4.
