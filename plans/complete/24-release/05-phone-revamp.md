# 05 — Phone UI revamp (Rune phone / PWA / iOS)

**After:** 00 (may start before). **Parallel with:** 02, 03, 01. Rune only (the TUI has no phone).

## User request (2026-12-20)

> We need to revamp how the phone UI looks. It hasn't caught up to the current version of our Rune client. For the
> Manager give it the same animation as the ones we have right now in the macOS and web app. Also the phone client
> has to look better.

User approval recorded here: the Manager dot-field animation on the phone (add it to the mobile scope list in
`plans/complete/05-mobile-and-design.md` and the decision log). This is a **visual** revamp of the existing phone scope
(Sessions, Manager, Settings; messages, replies, compact tool groups, approved subagent cards); any new phone
feature still needs the user's yes (plan 57 holds the candidates) — list ideas, do not build them.

## Current state (scout)

- Phone layout rule and three bottom tabs: `nexus-rune/src/phone.rs:19–30, 52–59` (iPhone detection, < 600 px +
  touch; iPad uses desktop). Views: `nexus-rune/src/phone_ui.rs`.
- Desktop Manager animation: animated dot field in `nexus-rune/src/manager_ui.rs:126–190, 676–731`, mounted in the
  workspace header by `ui.rs:475–500`. The phone Manager page does not use it.
- Desktop has had design passes 1–2 and plan 90 (UX overhaul) and 93 (settings design); the phone has not.
- Phone voice work is on branches `phonevoice` / `ios-voice-rune` and stopped by the user — do not merge or resume it.

## First: the iOS build is broken (found in step 11, 2026-12-20)

`nexus ios` does not build, before and after the rune bump: `nexus-rune/src/app.rs:885` uses `crate::browser_window`,
which is macOS-only. Gate that use (and anything else the iOS target trips on) with the same `cfg` as the module,
and get `nexus ios` building before the revamp. Commit it separately so it can merge on its own.

**Fixed 2026-12-20 (nexus-rune `2ca06ce`):** `app.rs:885` gates `browser_window` behind its macOS cfg; the iOS
simulator bundle builds and `cargo check --target aarch64-apple-ios-sim` is green. The real-device
check was dropped on 2027-01-02, never launched: the phone client stays the PWA
([why](../25-release/12-carried-checks.md)).

## Do

### Audit (2026-12-20, before any edit)

Captured with `tests/phone_revamp_snapshots.rs` (Rune `--snap`, fake Core, `NEXUS_RUNE_SNAP_DIR=/private/tmp/p24-05/before`):
390×844 and 430×932 dark + light for sessions, conversation (tool group + subagent card), composer with a draft,
Manager idle / listening / thinking / speaking, Settings; desktop 1440×900 dark + light conversation (header dot
field). Screens and gaps:

- **Manager (biggest gap):** no dot field at all — the header carries a tiny braille text wave (`manager-indicator-wave`,
  10 cells, ~80 px) that reads as a faint dotted line; the rest of the page is a large empty void between the intro and
  composer. Desktop's animated dot matrix (9 rows, blue/violet/green states, idle/WakeOn/Working) is absent. The live
  states also duplicate the state word (header "Listening" and a second "Listening" line below it).
- **Radii / cards vs desktop tokens:** phone cards still use NSH-era large radii (10 for menus/consent/cards, 16 for
  Manager bubbles, 20 for composer-input pill); current Rune desktop draws timeline cards at 4, controls/pickers at
  8, settings cards at 12. The approval card, tool group, subagent row, handoff card and code block already read as
  desktop; the consent card, Manager card, callout, project menu, Files rows and Settings root cards do not.
- **Tab bar:** the selected tab is a full-cell grey block (focus_selected fill) touching the bar's sides, reading as a
  pressed key rather than the desktop's compact raised selection; top hairline is there and safe-area bottom padding
  is carried, but items sit edge-to-edge with only 4 px outer padding and no selected icon weight/accent distinction.
- **Headers:** root titles (20/26 display) are clear; pushed pages (Settings section, Files) use 16/21 and no
  consistent hairline/height rhythm. Conversation header is fine (back/files/menu 44 pt targets). Manager header will
  lose the braille wave when the dot field lands.
- **Type scale / spacing:** phone scale (20/26, 16/21, 15/21, 13/18, 11/15) is close to desktop; session section
  headings and rows are tight (4 px row padding, 24 px section top), the waiting-approval block reads well.
  Empty states are plain centred text without the desktop's quiet glyph/tone treatment.
- **Colours / tokens:** all colours already come from `Tokens` (`interface/theme.toml` via `theme.rs`); no hardcoded
  hex found in `phone_ui.rs`. Light `band` user message is nearly invisible against canvas (white on #FCFCFC);
  the left rule carries it, matching desktop.
- **Icons:** desktop-sized 14–22 glyphs used consistently; tab icons 24 and approval `◆`/spinner marks match
  desktop. Tab badge (waiting count) is fine.
- **Timeline rows / tool group / subagent card:** tool group and subagent card already match desktop (collapsed
  disclosure, counts, +/-, status word, agent-coloured grid mark, meta line). Touch target of the subagent card is
  44 pt; tool group is non-interactive (always collapsed).
- **Composer:** matches desktop (same `composer_kit`, `composer_corners`, borderless chips, provider mark, square
  32 px send/stop inside a 44 pt target, 24 px line pitch). No gap beyond radius of chips/popovers.
- **Transitions / reduced motion:** popups already slide through the composer edge; dot field must respect
  reduced motion like desktop (`reduced_motion` / config). No other phone animation gaps.
- **Safe areas:** `safe_area()` top/right/left and bottom inset are applied on the phone shell; tab bar carries
  `safe_bottom`; conversation carries `safe_bottom`/keyboard inset. Keep as is while touching headers.

### Do (plan)

1. **Audit.** Capture the phone at 390×844 and 430×932 (dark + light) for: session list, a session with tool groups
   and a subagent card, the composer, Manager page (idle, listening/thinking, speaking states), Settings. Capture the
   desktop equivalents. Write the gap list (type scale, spacing, colours/tokens, icons, headers, cards, composer,
   tab bar, empty states, transitions) into this file before editing. Use Rune `--snap` with a phone size; if `--snap`
   cannot produce the phone layout, use the hidden phone browser (`new_phone_tab`) on `nexus web` with a scratch
   Core — not ad-hoc Playwright.
2. **Manager animation.** Extract the dot field from `manager_ui.rs` into a function usable at any size without
   changing desktop output (desktop screenshots before/after must match), and use it on the phone Manager page as
   the central visual, with the same states/colours as desktop.
3. **Look.** Bring phone styling to the desktop's current tokens and components: same theme tokens from
   `interface/theme.toml`, desktop timeline row styles scaled for touch (≥ 44 pt targets), desktop tool-group and
   subagent-card look, composer matching desktop's, refined tab bar and headers, safe-area insets on iOS.
4. Update `plans/complete/05-mobile-and-design.md` (scope list + decision log) and `plans/complete/57-phone-overhaul.md` (what this
   step covered).

## Done when

- Before/after phone screenshots for every audited screen (dark + light), and desktop Manager before/after identical.
- Manager page shows the animated dot field reacting to Manager state.
- `cargo test` in nexus-rune green; the PWA builds (`nexus pwa` / the build script) and `nexus ios` builds; one
  check on a real phone if the user is available (otherwise say it is unverified on device).
- Merged to nexus-rune `origin/main`, pin bumped.
