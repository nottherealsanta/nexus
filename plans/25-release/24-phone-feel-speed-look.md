# 25/24 — Phone: native feel, speed and character

**Status:** In progress 2026-12-25: smoothness, design A on every screen, loading and Usage are built and reviewed; being combined on
Rune `25/phone`, with sheets and keyboard on `25/phone-sheets`. Then the user's preview. **Required for 0.25** (user, 2026-12-25), so
09 waits for it. The user tried the preview (feel and faster opening, old look) on the iPhone: "looks good". Merge order:
`25/phone-feel`, `25/phone-smooth`, `25/phone-look`, `25/phone-load` (all in nexus-rune).

User request (2026-12-25): "Make the phone UI much much better please". Asked what bothers them most, the user chose:
it doesn't feel native (motion, scrolling, gestures, keyboard), it is slow to open or laggy, and it looks plain or boxy.
They did **not** choose density, readability or missing features. This follows yesterday's approved redesign
([18](18-rune-visual-polish.md)); another round of general polish is not the answer.

Scope: Rune's phone client (PWA first, since the user uses it; iOS shares the code). Existing screens and flows only; a new
phone capability still needs the user's approval ([mobile scope](../05-mobile-and-design.md#mobile-scope)).

## Steps

- [ ] 24.1 **Speed, measured first.** Cold and warm start of the PWA, download size, time to first useful screen, frame
  times while scrolling and streaming. Fix the largest measured costs; record before and after.
  - Measured 2026-12-25 (headless Chrome, CPU 4x, 20 Mbit/s, 40 ms; medians of 3; no real iPhone yet): Sessions list after
    5.2 s cold and 1.0–1.45 s warm. Each launch loads the last conversation three times (1.35 MB on the wire) and all its
    images (5.8 MB in that session) behind the list. The program is 9.1 MB on the wire, fetched after each new build.
    Running sessions keep about 35 frames/s going while nothing is touched.
  - [x] 24.1a Load a conversation only when it is shown, once, and only images near the screen (`25/phone-speed`, merged into
    `25/phone-feel`)
  - [x] 24.1b Draw the last known Sessions list at once, marked as updating, then replace it; drop the second `/api/info`
  - [x] 24.1c Service worker serves the script files it already caches
  - [x] 24.1d Fewer frames while idle: 32 to 11 a second with a session running
  - After a–d (same method): warm start 1.5 s to 0.7 s, bytes at a warm launch 7.6 MB to 0.4 MB, conversation loads behind
    the list 3 to 0. Cold start unchanged: it is the download.
  - [~] 24.1e **Smoothness** (`25/phone-smooth`, WIP). p95 frame CPU at 4x: opening a long conversation 301 to 17 ms, scroll
    49 to 5, fling 57 to 6, streaming 81 to 7, typing 6 to 2; no long tasks left. The target of under 3% missed frames is
    mostly not met (scroll 19%). Rows are built only near the screen, on the phone only. `?perf=1` shows a readout. Open:
    `the_phone_failure_line_does_not_move_a_reader_who_scrolled_up` fails, later test files and the web lint were not run,
    README and some tests missing.
  - [ ] 24.1f **Build settings.** Brotli size: `z` 9.27 MB, `z` + SIMD + wasm-opt 9.47, `s` 11.18, `2` 12.70, `3` 12.75. The
    iPhone gets about 0.9 MB/s, so stay near 9 MB: `z` with speed settings only for the drawing crates is untested. Frame
    times per setting were not compared. The setting lives in `scripts/nexus` (`rune_build_web`).
  - [x] 24.1g **Loading** (Rune `25/phone-load` `84243db`, nexus-nsh `25/pwa-precompressed` `88c419d`; merges after design A).
    Found on the iPhone: 14 s of a small "Loading…", and the program downloaded twice on a first visit. Now, in Chrome and
    Playwright WebKit at 0.9 MB/s: one download with real progress (9.8 s brotli, 13.4 s gzip), later starts about 0.25 s
    without a download, updates in the background, **Try again**. With unsent text **Reload** does not switch builds: drafts
    are not saved across a reload. Repeat first visit, second visit and Reload on the combined phone build. The small change to
    frozen NSH's host was mentioned to the user.
- [ ] 24.2 **Feel, inventory first.** Page push and back that follows the finger, sheets that drag closed, scrolling with
  momentum and edge behavior, press feedback, keyboard movement. What Rune already offers, what is missing.
  - Inventory done 2026-12-25: the pinned framework already offers finger-following drags, velocity, sheets and live
    transforms; the phone does not use them. Back only triggers on release, pages switch instantly, menus have no drag.
  - [x] 24.2a Push/back that follows the finger, kept list positions, collapsing title, touch feedback (`25/phone-feel`
    `86525f2`, 1,607 tests before the merge with speed; 79 phone tests after)
  - [ ] 24.2b Session, project and picker menus as sheets that drag closed (step 5 of the design build)
  - [ ] 24.2c Keyboard: conversation keeps its place, dismissing by dragging (step 8 of the design build)
  - Not planned: swipe actions on rows. They would be a new interaction and need the user's approval.
- [x] 24.3 **Look: two directions as mockups.** The user chose A, "Open page" ("good, but can be better"); version 2 answers
  that: no boxes, one text edge, own messages marked by a bar, live dot matrix beside running sessions, the Manager's field at
  full width and violet when speaking. Sheets: `reports/25-phone-design/` (local). Spec: `docs/phone-design.md` on
  `25/phone-look`. The user has not seen version 2 yet.
- [~] 24.4 Build it. Done on Rune `25/phone` (`5f20d5e`, 1,645 tests; desktop images identical): every screen. In progress: 5
  draggable sheets, 8 keyboard. Three theme tokens are defined in Rune for now (scrim, speaking violet, working green); move them to
  the interface.
- [~] 24.5 Check on the user's phone over the PWA; list what only a device can show. First preview done; test each build in
  WebKit first.
- [~] 24.6 **Usage on the phone** (user request 2026-12-25; Rune `25/phone-usage`): Settings › **Usage** opens a read-only page with
  each account's limits, time to reset, reserve, credits, notes and errors from `/api/usage`, and **Refresh**. The row shows the lowest
  remaining limit.

## Acceptance

- Measured start and scroll numbers before and after, on the same machine and build settings.
- The user picked the direction and tried it on their phone.
- Reduced motion, larger text, light and dark, 320–430 pt still work; desktop is unchanged.
