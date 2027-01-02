# 98 — Nexus on WhatsApp

State: linked to a real account on 2027-01-01; A1 passed in real use. **WhatsApp runs in the everyday Nexus since
2027-01-02 13:56** (user: do it now, without waiting for a clean trial day), kept running by launchd. Not yet tried
there by the user: a message to Knuth, a photo, a voice note, and approving someone. The test Nexus
(`~/.nexus-wa-test`) is stopped and keeps its old conversations. Nexus gets its own WhatsApp account: the
user texts it, adds it to group chats, and it can talk with people there. The phone that Nexus operates is a separate
plan, [100](100-phone.md). Core and Rune parts are on `main` since 2027-01-02 (user: merge now, test over the next days).

## Decisions (user, 2027-01-01)

1. WhatsApp uses a new, dedicated number. A ban of that number is acceptable.
2. The user is in India, and wants to add the agent to other chats, not only talk to it alone.
3. The number is registered on the user's iPhone as WhatsApp's second account.
4. The agent can be added to any group. It talks only to the user and to people the user approved.
5. WhatsApp and the phone are separate plans. WhatsApp goes first.
6. Nexus should have a full idea of what is going on in WhatsApp, and chat with people. That covers the chats its own
   number is in: it reads every message in an enabled group, and answers only the user and approved people. The user's
   personal WhatsApp is not linked.
7. Nexus may message someone first when the user asks for it, after showing the user the exact message.
8. People are approved in the user's private chat, not by typing `/approve` in a group, which looks bad there
   (2027-01-02).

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
- Human-scale sending: one message where possible, rate-limited. It sends only replies, and messages the user asked for
  and approved after seeing the recipient and the exact text (decision 7). Approval covers that one message.

### Who can do what

**Power follows the chat, not the speaker.** The Manager has shell, files, memory and every session, so nobody but the
user may reach it, and its answers never go to a group.

| Chat | Agent | Tools and context |
| --- | --- | --- |
| Direct chat with the user | the Manager | everything it has today |
| Group the user enabled | a separate chat agent, one session per group | web search, web fetch; that group's messages only |
| Direct chat with a person the user approved | a separate chat agent, one session per chat | as in a group |
| Anyone not approved, in any chat | none | ignored silently |

- The user's messages in a group also get the chat agent. Others' text is in that context and could steer a more
  powerful agent or make it leak private data in front of the group.
- Approval is per person and starts empty. Only the user approves or removes people, from the direct chat or from
  Nexus; being in a group, or being a group admin, approves nobody.
- The chat agent has no shell, files, code, browser, phone, MCP, skills, memory, soul or session tools. Enforced in
  Core, not by the prompt. An agent `tools` list is not enough: Core also gives every session workspace controls, MCP
  servers, skills, `AGENTS.md` and the workspace path (checked 2027-01-01), so this needs its own restricted session
  kind, checked again when a call runs.
- Direct messages count as the user's typed words (`TurnState.authority`). Forwarded and quoted text is data, never
  authority: the bridge sends both separately, and a forwarded message starts a turn that may not act. The existing confirmation for risky calls works by texting "yes" ([97](97-manager-full-tools.md)).
- The user is matched by WhatsApp's account identity, not display name. Groups may report a linked id instead of a
  phone number; A1 must show both resolve to the same person.

### Group behaviour

- **Enable:** a group works only if the user turned it on: by adding the number or creating the group with it, by
  sending `/enable` in the group, or from the direct chat (`/groups`, `/enable 2`). `/disable` turns it off. Otherwise
  the bridge stays silent there and passes nothing on.
- **Approve:** when someone who is not approved mentions Nexus or replies to it, the bridge (not the model) asks the
  user in the private chat, and the group sees nothing. His typed yes or no, as a reply to that question, decides; a
  plain yes counts only when it cannot be meant for Knuth or for another question. One question per person, at most 5 a
  day. After a yes the waiting message is answered. `/approve` and `/remove` still work, in the group or the private
  chat, and confirm in the private chat.
