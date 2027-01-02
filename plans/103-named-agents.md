# 103 — Named agents in General

State: **steps 0 to 4 and 5a on `main`** (2027-01-02), not released. The user chose to merge now and test over the next
days. Voice (step 6) is
researched and waits for the user. Direction and reasons: [101](101-connections.md).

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

### Text from outside

A review found that a web page could make Annie ask Nex to run a command: Nex has the user's authority, and the check for
risky commands only knows patterns. So:

- Once a conversation has received text from outside (a page, a search, a message of someone else, another session), Core
  marks it, and the agent cannot know or change that.
- From a marked conversation, asking an agent that can touch the computer, sessions or connections first shows the user
  **the complete request** and waits for his yes. One yes for the whole job; risky steps inside still ask as always.
- From an unmarked one ("create a shopping list") nothing changes.

The user asking in a group gets the same limit, because others read the answer. Knuth offers to answer in the direct chat.

## Steps

- [x] 0. General on the rail, and WhatsApp chats visible in Rune. On `main` since 2027-01-02.
- [x] 1. Agents on disk: load, check, migrate the Manager's soul and memory to Nex. Still one agent running. Behaviour
      unchanged, apart from the name and his character. On `main` since 2027-01-02.
- [x] 2. Several agents: conversation, queue, turn, confirmations, model and audit per agent. Voice stays one call at a
      time. Annie can be written to in General. Built as one Manager service per agent, so that nothing can mix;
      toolboxes take effect here. An agent's toolboxes divide the work; they are not a sandbox (`browser_exec` runs
      Python).
- [x] 3. Peers: the list in the prompt, `ask_agent`, and for whom the answer is, enforced by Core. Reviewed twice; text from
      outside, the exact request in the question, and the yes that belongs to it are described below.
