# 98 — Nexus on WhatsApp

State: linked to a real account on 2027-01-01; A1 has two checks left. Nexus gets its own WhatsApp account: the
user texts it, adds it to group chats, and it can talk with people there. The phone that Nexus operates is a separate
plan, [100](100-phone.md).

## Decisions (user, 2027-01-01)

1. WhatsApp uses a new, dedicated number. A ban of that number is acceptable.
2. The user is in India, and wants to add the agent to other chats, not only talk to it alone.
3. The number is registered on the user's iPhone as WhatsApp's second account.
4. The agent can be added to any group. It talks only to the user and to people the user approved.
5. WhatsApp and the phone are separate plans. WhatsApp goes first.
6. Nexus should have a full idea of what is going on in WhatsApp, and chat with people. What "full" covers is open
   question 1; until it is answered, the rules below stand.

Consequence of 2: the official WhatsApp Business API is out. Meta allows general-purpose AI assistants there only in
[listed markets](https://developers.facebook.com/documentation/business-messaging/whatsapp/pricing/ai-providers.md/)
(EU, UK, Brazil, Türkiye); India is not one. Nexus connects as a **linked device**, as WhatsApp Web does. This is
unofficial and may break WhatsApp's terms.

## Shape

```mermaid
flowchart LR
  DM[User's direct chat] --> B[nexus-whatsapp bridge]
  G[Group chats] --> B
  B -->|user only| M[Manager: full tools]
  B -->|anyone approved| C[Chat agent: web only, one session per chat]
```

## Design

### Account

Register the new number on the user's **iPhone, as WhatsApp's second account** (decision 3).
It is the primary device; the bridge is linked by QR code. Linked devices log out when the primary is unused for more
than 14 days, so the user opens that account now and then.

Do not register it on the container phone: redroid shows only "Link as companion device" unless the image declares
`android.hardware.telephony` ([redroid #936](https://github.com/remote-android/redroid-doc/issues/936)), and ours does
not (checked 2027-01-01). Uncertified devices are also reported to be refused with "You need the official WhatsApp to
log in". Registration there was not tried.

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
      Built with `whatsapp-rust` 0.9.0 in `~/repos/nexus-whatsapp` (local only, `9c065d6`).
      Passed on the real account 2027-01-01: pairing, owner code, direct echo, an answer in a group, silence without a
      trigger, silence for an unapproved person, the same phone and linked id for the user in both chats, and a
      reconnect after a hard kill without a QR code.
      Left: (1) three of the user's four kinds of group message were logged, so either one was lost or a reply
      without a mention was not recognised; the log now tells these apart. (2) Creating a group with the number in it
      was not logged, because only `Add` was handled; `Create` now is, not yet seen live.
- [ ] A2. Core: Manager entry with `whatsapp` origin, and the chat agent with its frozen catalog. Tests: a stranger, a
      group member and forwarded text never reach the Manager; the chat agent cannot call any other tool.
- [ ] A3. Bridge: direct chat end to end, `nexus whatsapp link|status|unlink`, text only.
- [ ] A4. Groups: enable, trigger, context, limits.
- [ ] A5. Images and voice notes in; Rune settings and `via WhatsApp` label; ledger row and docs.

## Open questions

1. What does "a full idea of what is going on" cover?
   - (a) Only the chats Nexus's own number is in. Reading every message in an enabled group, not only those of approved
     people, would replace the rule under Group behaviour that other people's messages are never sent to a model.
   - (b) The user's personal WhatsApp too. That means linking the personal account as well, which puts that account at
     risk of a ban; decision 1 accepts a ban only for the new number.
2. May Nexus start a chat with someone when the user asks ("tell Ravi I'm late")? Today's rule is replies only.
3. In groups the user also gets the limited chat agent, not the Manager. Confirm after trying it.
