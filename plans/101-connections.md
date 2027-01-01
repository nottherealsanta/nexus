# 101 — How things connect to Nexus

State: **proposal, not approved** (2027-01-01). The user asked to think this through before WhatsApp is connected to the
Nexus they use every day. WhatsApp ([98](98-whatsapp.md)) is the first case; the phone ([100](100-phone.md)) is the next.

## Three kinds of connection

Things that connect differ in which way the request goes. Mixing them is what makes this confusing.

```mermaid
flowchart LR
  P[People] -->|channel| N[Nexus]
  N -->|service| S[Calendar, Swiggy, location]
  N -->|device| D[Phone, browser]
```

| Kind | What it is | Examples | How it connects |
| --- | --- | --- | --- |
| **Channel** | A place where people talk to Nexus | WhatsApp, later Telegram or email | A small program per channel and one channel API in Core |
| **Service** | Something Nexus asks or tells | calendar, food ordering, location | MCP, which Nexus already has ([docs/mcp.md](../docs/mcp.md)) |
| **Device** | Something Nexus operates by looking and acting | phone, browser | A command line tool and a skill |

A thing can be two kinds. WhatsApp is a channel, and "tell Ravi I'm late" also uses it as a service.

## Rules for every channel

1. **The channel program stays outside Core.** It knows the protocol and who is who. It holds no Nexus logic, and Core
   holds no WhatsApp logic. If it breaks or is banned, Nexus is unaffected.
2. **Power follows the chat.** Only the user's own direct chat reaches the Manager. Every other chat gets a restricted
   session that Core itself limits.
3. **Core knows three roles:** the user, approved people, everyone else. The channel maps its identities to them.
4. **Each message has the channel's id** and is never run twice.
5. **Forwarded, quoted and other people's text is data.** It cannot give orders or approve anything.
6. **Nexus starts a conversation only when the user asked for it** and approved the exact text.
7. **The user sees all of it in Nexus:** each chat is a session that can be opened, and one switch turns a channel off.

## What it would look like

- One API for all channels, `/api/channel/message`, instead of one per app. `/api/manager/message`, built for WhatsApp,
  becomes its "user's own chat" case before anything else depends on it.
- A **Connections** page in Rune: each channel with its state (linked, running, last message), its chats, approved
  people, and an off switch. Services and devices join the same page later.
- Core starts and watches the channel programs that are switched on, as it does for its other helpers.

## Choices for the user

1. **One conversation or one per channel?** Today a WhatsApp message continues the same Manager conversation as voice
   and desktop. *Recommended: keep one*, so "continue what we discussed" works from anywhere. The cost is that long
   work from the desktop is in the context of a short WhatsApp question.
2. **May Nexus message the user first**, for example "the build you asked for is done"? The Manager only answers today.
   *Recommended: yes, only for things the user asked to be told about*, with quiet hours.
3. **Should some actions need the computer** even when the user asks from WhatsApp? Anyone holding the unlocked phone
   has the same power as the user. *Recommended: nothing at first beyond the existing confirmations*, plus the off
   switch, and WhatsApp's app lock on the phone.

## Before WhatsApp joins the real Nexus

- [ ] The direct chat is used for some days on the test Nexus without a lost, repeated or misordered message.
- [ ] Groups work on the test Nexus, and attempts to get more than web search out of them fail.
- [ ] The choices above are made.
- [ ] The bridge recovers by itself from sleep, lost network, a Core restart and a WhatsApp logout.