- [x] 4. Reporting back: an agent reports when something the user asked for is done or needs a yes (design below; NEX-5).
      Uses the same outbox as routines ([104](104-routines.md), "Telling the user"). On `main` 2027-01-02, for work handed over
      on WhatsApp; docs: [general agents](../docs/general-agents.md#reporting-back). Reviewed once by a separate agent, which
      found two ways for an unrelated yes to approve a command; both fixed and tested. **Not yet used with real models or the
      real WhatsApp account:** that is the trial in [101](101-connections.md#the-trial). Left: reporting for work given at the
      computer when he asks for it. From the first real use (2027-01-02): on WhatsApp nobody waits for another agent any more.
      Knuth says he is on it after 5 seconds and writes again with the answer
      ([docs](../docs/general-agents.md#nobody-waits-on-whatsapp)). Reports themselves were not used yet: Nex answered that
      request by himself, without a session.
- [x] 5a. Knuth answers the user's WhatsApp chat and can list and read the WhatsApp chats; in groups he has his name and
      character and nothing else. Running on the test Nexus with the user's account since 2027-01-02.
- [ ] 5b. Passing a friend's question on to the user. Needs outgoing messages ([104](104-routines.md), step 2).
- [ ] 6. Voice as the agent itself: the experiment above, then the design it points to.
- [ ] 7. Toolboxes: the format, then *meetings* and *location* for Annie.
- [x] 8. General in Rune: rows with the agent's name, New conversation with an agent, the user's words without the
      context block, tickets of all projects, New agent, and editing character and memory (2027-01-02). A new agent
      starts without toolboxes; they are set in its `agent.md`.

The order of what is left, together with 101 and 104, is in [101](101-connections.md#order-of-work).

## Reporting back (decided 2027-01-02)

- **A report follows the session, not a ticket.** Core stores a durable link from the coding session to the user's door when
  Nex starts or steers it. This changes the earlier rule that such work becomes a ticket: most jobs are too small for one,
  and whether tickets stay is decided only after 2027-01-08. When the session has a ticket, its questions are reported too.
- **When:** always for work handed over from the user's direct WhatsApp chat; at the computer only when he asks for it.
- **What:** one message each for done, failed, a question, and an approval (with the complete command). Done means that the agent,
  its sub agents and its background jobs have all finished; the end of a turn alone is not done.
- **Exactly once:** each event of a session is reported once, also across a restart of Core or the bridge.
- **The answer** goes word for word, by Core, to the question it belongs to, without an extra yes, although the report marked
  Knuth's conversation as holding outside text. It is accepted only from the user's own typed words in his direct chat. With
  several open questions, a bare "yes" or number chooses none and Knuth asks which one. A yes counts for that one action.
- **Only the owner's direct chat** may receive a report. Groups and friends' chats can neither cause nor see one.

## Voice: the voice is the agent (researched 2027-01-01)

**Why it feels like two people:** in every voice mode one model talks and another thinks. The voice model has its own
prompt and answers small things itself. What the Manager finds out comes back to it, and it says that again in its own
words. In `duplex`, the mode in use, Core gives the voice model neither the character, the memory nor the state of Nexus.

**Why it was built so:** speed. The Manager's model needs 3.4 s (median of 323 requests in 30 days; 4.9 s for one in ten)
before its first word, on top of 0.8 s to notice the end of speech, and recognising and speaking. The voice models alone
answer in about 1.6 s.

| Design | Is it Nex? | First sound |
| --- | --- | --- |
| **One brain:** speech to text, Nex himself, text to speech | Fully | About 4.5 to 5 s with today's model and settings (estimate) |
| **One mind, quick tongue:** a fast voice listens and reacts; everything with content is Nex's own words, spoken as written | Yes, if the voice may say very little by itself | 1 to 2 s for the reaction, then Nex |
| **The voice model is Nex**, with his tools and memory | Fully | Fast, but unknown whether such a model handles his tools and confirmations well |

**Proposal: one brain as the base**, because it is the only one that cannot contradict itself, **and a quick tongue only
for what is still too slow**: a short reaction in Nex's manner ("Let me look"), never a fact, an answer or a promise.

What holds for any of them, and so belongs in steps 1 and 2:

- Nex's conversation is the only transcript. What was said aloud is in it, word for word.
- Nex's words are spoken as written, not retold.
- Character, memory and state come from the agent; no voice mode has a prompt of its own beyond how to speak.
- Each agent has its own speaking voice. "Let me talk to Annie" hands the call to her with the user's request, and not
  with Nex's memory or his open confirmations.

**Experiment that decides it:** the time to Nex's first sentence for faster models and lower effort with the same prompt and
the same ten spoken requests. Under about 2 s, one brain is enough and the quick tongue is not built.

## Together with Tickets

[Tickets](102-tickets.md) are built at the same time by another session, land first, and this work is merged after them.

- **Reporting back (step 4) does not need a ticket** (2027-01-02, see above); before, work that outlives one answer was to
  become one. Revisit when tickets are kept or stopped (≥ 2027-01-08).
- Quick questions between agents stay `ask_agent` and make no ticket.
- General agents need the `ticket` tool. Knuth in groups and friends' chats must never have it: to be tested after the
  merge, because tickets are offered to new sessions by default.
- In Rune, the Board shows tickets across all projects while General is selected.
- Tickets limit automatic starts and voice until the week of trial is over; reporting back starts nothing by itself.

## Checks that matter

- No file can give an agent a tool outside its toolboxes.
- In a group or a friend's chat no agent is asked, no memory is read and no other chat is seen: tested with a model that
  tries everything, not only with a friendly one.
- For whom an answer is survives every path: an asked agent, one asked by it, a result that comes later, a restart.
- Two agents at work never mix answers, confirmations or memory: a yes to Annie does not confirm something of Nex.
- The Manager's existing tests pass unchanged after step 1.

## Open

0. Voice: does the user prefer Nex's own answer after about 2 s, or an instant reaction first and the answer later?

1. Where Annie gets the user's location: his iPhone is the only source that is always right, and needs a small part in the
   Nexus iOS app or an iOS Shortcut. To be looked into in step 7.
2. Cabs: no official connection was looked for yet. The phone ([100](100-phone.md)) may be needed.
