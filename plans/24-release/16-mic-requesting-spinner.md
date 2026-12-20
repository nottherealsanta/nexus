# 16 — No "Requesting microphone access…" text in the composer; a spinner on the mic instead (Rune + TUI)

**Wave B** (after 00; nexus-rune branch rebases onto 11 before merging). Parallel with the others. Small.

## User report (2026-12-20)

> Remove the "Requesting microphone access" placeholder from the composer: even when text is there, it appears on
> top of it. Maybe just a spinning icon on the mic if it takes longer than one second.

## Current code (read 2026-12-20)

- `nexus-rune/src/compose.rs:365–376` `dictation_status()`: for `DictationPhase::Requesting` it returns
  `text("Requesting microphone access…")` keyed `dictation-requesting`, **pinned over the composer text area**
  (`.pin(Some(0.0), Some(0.0), Some(12.0), None)`) regardless of the draft — so it overlaps typed text. Same function
  shows `Consent` ("Speech model download consent is required.").
- Mounted at `nexus-rune/src/ui.rs:3445` (`let status = crate::compose::dictation_status(s, t);`).
- Phases: `nexus-rune/src/voice.rs:50` `DictationPhase { Idle, Checking, Consent, Downloading, Requesting }`; set at
  `voice.rs:194` and `compose.rs:148`.
- Mic button: `nexus-rune/src/ui.rs:3507–3514` (`key("mic")`, `glyph(&ic::MIC, 17.0, …)`).
- Tests: `ui.rs:3965` (expects `dictation-requesting`), `ui.rs:4179` (loops over Checking/Requesting/Consent).
- TUI: no "Requesting microphone" text found; check what its composer/mic shows while permission is pending.

## Design (decided)

- Remove the `Requesting` text from the composer entirely.
- While the dictation phase is `Checking` or `Requesting` for **more than 1 s**, the mic button shows a small
  spinner in place of (or ringing) the mic glyph, same size and colour as the mic (use the existing `Spinner` used
  for busy tabs). Under 1 s nothing changes, so a quick start does not flicker. Back to the mic glyph when the phase
  leaves those states. Accessible label: "Requesting microphone access…" on the button (screen readers keep the
  information).
- `Consent` is out of scope for this request, but it has the same overlap: if it also draws over typed text, report it
  to the user with a screenshot; do not change it here.
- TUI: if it shows a pending state anywhere that overlaps text, use the same rule (spinner on its mic indicator after
  1 s); otherwise nothing changes — say so.

## Done when

- Tests: no `dictation-requesting` element in the composer; mic shows the spinner only after 1 s of
  Checking/Requesting and returns to the glyph afterwards.
- Screenshots (dark + light): composer with typed text while permission is pending (no overlay, spinner on mic).
- `cargo test` (both clients if the TUI changed) green; merged, pins bumped.

## Status

Done (nexus-rune `902df7c`, 2026-12-20). Rune drops the `dictation-requesting` overlay and shows a 1 s-delayed
spinner on the mic button (label "Requesting microphone access…"). TUI unchanged: it has no mic indicator and no
pending-permission overlay. The `Consent` overlay (`dictation-consent`) still sits over typed text; left as-is and
flagged to the user.
