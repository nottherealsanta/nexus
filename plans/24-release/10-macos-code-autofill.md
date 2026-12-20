# 10 — Research and remove the macOS "Fill code … From Messages" popup in the desktop app

**After:** 11 (rune on its latest build), so the research and fix happen on current rune. Research items 1–2 can
start before 11 lands.

## User report (2026-12-20)

With the composer focused in the Nexus macOS app, macOS shows its AutoFill banner over the composer: a Messages
icon, "Fill code 858966 (INR 205.00)" / "From Messages" — a one-time code from an SMS. It appears **only in Nexus**,
not in other apps. Find out why, and get rid of it.

## What we know

- The macOS app is Rune (`nexus-rune`) on the **rune** UI framework, a git dependency:
  `rune = { git = "https://github.com/anomalyco/rune", rev = "e071ec4…" }` (`nexus-rune/Cargo.toml:21`). Text input
  on macOS goes through rune's own IME bridge, not an `NSTextField`/`NSTextView`:
  `crates/rune/src/platform/ime/macos.rs`, `crates/rune/src/platform/ime.rs` and a vendored winit
  `vendor/winit/src/platform_impl/macos_ime.rs` (local copy under
  `~/.cargo/git/checkouts/rune-c9b805e9ed8a3730/e071ec4/`).
- A grep of those files finds no `contentType`, `NSTextContentType`, `oneTimeCode` or AutoFill handling at all.
- Likely mechanism (hypothesis, to verify): since macOS 14, AppKit's AutoFill offers verification codes from
  Messages/Mail to a focused text input whose content type is unknown or looks like a code field. Standard AppKit
  controls declare a content type (or are excluded by their heuristics) and web views follow the HTML
  `autocomplete` attribute; a custom `NSView` implementing `NSTextInputClient` without declaring a content type may
  be treated as eligible. The accessibility tree rune publishes for the composer (role, subrole, placeholder,
  label) may also feed the heuristic.
- **Upstream as of 2026-12-20** (checked on `anomalyco/rune` HEAD `0e5f8f964`, 4 583 commits after our pin): rune
  has `El::autofill(Autofill)` (`crates/rune-el/src/el/input/types.rs`, variants mirror HTML `autocomplete`,
  incl. `Off` and `OneTimeCode`). Commit `6087558db` (#4234, 2026-12-07, *after* our pin) wires it to iOS
  `UITextContentType` and Android autofill, and the web export maps it to `autocomplete`. The macOS host
  (`crates/rune-host/src/platform/ime/macos.rs`) still has **no** content-type/AutoFill mapping. So updating rune
  (step 11) alone probably does not remove the banner, but it gives us the API: the fix is (1) Nexus sets
  `.autofill(Autofill::Off)` on the composer and other free-text inputs, and (2) rune's macOS host maps
  `Autofill` to the AppKit content type (`NSTextContent.contentType`) on its text-input view, `Off` → a type that
  AppKit does not offer codes for. Verify after 11 whether the banner persists before writing (2).
## Research (answer each with evidence)

1. Reproduce: send yourself (or ask the user for) a verification-code SMS / Mail, focus the composer in
   `nexus macos`, and confirm the banner. Check whether it also appears in `nexus web` in Safari/Chrome (expected:
   no) and in other custom-rendered apps (Zed/GPUI, Alacritty, Kitty, Warp, an Electron app) — note which show it.
2. Find what AppKit uses to decide (Apple docs: `NSTextContent` protocol / `contentType`, `NSTextContentType
   .oneTimeCode`, AutoFill heuristics on macOS 14/15/26; WWDC sessions; Zed/GPUI, winit, iTerm2 or Electron issues
   about "Fill code from Messages" appearing in a custom text view and how they turned it off).
3. Find where rune's macOS text input view could declare it: a content type on the view implementing
   `NSTextInputClient` (`NSTextContent` conformance returning a non-code type, e.g. a plain/username-free type or
   `nil` if that suppresses it), an accessibility attribute, or a per-field option so password/code fields could opt
   in later.
4. Test the candidate fix with a local patch: `[patch."https://github.com/anomalyco/rune"]` pointing at a local
   clone, build `nexus macos`, and confirm the banner no longer appears while normal typing, IME (Japanese/Chinese
   input), dictation, emoji picker, and paste still work.

## Fix path — needs the user's decision before landing

The change belongs in the rune framework (`anomalyco/rune`), which is not a Nexus repository. Report the research
with the patch and ask the user which route to take: (a) upstream PR to `anomalyco/rune` and bump the `rev` in
`nexus-rune` once merged, (b) a Nexus fork of rune pinned in `nexus-rune/Cargo.toml` until upstream takes it, or (c)
something in `nexus-rune` itself if the research finds a hook there. Do not land a fork or patch without that answer.

## Done when

- A short findings section added here: cause, evidence (docs/issues links, which apps show it), the fix.
- After the user picks the route: the fix is in, `nexus-rune` pins it, `cargo test` in nexus-rune is green, and a
  manual check on macOS shows no code banner in the composer, with typing, IME, dictation and paste still working.
- TUI: not affected (terminal app; the terminal emulator owns text input) — confirm in one line.
