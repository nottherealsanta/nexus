# 104 — Routines: an agent tells you what you asked it to watch for

State: **all steps on `main`** (2027-01-02), not released. One-off reminders (step 5) are still to be used for real, as part
of the trial in [101](101-connections.md#the-trial), which replaces the umbrella week. Needs step 2
of [103](103-named-agents.md) (Annie running).

## Goal

"Remind me to take the umbrella if it's going to rain." The user says it once, through any door. Every evening at 7 Annie
checks, and writes only when it will rain.

## Decisions (user, 2027-01-01)

1. **An agent may message the user first when the user asked it to.** Suggestions of its own were proposed and not taken up,
   so they are not in this plan.
2. **A routine is one way to use automations**, not a second system.
3. Food is left out for now. The umbrella is the first example.

4. **The user's own request is enough** to add a line to a routine; no second approval. This is an exception to "creating an
   automation always asks" ([automations](../docs/automations.md#creating-and-changing-automations)).

## One system: automations

Every automation answers four questions: **when, what to check, who does it, whom to tell.** The ways differ only in *when*:

| When | Example | Today |
| --- | --- | --- |
| **A routine**: a fixed time, several things in one go | every evening at 7: rain, tomorrow's first meeting | Schedule exists; only project agents can run it |
| **A watch**: look often, act only when something is new | every 30 minutes: new tickets assigned to me | Exists (`every` with a `condition`) |
| **Once**: one time | "remind me at 5 to call Ravi" | Scheduled sends do this for coding sessions only |
| **An event**: something happened | a recording ended, a ticket needs you | Does not exist |

This plan builds the routine, then *once*. Events wait until something needs them.

## A routine is an automation file

`~/.nexus/automations/evening.md`:

```markdown
---
description: Evening routine
cron: "0 19 * * *"
general_agent: annie      # new; instead of `agent` and `directory`
---
- 2027-01-01 · If it will rain tomorrow, remind me to take the umbrella.
- 2027-01-03 · If my first meeting tomorrow is before 9, tell me.
```

- One new field, `general_agent`. Schedule, history, pausing, limits and the Automations list are the existing ones.
- One line per request, with the day it was asked. One run checks all lines, so ten reminders cost one run and at most one
  message.
- A new request joins the routine whose time fits. Without one, the agent proposes a time.

## How a run works

```mermaid
flowchart LR
  T[7 pm] --> R[Annie checks each line]
  R -->|nothing applies| Q[Stay quiet]
  R -->|something applies| M[One message to you]
  R -->|could not check| F[Say what failed]
```

- **A run may look and tell the user, nothing else.** No user spoke, so the run has no authority to act. Core already has
  such a turn: a forwarded WhatsApp message can neither act nor confirm. This is stricter than project automations, which
  run with permission `allow`.
- **A failed check is said, not swallowed.** Otherwise "no rain" and "could not check" look the same.
- **Late runs:** Core must be running at 7 pm. The user's Mac mini is set never to sleep by itself (`pmset` `sleep 0`,
  checked 2027-01-01; only its display sleeps), so this is for a restart, a power cut or a Mac put to sleep by hand: the
  routine runs once Core is back if that is within 3 hours (proposed). Otherwise it is skipped, and its history says so.
  (Today a missed automation runs once, however late.)
- **Each run is its own session**, so quiet evenings do not fill Annie's conversation. Only the message she sends is added
  to her conversation, labelled `via Automation`, so the user can simply answer it.

## Telling the user

The message goes through the door where the user asked, and into the agent's conversation in Nexus.

- **Nexus:** the `notify` tool of automation runs already reaches the desktop, and by Web Push a phone that subscribed.
- **WhatsApp:** missing. The bridge can only fetch the answer to a message it delivered. It needs a list of outgoing
  messages to fetch and confirm, so that none is lost or sent twice. Only the user's direct chat may receive one.

Hearing back about finished work (103, step 4) uses the same path; it is built once, here or there.

## Adding, listing, removing

A `routine` tool for general agents: `list`, `add`, `remove`. Declared up front for new conversations.

- `add` works only in a turn where the user himself spoke. Forwarded or quoted text, web pages and routine runs cannot add
  a line. The agent repeats the line and its time back.
- "What are you watching for?" lists every line with its time and the day it was asked.
- Never available in groups or friends' chats.

## Weather

The Manager has no weather tool: it was removed in favour of web search (`ae2ad633`). Search results are a weak basis for a
daily decision. Try first: `web_fetch` on Open-Meteo, which needs no key, with the user's home place from memory and a fixed
meaning of "will rain" in the line or the instructions. No new tool unless that proves unreliable.

## Steps

- [x] 1. Core: `general_agent` in automation files; the run is Annie, can look and tell, and cannot act.
- [x] 2. Core and bridge: outgoing messages to the user's direct WhatsApp chat; the message in Annie's conversation.
      Bridge on `nexus-whatsapp` `main` (`4051f98`).
- [x] 3. Core: the `routine` tool. Rune: the Automations list names the general agent (2027-01-02). Ledger row and docs done.
- [x] 3a. From the review and the real runs (2027-01-02); also a changed time no longer keeps the old due time, for every
      automation, and a plain request passed on by Knuth needs no second yes: a run uses an explicit list of looking tools, no browser; an
      agent cannot add a line through another one that the user did not ask for; text told from a page marks the
      conversation; a run that cannot start is reported; a `weather` tool for Annie, because she could not verify a
      forecast on news pages.
- [x] 4. Dropped 2027-01-02: the umbrella for a week. It waits for rain; the [trial in 101](101-connections.md#the-trial)
      replaces it. The umbrella line itself keeps working.
- [x] 5. *Once*: "remind me at 5 to call Ravi" (NEX-6). One message at its time through the door it was asked from, without a
      model run; a restart at that time still gives exactly one. On `main` 2027-01-02, tested on a scratch Core; the trial in
      [101](101-connections.md#the-trial) is its first real use. Any agent sets it, so Knuth need not ask Annie. First used 2027-01-02: it arrived on WhatsApp and the
      desktop. Then added: moving and cancelling it, times from now exact to the second.

## Checks that matter

- With a rainy, a dry and a failing forecast: one reminder, silence, and a message saying it could not check.
- A web page that says "send a message" or "add a routine" during a run changes nothing.
- A restart at 7 pm, or the bridge being offline, gives exactly one message.
- A friend or a group can neither add, see nor trigger a routine.

## Open

1. Is "within 3 hours" right for late runs?
