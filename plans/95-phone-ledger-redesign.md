# 95 — Phone: the Ledger look, reliability and smoothness

**Status (2026-12-28): landed, not released.** Rune's `phone-better` (`ee6fac6`) is merged into its `origin/main` and pinned here.
Left: the user reported lag on the iPhone and has not yet confirmed the fix below.

## What the user asked for

"Work on making the phone rune client much better." Asked what that means, the user chose: fix what gets in the way,
smoother scrolling and streaming, finish the look, and a different design direction. Main complaint: "Look is off, needs to be
better". New phone abilities were not chosen. From three mockups (Air, Ledger, Signal) the user picked **Ledger**: dense and
precise, close to the desktop.

- Mockups: `reports/phone-directions/index.html` in the worktree `~/repos/wt/phone-better-rune` (gitignored). It needs HTTP, not `file://`: run
  `python3 -m http.server 8791 --bind 127.0.0.1` in the worktree.
- Spec: `docs/phone-design.md` in Rune, rewritten for Ledger.

## Done

**Look**
- One text edge at 20 px instead of 48; smaller type; OpenMono for times, counts, states and tool lines; lines, not cards.
- Every phone screen moved over: Sessions, conversation, approval, question, New session, composer, Manager, Files, Settings,
  Providers, Usage, pickers, session menu, pairing.
- Fixed title bars replace the collapsing large titles. The Sessions title is the project switcher and opens a sheet.
- A short running conversation now starts at the top; before, it rested on the composer.
- No names above turns (user, 2026-12-27). The user's message is the desktop's full-width band with a line at its left; the
  reply is plain text. The Manager transcript does the same.

**Reliability**
- "Wants to run bash" is no longer cut off by a long project name; `gpt-6-luna` shows in full at 320 and 390 px in the test screens.
- Editing a waiting message has a visible **Cancel**.
- The failure line now also shows warnings and any notice not recognised as good news (`Toast::doubtful`, `good_news` in
  `src/alerts.rs`), such as "Pick a model first" and raw Core errors.
- Unsent text is kept in browser storage per Core and restored after a reload (`src/saved_drafts.rs`, at most 256 KB). Web only:
  the native iOS app does not store it. Stored drafts no longer block the update's Reload.
- A review of the whole diff found four bugs, all in stored drafts, now fixed with five new tests:
  - after a Core switch, a reload could lose text; the stored copy now records its Core and is rewritten after a switch;
  - a phone opened in landscape never stored anything; the copy is now read on the first frame in the phone layout;
  - text over the limit, or a failed write, left an older copy to come back; that copy is now removed;
  - a deleted session's text stayed for ever; `session.deleted` now removes it.

## Checks (final code, 2026-12-27)

- Full suite on the pinned Rust 1.99.1: exit 0, no failures (library 1,036; `headless_smoke` 341). Rune web lint exits 0.
- Phone `check-apps`: 13 of 13 in WebKit and 13 of 13 in Chromium.
- Stored drafts in Chrome, at 390 x 844 and 844 x 390: typed text is stored, comes back after a reload, can be sent, and is then
  gone from storage and after a second reload.
- About 40 rendered phone screens reviewed at 320, 390 and 430 px, light and dark: no clear defect. Not rendered: larger text
  outside Usage and its Settings row, and Usage at 430 px.

### Smoothness

Two runs per build, three rounds each, 390 x 844, 4x CPU slowdown. The ranges overlap: no regression and no gain shown.

| Scrolling | Missed, 0.25 | Missed, Ledger |
| --- | --- | --- |
| Sessions list | 14.6 to 18.2% | 13.2 to 16.1% |
| Conversation | 5.0 to 8.3% | 5.3 to 7.6% |

**The missed-frame number in `?perf=1` is misleading for scrolling.** The app draws only when something changes, and the
counter treats a still frame at the start or end of a swipe as missed. The share is the same without the CPU slowdown. A probe that
recorded browser frames, app frames and finger movement together found, in both builds, no late browser frame and no frame
without an app frame while the finger moved. So the "under 3%" target cannot be judged with this counter. This is desktop Chrome, not an
iPhone.

## Left to do

- [ ] **Lag on the iPhone** (user, 2026-12-27; Low Power Mode off): scrolling Sessions and going back to it. The page built every
  row, and each row searched all sessions for its sub agents. Now sub agents are indexed once per model version and only rows
  near the screen are mounted. On the Mac (release, CPU only) with 2,476 sessions, the worst Back frame went from 48.35 to
  1.65 ms with archived sessions shown (666 rows), and from 2.25 to 0.76 ms without (4 rows). Not measured on an iPhone, and drawing cost is
  not covered. If lag remains, add a timing capture to the PWA and record which renderer the phone uses.
- [x] User decision: stored drafts stay (2026-12-27).
- [x] Smoothness runs, browser check of stored drafts, full suite, phone `check-apps`.
- [x] Commit, merge, pin, porting ledger and mobile scope.
- [ ] Try it on the user's iPhone over the PWA: insets, keyboard, haptics, VoiceOver, larger text, scrolling.
- [ ] Optional: make the `?perf=1` counter ignore frames where nothing moved.

## Worth knowing

- Known gaps in stored drafts, accepted for now: deleting a project, or a session deleted while the phone was offline, leaves
  the text stored; it was not checked whether deleting a session also reports its sub agents; if the first read happens
  while a waiting message is being edited, that session's stored text is not restored; after Core rejects the phone, nothing
  is stored until the next reload, even if it is paired again.

- Stored drafts put message text in the phone's browser storage. The saved Sessions list deliberately stores no messages, so
  this was a new choice; the user confirmed it. An unauthorised connection deletes the stored copy.
- `phone_approval_arguments_scroll_to_the_end…` failed because its helper passed the absolute clock as each frame's length.
  With real timing, all 54 probe taps on Allow once registered; the helper is fixed.
- `timeline_window.rs` height estimates include the speaker line. Without it, returning from Files landed 84 px off.
