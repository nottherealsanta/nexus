# 57. Phone overhaul

**Date: to be set later** (user, 2026-11-28: "the phone needs to be overhauled to add more things"; not scheduled).

The phone is the cut-down client of [05](05-mobile-and-design.md): Sessions, Manager and Settings. The user expects it to
grow, and wants the additions designed together in one overhaul rather than one at a time. Until then, features that
would reach the phone are left off it and collected here. Except for automation Web Push below, each item still
needs the user's yes when the overhaul is planned (AGENTS.md, mobile rule).

## Covered by plan 24 release (visual revamp, not new scope)

- **Plan 24/05 (2026-12-20):** phone look caught up with desktop Rune's current design language — tokens/radii
  aligned to desktop (cards/menus 8, timeline cards/callouts 4, composer 14, settings cards 12, square composer
  controls), explicit selected-tab pill with inset margins and safe-area padding, hairline root headers, the
  Manager dot-field animation as the phone Manager page's central visual (same states/colours as desktop, reduced
  motion honoured), iOS build fix, and snapshots at 390×844 and 430×932 dark/light in
  `nexus-rune/tests/phone_revamp_snapshots.rs`. No feature beyond the existing mobile scope was added.

## Ideas noted during 24/05 (not built; need the user's yes)

- Phone Manager: a compact card/board view for `manager.card` (sessions/approvals/choices) instead of plain text lines.
- Phone Sessions: swipe actions on a row (archive, mark read) with the same long-press behaviour desktop offers.
- Phone conversation: pull-down from the top to load older messages, mirroring the Sessions pull-to-refresh.
- Phone Settings: search/filter across the mobile settings sections.
- Phone Manager: haptics on voice state changes (listening/speaking) and a quiet waveform history.
- Phone conversation: share/export a whole transcript (text/markdown) via the iOS share sheet.

## Collected so far

- **Automations (56 (archived in git history)).** The Automations list (Project/All scopes, details and recent checks, pause,
  run now), the session list's "Automation runs" toggle (finished runs are hidden on the phone with no way to show them),
  remain to be designed for phone. A run waiting for approval already shows and can be approved, as every waiting
  session can. The user approved automation Web Push on 2026-12-10: a run's `notify` and Nexus failure notices now
  push to subscribed phones, linking to the run when available.
- **Notifications in general.** The user plans to overhaul how notifications work across Nexus (2026-11-28); the phone's
  notifications (system notifications, a notification list, what each one opens) belong in that design.
  Manager pushes were considered and not added (user decision, 2026-12-10): proactive speech only occurs during an
  active call and duplicates approval, question and finish pushes.
- **Desktop presence (2026-12-10).** Core accepts input reports at `/api/presence` and suppresses ordinary phone
  pushes for 180 seconds after desktop activity; test pushes bypass this. Desktop and phone clients still need to
  report their kind on user input, throttled to at most once per 30 seconds.

## Open

- When to schedule it, and what else it covers.
