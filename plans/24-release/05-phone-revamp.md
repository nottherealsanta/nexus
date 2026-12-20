# 05 — Phone UI revamp (Rune phone / PWA / iOS)

**After:** 00 (may start before). **Parallel with:** 02, 03, 01. Rune only (the TUI has no phone).

## User request (2026-12-20)

> We need to revamp how the phone UI looks. It hasn't caught up to the current version of our Rune client. For the
> Manager give it the same animation as the ones we have right now in the macOS and web app. Also the phone client
> has to look better.

User approval recorded here: the Manager dot-field animation on the phone (add it to the mobile scope list in
`plans/05-mobile-and-design.md` and the decision log). This is a **visual** revamp of the existing phone scope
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

## Do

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
4. Update `plans/05-mobile-and-design.md` (scope list + decision log) and `plans/57-phone-overhaul.md` (what this
   step covered).

## Done when

- Before/after phone screenshots for every audited screen (dark + light), and desktop Manager before/after identical.
- Manager page shows the animated dot field reacting to Manager state.
- `cargo test` in nexus-rune green; the PWA builds (`nexus pwa` / the build script) and `nexus ios` builds; one
  check on a real phone if the user is available (otherwise say it is unverified on device).
- Merged to nexus-rune `origin/main`, pin bumped.
