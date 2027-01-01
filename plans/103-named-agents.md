# 103 — Named agents in General

State: **approved direction, step 1 next** (2027-01-01). The General rail entry is in progress on a Rune branch. Voice
(step 6) is being researched. Direction and reasons: [101](101-connections.md).

## Goal

General holds several agents with names, characters and memory: **Nex** (coding sessions), **Annie** (personal
assistant), **Knuth** (WhatsApp), and any the user adds.

## Decisions (user, 2027-01-01)

1. **Agents know their peers** and what each does. The user can ask any of them for anything; the one asked gets it done
   by the right one.
2. **Nex** does everything about coding, and everything that changes files, folders or the computer. **Annie** does
   everyday things: where the user is, a cab, what was said in earlier meetings.
3. **Tools are loaded when needed**, each with instructions on how to use it.
4. **Memories are not shared.** An agent finds out by asking another one.
5. **What is private stays private:** an approved friend must not learn the user's location by asking Knuth.
6. At the computer, **Nex answers by voice**. The voice assistant and the Manager must come closer together, so that the
   voice is the agent.
7. Characters: Nex calm and dry; Annie warm and sassy; Knuth witty and precise.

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
  annie/
    agent.md           name, model, toolboxes, and the character
    memory.md          what only Annie remembers
  nex/ …
  knuth/ …
```

```markdown
---
name: Annie
description: Everyday things: where you are, cabs, food, meetings, questions
model: copilot/gpt-6-luna
toolboxes: [web, browser, meetings, location]
---
You are Annie: warm, sassy, and you never forget a thing…
```

- Adding an agent is adding a folder, or **New agent** in General. Built-in agents come with Nexus; an edited one is the
  user's own copy.
- **The file holds character and job, never safety.** A toolbox Core does not know is an error, and no file can grant more
  than the toolboxes contain. Core adds the rules for tools, peers and confirmations to every agent's prompt.
- The prompt is frozen when a conversation starts, so an edited character applies from the next conversation.
- The user's existing soul and memory become Nex's; nothing is lost.

## Toolboxes

A **toolbox** is a set of tools with one page on how to use them well: *location*, *meetings*, *food*. It is made of what
exists: Core tools or an MCP server, and a skill file.

- The prompt lists each toolbox of the agent in one line. The agent opens one when it needs it, and then sees its tools
  and its page. This works as `mcp_tool_search` and `mcp_call` do now: the tool definitions sent to the model never
  change during a conversation, which keeps it fast and is required by the providers' caching.
- Each tool is marked look, prepare or commit ([101](101-connections.md)); an unmarked one counts as commit.

| Agent | Toolboxes |
| --- | --- |
| Nex | coding sessions and projects, files, shell, web, browser |
| Annie | web, browser, meetings (the recorder's transcripts), location; later cabs, food, calendar, email |
| Knuth | web, WhatsApp |

## Peers

- Every agent's prompt has one line per other agent: name and description, taken from its file. A new agent is known to
  the others from their next conversation.
- One tool, `ask_agent(name, request)`. The other agent works in its own conversation, with its own memory and tools, and
  answers the one who asked, who tells the user in its own words and says who did it.
- Work that takes long does not block: "Annie is on it", and the result comes when it is done (step 4).
- A commit comes back as a question. The user's yes, in the chat where he is, counts for exactly that action.
- An asked agent may ask one more, never back to one already asked, and at most two steps deep.

## Who is asking: privacy

The danger is not what Knuth knows, but what he can **find out** from the others. So the rule does not depend on any agent
behaving well:

**Every request carries for whom the answer is, and Core passes that on from agent to agent.** An agent cannot change it.

| The answer is for | Example | What the agents may do |
| --- | --- | --- |
| **The user**, in a private place | his direct chat, his computer | ask each other anything |
| **Someone else**, or a place others can read | a group, a friend's chat, also when the user asks in the group | web only. Knuth has no memory there and no `ask_agent` at all |

So a friend's "where is he?" cannot reach Annie, whatever he writes and however he tricks Knuth.

**Asking the user instead.** Knuth may pass such a question on, as a question to the user: "Rahul asks where you are. Tell
him?" The user can answer *no*, *yes*, or with his own words. On yes, Annie finds it out, and the user sees the exact text
before it goes to Rahul. This is the same rule as for every message sent to someone. Later the user may allow one kind of
question for one person, for a time ("Rahul may ask where I am until 6"); not in the first version.

The user asking in a group gets the same limit, because others read the answer. Knuth offers to answer in the direct chat.

## Steps

- [ ] 0. General on the rail, and WhatsApp chats visible in Rune. In progress (`nexus-rune` `feat/whatsapp-chats`).
- [ ] 1. Agents on disk: load, check, migrate the Manager's soul and memory to Nex. Still one agent running. Behaviour
      unchanged, apart from the name.
- [ ] 2. Several agents: conversation, queue, turn, confirmations, model and audit per agent. Voice stays one call at a
      time. Annie can be written to in General.
- [ ] 3. Peers: the list in the prompt, `ask_agent`, and for whom the answer is, enforced by Core.
- [ ] 4. Hearing back: an agent reports when something the user asked for is done or needs a yes.
- [ ] 5. Knuth answers the user's WhatsApp chat; in groups he has his character and nothing else. Passing a friend's
      question on to the user.
- [ ] 6. Voice as the agent itself. Research first; its own plan.
- [ ] 7. Toolboxes: the format, then *meetings* and *location* for Annie.
- [ ] 8. General in Rune: rows with the agent's name, New conversation with an agent, New agent, edit character and memory.

Steps 1 to 5 are Core, in this order, each on `main` only after it was used on the test Nexus. Step 8 can follow step 2.

## Together with Tickets

[Tickets](102-tickets.md) are built at the same time by another session, land first, and this work is merged after them.

- **Hearing back (step 4) uses tickets; it does not get its own machinery.** A ticket already keeps lasting work, says what
  needs the user (a decision, a review), and resumes when he answers. Work that outlives one answer becomes a ticket:
  Nex's coding work in its project, Annie's in no project (`GEN`). What is missing there and comes from here: telling the
  user through the door he used, and taking his "yes" from WhatsApp as the answer to that one ticket.
- Quick questions between agents stay `ask_agent` and make no ticket.
- General agents need the `ticket` tool. Knuth in groups and friends' chats must never have it: to be tested after the
  merge, because tickets are offered to new sessions by default.
- In Rune, the Board shows tickets across all projects while General is selected.
- To agree with that plan before step 4: tickets limit automatic starts and voice until the week of trial is over.

## Checks that matter

- No file can give an agent a tool outside its toolboxes.
- In a group or a friend's chat no agent is asked, no memory is read and no other chat is seen: tested with a model that
  tries everything, not only with a friendly one.
- For whom an answer is survives every path: an asked agent, one asked by it, a result that comes later, a restart.
- Two agents at work never mix answers, confirmations or memory: a yes to Annie does not confirm something of Nex.
- The Manager's existing tests pass unchanged after step 1.

## Open

1. Where Annie gets the user's location: his iPhone is the only source that is always right, and needs a small part in the
   Nexus iOS app or an iOS Shortcut. To be looked into in step 7.
2. Cabs: no official connection was looked for yet. The phone ([100](100-phone.md)) may be needed.
