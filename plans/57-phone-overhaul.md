# 57. Phone overhaul

**Date: to be set later** (user, 2026-11-28: "the phone needs to be overhauled to add more things"; not scheduled).

The phone is the cut-down client of [05](05-mobile-and-design.md): Sessions, Manager and Settings. The user expects it to
grow, and wants the additions designed together in one overhaul rather than one at a time. Until then, features that
would reach the phone are left off it and collected here. Except for automation Web Push below, each item still
needs the user's yes when the overhaul is planned (AGENTS.md, mobile rule).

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