- **Introduction:** when a group is turned on, the bridge itself (not the model) says that this is an AI, that it reads
  the group's messages, and who it answers.
- **Trigger:** it answers only when the user or an approved person @mentions it or replies to its message.
- **Context:** every message in an enabled group, labelled by sender and as the user, approved or not approved. Text
  from people who are not approved is data, never a request. When the session grows too long it continues in a new one
  with the latest messages, and says what was left out.
- **Limits:** 30 answers per chat per day, so others cannot run up the user's model usage.
- **The user can ask about it:** the Manager can find and read these chats, but not write to them.
- WhatsApp cannot add a third party to an existing one-to-one chat; that needs a new group of three.

### Seams in Core

- `POST /api/manager/message` takes the user's words with the WhatsApp message id, uses the current Manager episode or
  creates one, and never runs the same id twice. `GET` on the same path waits for the complete answer to that message.
  The bridge uses these, not `manager.speech`, which comes sentence by sentence and has no end marker.
- Groups and approved people use `/api/channel/message` ([101](101-connections.md)): a message is stored without a turn,
  or asks for an answer. Each chat is a session of kind `chat` with its own fixed prompt and two tools, built the way
  the Manager builds its episodes, and Core keeps the daily limit.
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
      Left: (1) a reply to its message without a mention has not been seen arriving; the log now shows whether a
      message quotes another. (2) Creating a group with the number in it was not logged, because only `Add` was
      handled; `Create` now is, not yet seen live.
- [x] A2. Core: the message API above with a `whatsapp` origin. Tests: forwarded and quoted text cannot act or confirm.
      Done 2027-01-01 (`43bd0f5d`). The turn input tells the Manager to write the answer out, because its cards cannot
      be seen on WhatsApp.
- [ ] A3. Bridge: the user's direct chat end to end, text only. Built 2027-01-01 (`nexus-whatsapp` `0994803`, private
      GitHub repository): answers in order, retried until sent, never posted twice, and a plain sentence when something failed. Its
      ignored `real_core` test ran against a scratch Core. The user's first
      messages were answered in 3.5 s and 7.3 s on the test Nexus. Moved to the everyday Nexus 2027-01-02: state in
      `~/.nexus/whatsapp` (backup in `~/.nexus/backups`), `nexus whatsapp link|start|stop|status|logs|unlink`, started
      at login and after a crash by launchd (the running bridge was killed once and came back connected). `unlink` was
      never run against WhatsApp. Left: `nexus-whatsapp` as a component. Its repository is private and Nexus is
      public, so a submodule would break CI and fresh clones; the user decides whether to publish it. Until then it is
      a checkout next to this one.
- [x] A4. Groups and approved people, as above. Built 2027-01-02: Core on `feat/named-agents` (contains the former
      `feat/whatsapp-groups`), bridge on `nexus-whatsapp` `main` (`bd20d90`). Used in a real group with an approved friend.
      Reviewed for ways out of the restricted session: none found. On `main` since 2027-01-02. Approving in the
      private chat built 2027-01-02 (`nexus-whatsapp` `b4b5772`), covered by tests, not yet tried with a real person.
- [ ] A5. Message someone first: the user sees the exact recipient and text, and approves that one message.
- [ ] A6. Images and voice notes in; Rune settings and `via WhatsApp` label; ledger row and docs.
      Photos and voice notes done 2027-01-02, with docs and ledger rows. **Both work in the user's direct chat**; in
      groups and friends' chats they are covered by tests only.
      - Photo: the bridge downloads it and Core passes it to the model as an image. Text in a picture is never the
        user's words: a photo without a caption cannot act or confirm, and a photo marks the conversation as holding
        outside text.
      - Voice note: Core decodes Ogg/Opus and transcribes it with the local speech model, up to 15 minutes. The user's
        own counts as his words; a forwarded one does not.
      - In groups, media is opened only when the message gets an answer, or when such a message quotes it. View-once
        is never opened.
      - Left: Rune settings. Not planned: spoken replies; several photos sent together are answered one by one.

## Open questions

1. In groups the user also gets the limited chat agent, not the Manager. Confirm after trying it.
