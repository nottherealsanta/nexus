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

## Research (2027-01-01)

From documents and vendor pages. Nothing here was tested with the user's apps, and no reliable per-app evidence was
found for Google Pay, PhonePe, banks, Uber, Ola, IRCTC, DigiLocker, Airtel or Jio.

### First ask whether the phone is needed

A direct connection beats tapping: faster, and it does not break when a screen changes.

- **Swiggy** has official MCP servers for food, Instamart and Dineout
  ([manifest](https://github.com/Swiggy/swiggy-mcp-server-manifest)). Orders are cash on delivery only, and sign-in
  accepts listed callback addresses, `http://localhost` among them.
- **Zomato** has an [official MCP server](https://mcp-server.zomato.com/): search, cart, order, tracking. Sign-in
  accepts 24 listed callback addresses; whether Nexus's works was not checked.
- Nexus already speaks MCP ([docs/mcp.md](../docs/mcp.md)).

The order to try for any task: official connection, then website in the browser, then the phone.

### Which phone

| Option | For | Against |
| --- | --- | --- |
| Cheap certified Android | Best odds with real apps; takes a SIM, so OTPs arrive on it | Hardware (rough guess ₹7,000–12,000), always on and charged; reverses decision 1 |
| Android Emulator, Google Play image | Play Store included; free; maintained by Google | Not a container. Play Integrity can report it as a virtual device at best, so strict apps can refuse it; no SIM |
| redroid (built) | Already boots here; a container | No Google services, uncertified; adding them has [known problems](https://github.com/remote-android/redroid-doc/issues/240) |
| The user's iPhone | Apps and SIM already there | Automation takes over the phone; free signing [lasts 7 days](https://docs.mobilerun.ai/mobilerun-ios/wda-signing); holds all private data |
| Cloud phone | No hardware here | Mobilerun lists [$50 a month](https://mobilerun.ai/devices/); the screen and logins go through a vendor |
| Cuttlefish | None found | Needs Linux KVM; no supported macOS setup found |

[Play Integrity](https://developer.android.com/google/play/integrity/verdicts) gives each app a verdict on the device
and can also report that another app may be capturing the screen or controlling the device. Accessibility services that
Google has not reviewed count, so an app can notice a helper like Portal even on a real phone.

### How to control it

- **AppFunctions first.** From Android 16, apps can offer typed actions, and `adb shell cmd app_function` lists and runs
  them ([Google's reference](https://github.com/android/skills/blob/main/device-ai/appfunctions/references/adb-interaction-testing.md)).
  Our image is Android 15. Which everyday apps offer any is unknown. Their descriptions are untrusted text.
- **Then the screen's element tree, then a screenshot** for games, maps and apps that do not describe their screen.
- **Our CLI stays the only way in**, so element revalidation and the risk guard always apply.
- **Portal is fast but broad:** AGPL-3.0, with cloud remote control, file access, SMS and app installation besides
  reading and typing. Compare it with a small helper of our own that only reads the screen and types. The Python
  framework sends telemetry unless `DO_NOT_TRACK=1`.
- **scrcpy** lets the user watch and take over for logins, OTPs and CAPTCHAs.
- **Per-app notes** (known screens, traps, how to confirm success), as Mobile Harness does.
- Perfect AndroidWorld scores are the vendors' own; no independent check was found. Measure on the user's tasks.

### Hidden instructions on screen

[One study](https://arxiv.org/abs/2608.08939) hijacked Mobilerun in 82 % of attempts with Gemma4 31B, and Mobile-Use in
15 % with Qwen3.6 35B; [another](https://arxiv.org/abs/2605.28116) reached 23–30 % on five vision agents. None used
Nexus or its usual models. A prompt warning is not a defence. The guard must sit in the CLI, cover every action that can
commit something (Enter and typing included, not only taps), and name the exact action the user is approving.

## Proposed design (not approved)

```mermaid
flowchart TD
  T[Task] --> Q{Official connection or website?}
  Q -->|yes| D[MCP or browser]
  Q -->|no| C[nexus-phone CLI and guard]
  C --> F[AppFunctions]
  C --> E[Element tree]
  C --> S[Screenshot]
  C -->|pay, send, delete, login| U[User confirms or takes over]
```

**Phone:** a cheap certified Android if the chosen apps need one; otherwise the Play emulator. redroid only for apps that
need no Google services. The control layer is `adb` in all three, so it does not depend on the choice.

### Trials, in order, each needing the user's go-ahead

1. List the tasks and strike those an official connection or the browser can do.
2. Play emulator on Android 16: install the remaining apps, log in, note which refuse. Needs a spare Google account.
   Also list which installed apps offer AppFunctions.
3. For apps that refuse: the same test on a borrowed certified Android, before buying one.
4. Only then build: guard for every action, faster reading, takeover, notes for the chosen apps.

Measure: tasks finished, wrong taps, time, correct stops for confirmation, and how often the user had to take over.

## Open questions

1. Which tasks matter most, and in which apps?
2. Would the user accept a cheap real Android if those apps refuse a virtual one? This would reverse decision 1.
3. Would the user accept the Android Emulator, which is virtual but not a container?
