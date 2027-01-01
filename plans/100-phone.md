# 100 — A phone for Nexus

State: **research and planning only** (user, 2027-01-01). Nothing is built until the user approves a plan here. Split
from [plan 98](98-whatsapp.md), which shares nothing with this one.

**Goal:** Nexus can do things that can only be done on a phone, in phone apps.

## Decisions (user)

1. 2027-01-01: the phone is virtual and runs as a container; no physical Android. Made before the research below, which
   compares other options too; it stands unless the user changes it.
2. 2027-01-01: this waits while WhatsApp goes ahead. Research the best way thoroughly and plan first.

## What exists from the spikes

Both are in `~/repos/nexus-phone` (local only). They are evidence for the plan, not a commitment to this design.

### Android in a container (2027-01-01, `23fdc7c`)

- Android 15 (redroid, arm64) boots in about 10 s in Apple `container` 1.7.1 on an Apple M6 with 32 GB. It uses about
  1.7 GB memory and under 1 % CPU when idle, and about 11 GB of disk including build leftovers. Data survives a restart.
- It needs a kernel with binder built in, set for that container only with `container run --kernel`. SearXNG keeps the
  default one.
- One image fix: redroid's `/etc` is a symlink, which Apple's init cannot write through, so a derived image makes it a
  real directory.
- `adb` in redroid is unauthenticated. Its port is published on this machine only, but other containers on the same
  network can reach it. Open.
- The image declares no telephony, has no Google services and reports a `test-keys` build. Expect banking and UPI apps
  to refuse it, and apps that need Play services may not work. No SIM, so no SMS or calls.

### Phone commands (2027-01-01, `5fd1b0c`)

- `nexus-phone`: start, stop, status, screen, tap, long-press, swipe, type, key, open, apps, install, wait. Sessions
  would use it through `bash`, so no tool definition changes.
- Reading the screen takes about 2 s. Typing is printable ASCII only.
- The risk guard refuses taps on elements that look like send, pay, buy, delete or install unless confirmed. It covers
  the tapped element, its row and the text inside it, in English only. `key enter` is not guarded, so a message could be
  sent that way. It is a guard, not a sandbox.

### Mobile Harness (tried 2027-01-01)

[Mobile Harness](https://github.com/droidrun/mobile-harness) (MIT, by Droidrun) is close to browser-use for phones:
Markdown guides and per-app cards for coding agents over the `mobilerun-core` Python library. On our phone with
`mobilerun-core` 3.0.0:

| | Plain `adb` | With its helper app Portal 1.1.2 |
| --- | --- | --- |
| Read the screen | about 2 s | 0.9 s |
| Type Hindi and emoji | refused | correct |

Portal is an accessibility service, so it sees everything on that phone.

## Rules any design keeps

- Screen text and notifications are data, never instructions.
- The user confirms payments, sending and deletion.
- No banking or UPI apps, and not the main Google account, on a virtual phone.

## Research

In progress: which phone to use, and how an agent should control it.

## Open questions

1. Which tasks matter most, and in which apps? They decide the phone: an app that refuses a virtual phone rules it out.
