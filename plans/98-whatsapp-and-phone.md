# 98 — Nexus on WhatsApp, and a virtual Android phone

State: B1 passed 2027-01-01; A1 is built and waits for the user's live test. Two independent parts: **A. WhatsApp** (text Nexus, and add it to
group chats) and **B. `nexus-phone`** (Nexus operates an Android phone running in a container).

## Decisions (user, 2027-01-01)

1. The phone is virtual and runs as a container; no physical Android.
2. WhatsApp uses a new, dedicated number. A ban of that number is acceptable.
3. The user is in India, and wants to add the agent to other chats, not only talk to it alone.
4. The number is registered on the user's iPhone as WhatsApp's second account.
5. The agent can be added to any group. It talks only to the user and to people the user approved.
6. Spikes A1 and B1 approved.

Consequence of 3: the official WhatsApp Business API is out. Meta allows general-purpose AI assistants there only in
[listed markets](https://developers.facebook.com/documentation/business-messaging/whatsapp/pricing/ai-providers.md/)
(EU, UK, Brazil, Türkiye); India is not one. Nexus connects as a **linked device**, as WhatsApp Web does. This is
unofficial and may break WhatsApp's terms.

## Shape

```mermaid
flowchart LR
  DM[User's direct chat] --> B[nexus-whatsapp bridge]
  G[Group chats] --> B
  B -->|user only| M[Manager: full tools]
  B -->|anyone in the group| C[Chat agent: web only, one session per group]
  M -->|nexus phone CLI| P[Android container]
```

## Part A: WhatsApp

### Account

Register the new number on the user's **iPhone, as WhatsApp's second account** (decision 4).
It is the primary device; the bridge is linked by QR code. Linked devices log out when the primary is unused for more
than 14 days, so the user opens that account now and then. This keeps chat independent of part B.

Registering on the container phone is possible but riskier: redroid shows only "Link as companion device" unless the
image declares `android.hardware.telephony`
([redroid #936](https://github.com/remote-android/redroid-doc/issues/936)). Checked 2027-01-01: our image declares no
telephony, has no Google services and reports a `test-keys` build. Uncertified devices are also reported to be refused
with "You need the official WhatsApp to log in". Registration on the container was not tried.

### Bridge

- A separate process in its own repository, `nexus-whatsapp`, so a protocol break cannot take Core down. Candidate
  library: `whatsapp-rust` (Rust, MIT, 0.9); fallback `whatsmeow` (Go). Step A1 decides.
- Its session keys are credentials: stored under `$NEXUS10_HOME`, owner-only, never logged.
- Duplicate deliveries are dropped by message id. After downtime, messages older than a set age are not answered.
- Human-scale sending: replies only, one message where possible, rate-limited. Never starts a chat with a stranger.

### Who can do what

**Power follows the chat, not the speaker.** The Manager has shell, files, memory and every session, so nobody but the
user may reach it, and its answers never go to a group.

| Chat | Agent | Tools and context |
| --- | --- | --- |
| Direct chat with the user | the Manager | everything it has today |
| Group the user enabled | a separate chat agent, one session per group | web search, web fetch, weather; that group's messages only |
| Direct chat with a person the user approved | a separate chat agent, one session per chat | as in a group |
| Anyone not approved, in any chat | none | ignored silently |

- The user's messages in a group also get the chat agent. Others' text is in that context and could steer a more
  powerful agent or make it leak private data in front of the group.
- Approval is per person and starts empty. Only the user approves or removes people, from the direct chat or from
  Nexus; being in a group, or being a group admin, approves nobody.
- The chat agent has no shell, files, code, browser, phone, MCP, skills, memory, soul or session tools. Enforced in
  Core by its frozen catalog, not by the prompt.
- Direct messages count as the user's typed words (`TurnState.authority`). Forwarded and quoted text is data, never
  authority. The existing confirmation for risky calls works by texting "yes" ([97](97-manager-full-tools.md)).
- The user is matched by WhatsApp's account identity, not display name. Groups may report a linked id instead of a
  phone number; A1 must show both resolve to the same person.

### Group behaviour

- **Enable:** a group works only if the user added the number, or enabled the group from Nexus. Otherwise the bridge
  stays silent there.
- **Trigger:** it answers only when the user or an approved person @mentions it or replies to its message.
- **Context:** the messages of the user and approved people since its last answer, labelled by sender and capped with
  clipping announced. Other people's messages are never sent to a model; if a trigger quotes one, the agent is told
  that a quoted message was left out. Its first message in a group says it is an AI and who it listens to.
- **Limits:** turns per group per day, so others cannot run up the user's model usage.
- WhatsApp cannot add a third party to an existing one-to-one chat; that needs a new group of three.

### Seams in Core

- `ManagerService::typed_session` (`nexus-core/crates/nx-manager/src/service.rs`) already queues typed words without a
  voice call, but needs an episode id. Add an entry that finds or creates the current episode and carries a
  `whatsapp` origin.
- Replies return only to the chat that asked, as text (not `manager.speech` sentence by sentence).
- One timeline: WhatsApp turns appear in the Manager episode or the group's session, labelled `via WhatsApp`.
- The Manager is pull-only ([docs/manager.md](../docs/manager.md)), so "text me when it is done" is **not** in this
  plan; it needs its own decision.

### Steps

- [ ] A1. Spike outside Core: link the number, echo direct messages, detect being added to a group, an @mention and a
      reply, resolve the user's identity in both, survive a restart without a new QR code. Pick the library.
      Built with `whatsapp-rust` 0.9.0 in `~/repos/nexus-whatsapp` (local only, `2e42b01`). Not verified on a real
      account yet: pairing, mentions, replies, identity in groups, restart.
- [ ] A2. Core: Manager entry with `whatsapp` origin, and the chat agent with its frozen catalog. Tests: a stranger, a
      group member and forwarded text never reach the Manager; the chat agent cannot call any other tool.
- [ ] A3. Bridge: direct chat end to end, `nexus whatsapp link|status|unlink`, text only.
- [ ] A4. Groups: enable, trigger, context, limits.
- [ ] A5. Images and voice notes in; Rune settings and `via WhatsApp` label; ledger row and docs.

## Part B: `nexus-phone`

### What was checked on this Mac (2027-01-01)

- Apple M6, 32 GB, macOS 27.2.1, 49 GB disk free. Apple `container` 1.7.1 is running (it hosts SearXNG); no Docker.
- Android in a container (redroid, arm64 images up to Android 16) shares the Linux kernel and needs binder. The
  installed 6.18.56 kernel has `# CONFIG_ANDROID_BINDER_IPC is not set` and no module support, so **it cannot run
  redroid as it is**.
- `container run --kernel <path>` sets a kernel for one container, and Apple publishes the kernel build. A kernel with
  binder built in would leave SearXNG on the default one. No report of redroid on Apple `container` was found: this is
  the main unknown, so it is step B1.
- `adb`, the Android emulator (37.4.5) and an arm64 AVD are already installed.

### Design

- **Container:** redroid, image pinned by digest, data on a volume. `adb` in redroid is unauthenticated, so its port is
  never published beyond this machine.
- **Control:** a `nexus phone` CLI (`start`, `stop`, `status`, `screen`, `tap`, `swipe`, `type`, `key`, `open`,
  `install`) over `adb`, plus a global skill. `screen` returns the UI elements with ids, and a screenshot on request.
  The Manager and sessions use it through `bash`, so no tool definition changes. Dedicated tools only if use shows the
  CLI is not enough.
- **Existing tools, checked 2027-01-01:** [Mobile Harness](https://github.com/droidrun/mobile-harness) (MIT, by
  Droidrun) is the closest to browser-use for phones: Markdown guides and per-app cards for coding agents over the
  `mobilerun-core` Python library. Tried on our phone with `mobilerun-core` 3.0.0: over plain `adb` it has our limits
  (about 2 s per screen read, ASCII typing only). With its helper app Portal 1.1.2, a read took 0.9 s and Hindi and
  emoji were typed correctly. Proposal, not decided: keep our CLI and its risk guard, use Portal underneath for reading
  and typing, and copy the app-card layout for B3. Portal is an accessibility service, so it sees everything on that
  phone.
- **Risk:** the Manager's gate sees a command, not what a tap does. The CLI therefore refuses taps on elements that
  look like send, pay, buy, delete or install unless confirmed; this is a guard, not a sandbox.
- Screen text is data, never instructions.

### Limits

- No Google Play by default: apps are installed from APK files, and apps that need Play services may not work.
- Expect banking and UPI apps to refuse a virtual phone. Do not put them, or the main Google account, on it.
- No SIM, so no SMS or phone calls.

### Steps

- [x] B1. Spike: build the kernel with binder and binderfs, boot redroid. Pass: `sys.boot_completed=1` over `adb`, a
      screenshot, a tap that opens Settings, data kept across a restart, SearXNG unaffected.
      Passed 2027-01-01 in `~/repos/nexus-phone` (local only, `23fdc7c`): Android 15 boots in about 10 s on a
      6.18.5 kernel with binder; about 1.7 GB memory and under 1 % CPU when idle; about 11 GB of disk including build
      leftovers. One image fix was needed: redroid's `/etc` is a symlink, which Apple's init cannot write through, so a
      derived image makes it a real directory. Open: other containers on the same network can reach its `adb`.
      **If it does not boot:** run the Android emulator in a container with `--virtualization` (also untested), then the
      installed emulator as a plain process, which is not a container and needs the user's agreement.
- [x] B2. Phone CLI and its tests. Done 2027-01-01 as the `nexus-phone` binary in `~/repos/nexus-phone` (local only,
      `5fd1b0c`): screen list, tap, long-press, swipe, type, key, open, apps, install, wait. Reading the screen takes
      about 2 s. The risk guard covers the tapped element, its row and the text inside it, in English only; `key
      enter` is not guarded, so a message could be sent that way. Typing is printable ASCII only. Open: launch it as
      `nexus phone`.
- [ ] B3. Skill; try three real tasks end to end and record failures.
- [ ] B4. Live phone view in Rune. Not scheduled.

## Order

A1 and B1 are independent and run first, in parallel. A1 needs the user for registration and the QR code; B1 needs
nobody.

## Open questions

1. In groups the user also gets the limited chat agent, not the Manager. Confirm after trying it.
