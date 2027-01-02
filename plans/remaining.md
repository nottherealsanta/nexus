# Remaining work from plans 05–90

Everything still open in plans 05–90, gathered on 2027-01-02. The plan files are in [complete/](complete/) and keep the
design and history; where their status lines disagree with this file, this file is newer. Tick or delete an item here
when it lands. Plans 92 and later are still tracked in their own files ([README](README.md)).

**Tags:** `build` code or docs to write · `check` built, but no check or measurement is recorded · `decide` waits for
the user. Items were compared with the code and git history; no tests or live checks were run.

## [05 — Mobile client](complete/05-mobile-and-design.md)

The [mobile scope](complete/05-mobile-and-design.md#mobile-scope) in that file is still the rule. The phone client is
the PWA (2027-01-02); the native iOS checks are dropped.

- `check` The installed PWA on a real phone: safe areas, keyboard, gestures, microphone and audio, push, share sheet.
  Plan [95](95-phone-ledger-redesign.md) has the iPhone trial; do both together.

## [09 — Backlog](complete/09-backlog.md)

NSH items are dropped. The numbers are the plan's sections.

- `check` 9.1: real Core sessions (workspace controls, sign-in, steer/queue/interrupt order, project isolation,
  real-provider child), OSC 7501 reconnect, dictation on a real device, Ghostty drawing, runtime screenshots.
- `check` 9.2–9.4: TUI editor, file and Git checks and performance; turn usage and model rows; TUI paint cost and
  input latency.
- `build` 9.5: list and clear session grants; provider-limit settings. `decide` whether grants persist.
- `build` 9.6: TUI spinner variants and group-fold animation; finish TUI follow/anchor tests. `check` empty, error,
  offline, keyboard, focus and touch states in both clients.
- `build` 9.7: audit navigation and pickers; finish sub agent completion and token details; open an agent card's file.
- `build` 9.9: Skills and Hooks settings panes. `check` real device-flow and browser sign-in.
- `build` 9.11–9.12: TUI `path:line` and OSC 8 links, session info fields, OSC notifications and focus. `check` real
  terminals, OSC 52, Cmd+arrow, project rail drag.
- `build` 9.13–9.15: `allowed-tools` policy, MCP resource and prompt UI, hooks timeline rows, worktree integrate
  controls. `decide` what archive and delete clean up.
- `build` 9.14, 9.16: Gemini replayable reasoning and other provider conversions; retry on network change; durable
  background job output; export clipping; queued-draft cancel and notice levels on the Rune phone. `decide` stronger
  sandboxing for read-only agents.
- `build` 9.16/9.20: a shared Cargo build folder can run another worktree's binary; use private folders until fixed.
- `build` 9.18–9.19: inspector job timing lane, kernel and job links, nested `code` timings; TUI Mermaid edges that
  cross boxes.
- `check` 9.17, 9.21: retention and history recovery on the Rust Core; the full-disk warning in both clients.

## [24 — Release 0.24.0](complete/24-release/README.md)

- `check` macOS "Fill code from Messages" banner is gone (needs a real SMS code; [25/12](complete/25-release/12-carried-checks.md)).
- `check` Screenshots or live checks never recorded for steps 14, 19 and 20 (sub agent interrupt, live duration,
  resizable sidebars).

## [25 — Release 0.25.0](complete/25-release/README.md)

The [client rule](complete/25-release/README.md#client-rule-user-2026-12-22) in that file is still the rule.

- `build` Homepage feature list and README screenshots for the IDE work (25/10).
- `build` LSP: TypeScript/JavaScript, then Go, C, C++ and Swift (25/16).
- `build` Move three Rune-only theme tokens (scrim, speaking violet, working green) into `interface` (25/24).
- `build` Fewer worktree-list requests; TUI "Needs you" marks from the shared source, if they are not already (25/25).
- `check` Rune history position jump on a detail change (25/19); phone smoothness and build timings (25/24).
- `check` Two real provider accounts (25/23, needs your sign-in).
- `check` By hand: web Cmd+P (25/02), Git history, blame and line staging (25/07), macOS window drag and notification
  paths (25/09), dictation and a Rune call beside the TUI (25/14), quote selection in real browsers (25/17), Rune
  hover, focus and motion (25/18).
- `check` Two flaky Rune tests and a hovered Mermaid edge label (25/21); real Core overhead and TUI CPU (25/22).
- `decide` Editor LSP features (25/08); agent instructions about exit codes hidden by `| tail` (25/25).
- `decide` GitHub CI is not green (25/10). CI was deferred on 2026-11-04; say if that changed.

## [26 — The Core in Rust](complete/26_release/README.md)

- `check` Use it daily for some days, then:
- `build` Step 7: remove the Python Core (`nexus-core/nexus`) and its tests.
- `build` Unknown model with an effort says "unsupported effort"; refused `web_search` says "no matching results";
  `nexus check` needs numpy; two Rust requests send no `User-Agent`.
- `check` The [not verified list](complete/26_release/status.md#not-verified): providers and sign-ins, real voice,
  browsers, Linux and Intel builds, long uptime, large or full disks.

## [27 — Manager inspector](complete/27-manager-inspector.md)

Not started.

- `build` Per-turn inspector (input, context, decisions, output, timing) with a bounded, redacted Core endpoint.
- `decide` Whether the Manager context dialog folds into it.

## [54 — Standalone recorder](complete/54-standalone-recorder.md)

The Core service and both clients are built.

- `build` Web: persistent spool (IndexedDB) and cross-tab lock.
- `check` Real microphone and model measurements; 10 and 60 minute recordings; crash, reconnect, full disk and device
  removal recovery; paired screenshots.

## [58 — Projects over SSH](complete/58-ssh-remote-projects.md)

- `decide` Approve milestone A. `build` Then milestones A–J; nothing is built.

## [65 — Auto model pick](complete/65-auto-model-pick.md)

**Not built.** Agent model pools exist, but a sub agent's model is still picked at random
(`nexus-core/crates/nx-runtime/src/sessions.rs`, `pick`). The plan's file paths are for the Python Core.

- `decide` Build it or drop it.
- `build` Usage scorer, preferred model, auto/random setting, wrap-up when a provider runs low, reset-credit advice.

## [67 — CEF browser engine](complete/67-cef-browser.md) and [68 — Browser modes](complete/68-browser-modes.md)

Done on macOS.

- `build` Linux and Windows engines. The engine repository has platform code but only macOS build scripts, and its
  releases are macOS only, so there is nothing to check yet. Needs build and package scripts, a Linux and a Windows
  machine, and Rune's native pane there.
- `check` Real hardware: multiple displays, sleep/wake, engine restart, IME, clipboard, downloads, video, long
  sessions.
- `check` Live comment gestures and animation pause in Rune; attaching to each real browser brand.

## [71 — Core stalls](complete/71-core-loop-stalls.md)

The remaining audit was for the Python Core and no longer applies.

- `check` Measure stalls on the Rust Core in normal use.

## [81 — Session outcomes](complete/81-session-outcomes.md)

- `decide` Keep or drop. What is left is the long stream diagnosis and a trial of waiting on background jobs; its other
  items depended on the dropped harness research.

## [82 — Attach a terminal to a session](complete/82-terminal-session-attach.md)

- `decide` Questions Q1–Q5. `build` Then attachment state, timeline marker, read tool and both clients.

## [83 — Wake word](complete/83-wake-word.md)

Built for Rune; removed from the TUI on purpose.

- `check` False alarms and misses on your recordings; idle CPU; handover between clients; no wake while it speaks.

## [87 — Manager as one assistant](complete/87-manager-one-assistant.md)

- `decide` Whether to write a new evaluation for the current voice modes (the planned one used LFM).
- `decide` Design of dynamic on-screen content, before any code.

## [88 — Voice front](complete/88-duplex-voice-front.md)

- `build` Weather: up to 16 days, home location from memory, better place matching.
- `decide` Whether the Manager delegation model replaces the planned fast voice tools.
- `check` Spoken Manager work, barge-in, timeline order, low effort for voice, confirmation before opening a project,
  latency.

## [89 — Token efficiency](complete/89-token-efficiency.md)

- `check` Run `scripts/token-usage-report` after a week of Rust Core use (due about 2027-01-03).

## [90 — Rune desktop UX](complete/90-rune-ux-overhaul.md)

- `build` Keyboard route to the timeline rail marks, or accept `turn.go_to`.
- `check` Paired light and dark screenshots, keyboard journeys, TUI sub agent rows.
- `decide` Looser paragraph leading and neutral initial tiles.

## Follow-ups of earlier completed plans

- [60](complete/60-edit-line-ranges.md): `check` live line-range edits per model family; re-measure shell edits.
- [64](complete/64-rune-client.md): `build` handle `session.wire_toggle` or remove it from the phone's list.
- [66](complete/66-ghostty-terminal.md): `build` drag auto-scroll past the pane edge. `check` vim, htop, less and
  `nexus` live; the OSC 8 mismatch. `decide` opening file references.
- [69](complete/69-composable-split.md): `build` `rune_build_web` still uses `references/rune`. `check` Rune on Linux;
  the flaky phone-list test. `decide` crates.io.
- [72](complete/72-code-tool-usage.md), [74](complete/74-tool-usage-improvements.md): `check` rerun the code and tool
  usage reports (overdue).
- [73](complete/73-code-shared-tree-data.md): `check` whether agents use `share` (from 2027-01-09).
- 52, 61, 62 (removed plans, in git history): `check` real sign-in and model pick from the tour and the first image
  download; agent customising after a restart; headed browser, real Chrome and window placement.

## Dropped

Kept in [complete/](complete/) for reference; not to be worked on.

- **75–80 harness research** (user, 2027-01-02: too old).
- **84, 86** LFM voice: the mode was removed. The same goes for the LFM checks left in 85.
- **57 phone overhaul** (user, 2027-01-02: done by later work). Desktop presence is built. Its unbuilt ideas go with
  it: Manager card board, swipe actions on rows, settings search, haptics, transcript sharing, phone automations list.
- **05** native iOS device checks and NSH parity work.
