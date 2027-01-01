# 103 — Named agents in General

State: **designed, waiting for the user's answers** (2027-01-01). Nothing is built except the General rail entry, which is
in progress on a Rune branch. Direction and reasons: [101](101-connections.md).

## Goal

General holds several agents with names, characters and memory: **Nex** (coding sessions), **Annie** (personal
assistant), **Knuth** (WhatsApp), and any the user adds.

## Today (scouted 2027-01-01)

The Manager is one service with one of everything: call, queue, turn, pending confirmations, conversation, soul, memory,
model (`nx-manager/src/service.rs`, `files.rs`). Ordinary agent files (`docs/agents.md`) configure project sessions
only: they cannot describe the Manager, and have no memory. Safety already lives in code, apart from the prompt: who
may act, the confirmations, the limits and the audit.

## Choice

**Generalize the Manager service so that it holds several agents**, rather than making Annie and Knuth ordinary project
sessions. Ordinary sessions would be less work, but would lack voice, the yes before a commit, the conversation that
renews itself, and WhatsApp. Those are what make a personal assistant.

## An agent on disk

```text
~/.nexus/general/
  about-me.md          facts about the user, read by every agent except in chats with other people
  annie/
    agent.md           name, model, tools, and the character
    memory.md          what only Annie remembers
  nex/ …
  knuth/ …
```

```markdown
---
name: Annie
description: Personal assistant for everyday things
model: copilot/gpt-6-luna
abilities: [web, browser, files]
---
You are Annie: warm, sassy, and you never forget a thing…
```

- Adding an agent is adding a folder, or **New agent** in General. Built-in agents come with Nexus; an edited one is the
  user's own copy.
- **The file holds character and job, never safety.** `abilities` picks from sets that Core defines; a name Core does not
  know is an error, and no file can grant more than the sets contain. The rules for tools and confirmations are added by
  Core to every agent's prompt.
- The prompt is frozen when a conversation starts, so an edited character applies from the next conversation.
- The user's existing soul and memory become Nex's; nothing is lost.

| Agent | Abilities |
| --- | --- |
| Nex | coding sessions and projects, files, shell, web |
| Annie | web, browser, files; the user's connections as they are added (food, email) |
| Knuth, with the user | web, handing over to Annie and Nex |
| Knuth, in groups and with approved people | web only; no memory, nothing about the user |

## Handing over

Knuth asks Annie to do something; Annie works in her own conversation, and her answer returns to Knuth as information.
Annie is told the user's own words and that they came through Knuth. What Annie wants to commit comes back as a
question, and the user's yes in Knuth's chat counts for exactly that. An agent can hand over only when the user asked in
that turn, never because of text from a group or a page, and a handover cannot be handed on.

## Steps

- [ ] 0. General on the rail, and WhatsApp chats visible in Rune. In progress (`nexus-rune` `feat/whatsapp-chats`).
- [ ] 1. Agents on disk: load, check, migrate the Manager's soul and memory to Nex, shared `about-me.md`. Still one agent
      running. Behaviour unchanged, apart from the name.
- [ ] 2. Several agents: conversation, queue, turn, confirmations, model and audit per agent. Voice stays one call at a
      time. Annie can be written to in General.
- [ ] 3. Knuth answers the user's WhatsApp chat, and groups take his character without any of his memory.
- [ ] 4. Handing over, and hearing back: an agent reports when something the user asked for is done or needs a yes.
- [ ] 5. General in Rune: rows with the agent's name, New conversation with an agent, New agent, edit character and memory.
- [ ] 6. Voice: who answers.

Steps 1 to 4 are Core, in this order, each on `main` only after it was used on the test Nexus. Step 5 can follow step 2.

## Checks that matter

- No file can give an agent a tool outside its sets, and the group version of Knuth never receives memory, the facts about
  the user, or another chat.
- Two agents at work never mix answers, confirmations or memory: a yes to Annie does not confirm something of Nex.
- The Manager's existing tests pass unchanged after step 1.

## Questions for the user

1. Does Knuth hand food to Annie and coding to Nex? Recommended: yes.
2. Who answers by voice when no name is said? Recommended: Annie.
3. Shared facts about the user plus a private memory for each agent? Recommended: yes.
4. The characters. Proposed: Nex calm and dry; Annie warm and sassy; Knuth witty and precise.
