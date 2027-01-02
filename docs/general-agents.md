# General agents

General agents are named characters with their own job description, memory, tools, confirmations and model. They
live under `$NEXUS10_HOME/general/<id>/` (default `~/.nexus/general/`), one folder per agent. Step 2 of plan 103
runs several at once: each General agent has its own `ManagerService` (`nx-manager/src/registry.rs`, keyed by id)
with its own conversation, queue, turn, worker, confirmations, baselines, revisions, rate limits and recap. Voice
stays Nex's: only Nex opens a voice call, and every `/api/manager/*` route means Nex unchanged.

```text
$NEXUS10_HOME/general/<id>/agent.md     optional for built-ins, required for the user's own
$NEXUS10_HOME/general/<id>/memory.md    optional
```

`<id>` is 1–32 lowercase letters, digits or `-`, starting with a letter. Directories are created `0700` and files
`0600`.

```markdown
---
name: Annie
description: Everyday things: reminders, weather, where you are, cabs, food, meetings, questions
toolboxes: [web, browser, connections, meetings, location]
---
You are Annie: warm, sassy and quick, and you never forget a thing…
```

| Key | Type | Meaning |
| --- | --- | --- |
| `name` | string, required | 1–32 characters, one line |
| `description` | string, required | One line, at most 160 characters |
| `model` | string, optional | Provider/model reference used for this agent's conversations; absent means `[manager] model`; ignored for Nex |
| `effort` | string, optional | Reasoning effort used for this agent's conversations; absent means `[manager] effort`; ignored for Nex |
| `color` | string, optional | A client hint |
| `toolboxes` | list of toolbox ids | The agent's toolboxes; tools outside them are refused at runtime |

Any other key, an unknown toolbox, a missing body, a body over 8,000 characters, invalid UTF-8, a bad id or a
symlink leading out of the agent's folder makes that agent unusable: it is reported in `problems` with its id, path
and error, and never stops Core or the other agents. A broken user copy of a built-in falls back to the embedded
built-in and is reported; a routine run owned by that agent still cannot start until its file is fixed.

Agents are reloaded from disk without a restart whenever `GET /api/general/agents` runs and when a turn starts.
The global `general.agents` event (`{}`) announces any add, change or removal, and `general.agent {id, running,
session_id}` announces a turn start/end or a conversation change for one agent. Non-Nex agents publish no `manager.*`
event; `manager.*` belongs to Nex alone.
Removed or broken agents take no new messages, with the reason in a 409 (`agent_unavailable`), while their existing
conversations remain readable. Character edits (`edit_soul` or `PUT /api/general/agents/{id}/character`) apply to
the next conversation for non-Nex agents, because the character is frozen into the conversation's system prompt;
Nex's dynamic `<soul>` behaviour is unchanged.

## Built-in agents

Built-ins are embedded in `nx-manager` (`crates/nx-manager/src/general_agents/`) with ids `nex`, `annie` and
`knuth`. A user `agent.md` with a built-in's id replaces it as a whole, and is reported with `builtin: true`,
`customized: true`.

- **nex** — Nex: coding sessions, files and everything on the computer. Toolboxes: sessions, computer, web,
  browser, connections, screen.
- **annie** — Annie: Everyday things: reminders, weather, where you are, cabs, food, meetings, questions. Toolboxes: web, browser,
  connections, meetings, location.
- **knuth** — Knuth: WhatsApp: your chats and your groups. Toolboxes: web, whatsapp.

Core adds the safety sentence from `default_soul.md` outside every file: a personality never changes what may be
said or done; safety, truthfulness and the tool rules always come first.

## Toolboxes

Toolboxes are fixed names in code, each with a one-line description. One table in `nx-manager/src/toolboxes.rs`
maps every tool definition to exactly one toolbox, `basics` or the internal `voice` set; a unit test fails if a
tool is in none. `basics` is always present. `voice` (`report_progress`) belongs to Nex alone: it is not an
agent-file toolbox, and other agents neither see nor can call it. The frozen catalog of an agent's conversation
contains only its toolboxes' tools, the basics and (for Nex) voice (Nex's built-in catalog is unchanged, byte for
byte and in the same order), and a runtime call outside the toolboxes is refused, including a call nested inside
`code`.

| Id | Description |
| --- | --- |
| `sessions` | Coding sessions: find, read, start, steer and answer them |
| `computer` | Files, shell and code on the computer |
| `web` | Web search and reading pages |
| `browser` | The user's browser: pages, tabs and screenshots |
| `connections` | Connected MCP servers and their tools |
| `screen` | See and show things on the user's screen |
| `meetings` | Meetings: what was said and what is coming up (no tools yet; the prompt does not mention them) |
| `location` | Where the user is: the `weather` forecast tool |
| `whatsapp` | WhatsApp chats and groups |

| Toolbox | Tools |
| --- | --- |
| `basics` | `remember`, `forget`, `read_soul`, `edit_soul`, `run_confirmed`, `ask_agent`, `skill`, `routine`, `search_conversations` |
| `voice` (Nex only) | `report_progress` |
| `sessions` | every session/project list, read, search, start, steer, answer, archive and approval tool (`project_brief`, `overview`, `find_sessions`, `session_status`, `read_session`, `start_session`, `send_to_session`, `answer_question`, `decide_approval`, `interrupt_session`, `archive_session`, `unarchive_session`) plus `start_recording` |
| `computer` | `read`, `grep`, `glob`, `bash`, `bash_output`, `bash_kill`, `edit`, `patch`, `write`, `code` |
| `web` | `web_search`, `web_fetch` |
| `location` (Annie only) | `weather` |
| `browser` | `browser_exec`, `browser_screenshot` |
| `connections` | MCP tools (`mcp_tool_search`, `mcp_call`) |
| `whatsapp` | `whatsapp_chats`, `read_whatsapp`, `answer_report` |
| `screen` | `show`, `clear_stage`, `navigate`, `open_website`, `open_project`, `open_session`, `current_view` |

`start_recording` sits with `sessions`: it records a meeting or a session on the user's machine, and there is no
recorder toolbox yet.

`weather` is in `location`, so only an agent with that toolbox (built-in: Annie) sees or can call it. It takes
`{place, days?}`: `place` is a one-line place name (at most 200 characters), and `days` defaults to 2 and must be a
whole number from 1 to 7. It resolves the place with Open-Meteo geocoding and reads the daily forecast from fixed
HTTPS Open-Meteo addresses through `nx_base::net::get` (5-second timeout, bounded response bytes, no redirects to
another origin), without searching the web. The result names the resolved place, region, country and timezone, then
one line per day: date, condition words, minimum and maximum °C, rain probability %, rain mm, and hours with rain
at or above 40%. Several places with the same name return the candidate places to choose from; missing or duplicate
data and network failures are plain `weather: ...` errors. Place, region and country names are whitespace-collapsed
to one line and at most 60 characters. A weather result is non-tainting (`NON_TAINTING_TOOLS`). The `location`
toolbox prompt says: `Weather: use weather for any forecast; it is exact, so do not search the web for it. If you do
not know where the user is, ask them once and remember it.`

## Prompt

Nex uses one whole `nx-manager/src/prompt.txt`, byte for byte as it was at `2b589f6c` (tested with its sha256).
Every other agent gets `agent_prompt.txt` filled with its name, description, character text and only its own
toolbox files, inserted at `{toolboxes}` in toolbox order (`nx-manager/src/toolbox_prompts/`: `sessions`,
`computer`, `web`, `browser`, `connections`, `whatsapp`, `screen`, `location`). The `meetings` toolbox has no tools
and no prompt file; `voice` is not a prompt file because only Nex has it. The
`whatsapp.txt` prompt is short: `whatsapp_chats` and `read_whatsapp` are read-only, Knuth cannot send messages to
others yet and must say so when asked, and an answer to a report goes on with `answer_report`. Every non-Nex agent's Routines line also says:
`Everyday reminders belong with Annie: if you are not Annie, ask her to set them.` and that a one-off reminder is set by the agent itself (`routine` `once`). Character text includes the safety sentence Core adds
outside every file. The `nexus_state` block about sessions is sent only to agents with the `sessions` toolbox.

Knuth's character body is also inserted into every WhatsApp group and friend chat prompt (frozen when that chat
session starts), so the model in those chats sees it. Nothing private belongs in Knuth's character: no memory,
secrets, family details or anything a group member should not read.

## Peers

Every agent's frozen prompt lists the other usable agents as `Name (id): description`, followed by: "They remember
things you do not: what the user told them stays with them. Before you say you do not know something about the user
or what they said, ask the agent who most likely heard it." Knuth is in the list like every other usable agent
(there is no hidden peer), and `ask_agent` reaches him; with no peers there is no section. For Nex the section is
appended after the unchanged `prompt.txt`. Adding an agent shows it from the next conversation, never in a running
one.

`ask_agent {agent, request}` is in every General agent's basics and never in `chat` sessions. `agent` is an id or
name, `request` 1–2,000 characters; at most five asks run in one turn. It returns JSON
`{agent, status, answer, confirmation?}` with status `done`, `needs_confirmation`, `failed`, `still_working` or
`refused`. The asked turn is queued in the other agent's own current conversation (created when none exists), stored
with origin equal to the asking agent's id. Core writes its input as `<user_said source="…">` with the verbatim
words of the turn in which the asking agent was addressed, then `<asked_by agent="…">` with the neutralised request
and the note that the asking agent wrote it for the user, to do only what serves those words, and that the final
message goes to the asking agent, not the user. Nothing of the asking agent's memory, character, conversation or
page text travels with it.

Every turn carries an explicit audience (`owner` or `others`; missing or unknown counts as `others`) and a chain of
agent ids. General agent turns are `owner`; WhatsApp `chat` sessions are `others`. `ask_agent` and the asked service
both refuse any audience but `owner`; both refuse an agent already in the chain and a chain longer than two asks
(user → A → B → C). A registry wait graph refuses an ask that would close a circle, saying the other agent is busy
with something for you. An asked turn has authority exactly when the asking turn had it, and is not a user
utterance of the asked agent: it neither advances the utterance counter nor confirms or clears pending confirmations
there.

A risky call stopped by the gate in an asked turn stays stored with the asked agent; every stopped call in that
turn (at most five, in order, each with its own id) is passed back to the asking agent, and extra calls are dropped
and reported. A stopped call in an asked turn can never be confirmed in the asked agent's own conversation. Nested
asks pass the confirmation back step by step (user → A → B → C), so the user's yes in the asking conversation runs
exactly C's stored call once. The asking agent gets `needs_confirmation` with its own confirmation id and the stored
call's Core description (the complete command up to 1,500 characters, and every path and size for `write`, `edit`
and `patch`), asks the user, and only the user's clear yes in that conversation (same rules: later utterance, a bare
yes cannot choose between several) runs the exact stored call in the asked agent's service once, if its toolboxes
still allow it. An ask confirmation, and every confirmation in a tainted conversation, is usable only in the next
user utterance after the block that showed it, then stale; other confirmations stay usable up to three later user
utterances. A clear yes must start the utterance or be the whole utterance as a yes phrase ("yes", "yes please",
"ja, mach das", "ok do it"); "Yes, London" answering another question does not count. If the asked agent is busy
with another turn at the yes, Core waits up to the normal ask wait, then runs; if the wait runs out, the
confirmation stays usable for its retry and the refusal says so. A no drops both. A yes in the asked agent's
conversation, a quoted or forwarded yes, a removed toolbox, a removed agent or a Core restart never run anything
else; the asking service gets a refusal saying so. `ask_agent` waits up to 120 s
(test seam `set_ask_timeout_seconds`), then returns `still_working`; the late result is bound to the conversation
that asked, kept (at most five, clipped at 4,000 characters with a notice) and given once at the start of that
conversation's next turn in a fenced block; after a rollover it is dropped with one audit line. A confirmation can
only be confirmed by an utterance from a turn after the turn in which its question was given to the asking agent,
and that turn ended; a late result's question counts from the turn that delivered it. Interrupting the asking turn
does not stop the asked turn. Audit records one `ask_agent` row with both agents and `chain`; rows of asked turns
and confirmed calls carry the chain.

### Earlier conversations

`search_conversations {query?, day?, since?}` is in every General agent's basics (`nx-manager/src/history.rs`). It returns
exchanges, the user's words with the agent's answer and their local time, from the agent's own conversations, archived ones
and the current one included: at most 8, those with most of the query's words first, or the newest first for a day alone.
`day` is `today`, `yesterday`, a weekday or a date. Some of the words are enough. It never reads another agent's
conversations (memories are not shared; an agent asks with `ask_agent`), routine runs, or WhatsApp groups and friends' chats,
and those chats do not have the tool. The result marks the conversation as holding outside text only when something it found
stands in a conversation that does; conversations from before that mark existed are judged by the tools they used.

### Outside text and taint

Core marks a General agent's conversation as tainted as soon as it receives text from outside, from what was
delivered, never from the model: the result of any tool except the explicit non-tainting list in
`nx-manager/src/taint.rs` (unknown tools taint, including `web_search`, `web_fetch`, `browser_exec`,
`browser_screenshot`, `mcp_call`, `read_session`, `whatsapp_chats`, `read_whatsapp` and
other session or chat text readers), a forwarded or quoted message, a request from a tainted conversation, or an
answer or late result from a tainted conversation. `routine` is non-tainting too: its result is Core-authored and
echoes the user's own requests; `weather` is non-tainting (numbers and cleaned place names only). `ask_agent` alone is
decided by the answer's source. A routine run's session is marked like any other conversation; when a tainted run
tells the user, the conversations that receive the message (the agent's, and Knuth's for WhatsApp) are marked tainted
too. The mark lasts for the life of the conversation, is stored durably in the existing preference table, and a
rollover recap carries it to the next conversation.

From a tainted conversation, `ask_agent` to an agent with the `computer`, `sessions` or `connections` toolbox does
not start. Core stores it as a pending confirmation of the asking agent and returns `needs_confirmation` with
`<Agent> will be asked to: "<the complete request>"`. Only the user's later clear yes runs exactly that ask once
through `run_confirmed`; a risky call stopped inside it still needs its own yes. An untainted conversation asks as
before, and an ask to an agent without those toolboxes needs no such yes. An ask let through only because the
target lacked those toolboxes is refused at the start of its asked turn if the target has one now, with the reason
and nothing run. A failed taint read counts as tainted; a failed write keeps the mark in memory for the rest of the
process and logs a warning.

In a tainted conversation, `remember` runs at once only when at least 80% of its content words (case, endings and
stop words ignored; "the user's" fillers ignored) occur in the user's own typed or spoken utterances of that
conversation; otherwise Core stops it for confirmation with the complete remembered text. `edit_soul` in a tainted
conversation always needs confirmation with the complete new text. `forget` needs no confirmation. An untainted
conversation keeps the ordinary `remember` and `edit_soul` behavior.

When a typed, speech or WhatsApp turn ends with confirmations created or delivered in it, Core adds a `To confirm:`
block as a final text part of the turn's final assistant message: one indented entry per confirmation, numbered
when there are several, built from the stored call's description (including asks and forwarded calls). Control,
zero-width and bidirectional characters are shown as escapes; line breaks inside a request stay line breaks and
every line is indented. The block is in the stored timeline, the next model context and the `/api/manager/message`
text; a speech turn stores it without speaking it, and a turn with no assistant text stores the block as its own
assistant message. The prompt tells agents Core adds it, so they ask only a short question.


## Routines

A General agent can own routine automations: global automation files with `general_agent: <id>`, normally created by
the agent's `routine` tool under `$NEXUS10_HOME/automations/<agent>-<routine>.md`. The `routine` tool is in `basics`
and declared up front for new conversations: `list` shows every line of that agent's routines with its time, day,
text and id; `add` adds one one-line request (at most 300 characters) to the routine whose time fits within 30
minutes, or creates a named/slot routine when a time is given and no existing routine fits; `remove` removes one line
by id and deletes the file when it was the last line. The file's `cron` is a single daily time, its body keeps
`- YYYY-MM-DD · <request>` lines, and hand-written lines and frontmatter are preserved. On the user's own request in
an Owner conversation, `add` and `remove` run without a second approval; forwarded or quoted text, web pages and
routine runs cannot add or remove. In an asked turn, `add` runs at once only when at least 60% of its content words
occur in the user's own words of that turn chain (the same overlap rule as `remember`), otherwise it is stored as a
confirmation with the complete line and time and passed back to the user through the asking agent; `remove` in an
asked turn always confirms. In a tainted conversation the change is stored as a confirmation and runs once on the
user's clear yes through `run_confirmed`; a WhatsApp turn adds `(WhatsApp)` to the stored line so the routine tells
the user through that door, and an ask through a chain keeps the door of the user's own message. The tool is not
available in WhatsApp groups or friend chats (`kind: "chat"` sessions have only `web_search` and `web_fetch`).

Each routine run is its own Manager-kind session (`launched_by: "automation"`) owned by the agent but not its current
conversation or episodes. Its frozen snapshot removes `routine` and adds `tell_user` and `nothing_to_tell`, which the
runtime binds to the automation service; the run may only use its fixed allow list (`web_search`, `web_fetch`,
`weather`, read-only MCP tools, `read_soul`, `skill`, `whatsapp_chats`, `read_whatsapp`, `ask_agent` to agents without
`computer`, `sessions` or `connections`, `tell_user`, `nothing_to_tell`), may look and tell the user, never act, and
its report is recorded once on the firing (`data.routine`). A run that ends without reporting is recorded as
`could_not_check` and tells the user `<routine name>: could not check` (or the plain failure reason when the turn
failed). A run that cannot start (broken agent file, model or provider unavailable, Manager off, missing consent) or
is skipped as more than 3 hours late tells the user one line with the routine's name and reason through the same path
and door as a told message, whatever `notify` says, at most once a day per routine and reason; with the Manager off
only the ordinary notification path is used. `browser_exec` and `browser_screenshot` are
also refused in every asked turn that has no authority. A message through WhatsApp goes to the outbox and into the agent's and Knuth's
conversations; details, the late-run limit and the outbox contract are in [automations.md](automations.md#general-agent-routines)
and [channels.md](channels.md).

`change {id, at}` moves a one-off reminder to another time and `remove` cancels it; both need the user's own request but never
a second yes, because only his own message to himself is affected. A time from now is exact to the second; the scheduler
looks every 15 seconds.

`once` sets a one-off reminder: `line` is what to remind of, `at` is `HH:MM` (its next time), `YYYY-MM-DD HH:MM` or a
time from now (`20m`), at most a year ahead. Any agent sets it itself, for the user's own words only, as `add` does. In a
tainted conversation it needs no second yes when at least 80% of its content words are the user's own of this turn: no model
runs for it, and it only says its line back to the user. See [automations.md](automations.md#one-off-reminders).

## Nobody waits on WhatsApp

In a turn that the user's own WhatsApp message started, `ask_agent` waits 5 seconds instead of 120. Then the agent is told to
say in one sentence that it is on it, and its turn ends, so the user can write other things. When the asked agent is done, its
answer starts a turn of its own (source `late`, at the end of the queue). That turn has no words of the user: it may inform and
ask, not act. Its last message, with any `To confirm:` block, goes to the user's direct chat through the
[outbox](channels.md#outgoing-messages-outbox) once. If the user's next message already took the answer along, no extra turn
runs. The promise is stored (`ask.promised.<id>`) until a turn has delivered the answer; when Core restarts before that, the
user is told once that the answer is lost.

Messages from Knuth carry no name on WhatsApp, because he is the contact; other agents' messages start with theirs. He writes as
a person texts, and says honestly that he is not one when asked. Groups get the bridge's introduction that he is an AI.

## Reporting back

Work the user hands over from his direct WhatsApp chat is reported there (plan 103, step 4; `nx-server/src/follow.rs`).
When Nex's `start_session` or `send_to_session` runs in a turn whose words came from that chat (`user_via: "whatsapp"`,
audience `owner`, with authority, also through `ask_agent`), Core watches the root session and the tool result says so.
Work given at the computer is not reported; its door has notifications.

- **One message each** for an approval (with the complete call), a question with its numbered options, a failed turn, work
  that stopped because Nexus restarted, and the end. The end means that no session of the tree has a turn, a rate-limit wait
  or a queued message. Background jobs hold it back for at most two minutes, because some never end; the message then says how
  many still run. It carries the session's last words (at most 1,200 characters) or its ticket's question. Secrets are redacted.
  A session the user stops himself is not reported.
- Each report has a number: `Nex: #7 Fix the search asks: …`. It goes through the [outbox](channels.md#outgoing-messages-outbox)
  once, waits for the bridge for up to 24 hours, and is added to Nex's and Knuth's conversations, which it marks as holding
  outside text.
- A session that hands over to a continuation is followed there; the end is reported once, by the last one.
- State is stored (`follow.session.<id>`) and what to report is read from the session itself, so a restart neither loses nor
  repeats a report.

**The answer.** Knuth's `answer_report {report}` takes only the number. Core passes on the user's own words of this turn,
verbatim and without the `#7`, to exactly what that report is about: an approval, a question, the ticket's question, or the
session itself as its next message. So no second yes is needed, although the conversation holds outside text. Core refuses:

- a turn without the user's own words (forwarded, asked by another agent, a routine), and a report that was not sent yet, was
  answered or is no longer waiting;
- words that do not say which report is meant, when several wait. He names one by its number, by replying to that very message
  on WhatsApp, or (not for an approval) by a word of its title;
- for an approval, also when another message came after the report and the user does not name it; anything but a clear yes or a
  clear no; and a yes to a call too long to be shown in full, which can only be allowed in Nexus.

A question's option is chosen only when its number or label is the whole answer; anything longer arrives as written.

## Shared and per-agent state

Shared across all agents: config, provider consent, stores, events, MCP, the search service, the audit log (each
row carries the agent id in its `agent` column) and the WhatsApp message/channel services. Each agent has its own
current episode, episode preference (`manager.episode` for Nex, `manager.episode.<id>` for others), recap and
locked state. Session ownership is recorded in the existing snapshot `agent` record (`agent.id`); sessions from
before named agents, and snapshots without it, belong to Nex. New episodes are titled with the agent's name. When an
agent's current episode is archived, asking for its current conversation rolls over to a new episode linked by
`continued_from`, whose first turn carries the recap of its own archived episode. `general_agent` in session JSON is
the real owner (`nex` for old Manager sessions, `knuth` for chat sessions, `null` otherwise). Manager session JSON
and snapshot rows also carry `last_user_message`: the plain words of the user's own last message, on one line and at
most 80 characters, or `null` when none. Utterances that are only a yes, a no or thanks (using the same clear
yes/no rules as confirmations and a short thanks list) are skipped in favour of the newest other utterance, or the
newest utterance when all are like that. General agents get only their toolboxes' tools, so they do not get the
`ticket` tool yet; ticket links, ticket tools and ticket notices (including the forgotten-update notice) never reach
Manager or chat sessions, and chat sessions never have ticket text or ticket route effects.

## Nex is the Manager

The Manager runs as the agent **Nex**. Its character is the body of `general/nex/agent.md` (or the built-in Nex
when there is no user copy), and its memory is `general/nex/memory.md`. They keep their way into the context
(`<soul>` and `<manager_memory>`), revisions, limits, tools (`remember`, `forget`, `read_soul`, `edit_soul`) and
routes (`GET/PUT /api/manager/soul`, `GET/PUT /api/manager/memory`). `edit_soul` and the soul route change only the
body; the frontmatter stays. When there is no user copy of Nex, they first create one from the built-in
frontmatter. Model and effort stay `[manager]` settings; `model` and `effort` in Nex's file are reported and
ignored. Other agents' memory and character files are `general/<id>/memory.md` and `general/<id>/agent.md`; their
tools and routes use their own paths and never fall back to Nex's files. The fallback model stays `[manager]`
`fallback_model` for every agent.

New episodes are titled `Nex` and stay `kind: "manager"`. Session JSON carries `general_agent: "nex"` for Manager
sessions (old ones included), `"knuth"` for WhatsApp chat sessions (`kind: "chat"`), and `null` otherwise.

## Migration from the Manager's old files

On startup, once, when `general/nex` does not exist and `manager/` does:

- `manager/memory.md` is copied to `general/nex/memory.md`.
- `manager/soul.md` becomes a user copy of Nex's `agent.md` only when it differs from every default soul ever
  shipped (their sha256 hashes are kept in `nx-manager/src/general.rs`). Otherwise Nex keeps the new built-in
  character.
- A read error other than `NotFound` on `manager/memory.md` or `manager/soul.md` stops the migration with a warning
  naming the file (nothing is migrated); it is retried on the next start.
- The old files are never deleted or changed. The new files are staged in a temporary folder and renamed into
  place together, so a crash leaves either no `general/nex` (completed on the next start) or the complete agent.
- With no `manager/` there is nothing to do.

## In Rune

The plus beside Search in General opens **New conversation**, with **New agent** and **Edit agents** in its footer.
**Edit** above an agent's conversation opens the same editor at that agent (`nexus-rune/src/general_edit.rs`).

- **New agent** asks for a name, one line on what it does, and its character. The id comes from the name (`Travel Agent`
  is `travel-agent`, numbered when taken). Its first conversation opens. It has the basics only (talk, remember, ask the
  other agents); toolboxes, model and effort are set in its `agent.md`.
- **Edit agents** shows every usable agent, Knuth too, with **Character** and **Memory**. Unsaved text stays while
  switching between them, and closing asks first.
- An agent writes its own memory. When a file changed since it was read, the save is refused and the typed text stays:
  **Save mine** replaces the newer text, **Use the newer text** drops the typed one.

The phone has neither.

## API

| Route | Returns |
| --- | --- |
| `GET /api/general/agents` | `{agents: [{id, name, description, model, effort, color, toolboxes, builtin, customized, path, running, session_id}], problems: [{id, path, error}], toolboxes: [{id, description}]}`; `running` is whether a turn is running for that agent and `session_id` is its current conversation or null; broken/removed agents are reported in `problems` |
| `GET /api/general/agents/{id}` | the same agent object plus `body`; 404 when no usable agent has that id |
| `POST /api/general/agents` | `{id, name, description, character}`, all required strings and nothing else: writes a new `general/<id>/agent.md` with `toolboxes: []` and returns 201 with the agent object plus `body`; 400 for an invalid value or an unknown field; 409 `agent_exists` when the folder or a built-in has that id. It never overwrites |
| `POST /api/general/agents/{id}/session` | `{new: false}` (default) returns or creates the agent's current conversation; `{new: true}` starts a fresh conversation, 409 `agent_busy` while a turn runs; 404 unknown agent; 409 `agent_unavailable` with the reason for a broken or removed agent |
| `GET/PUT /api/general/agents/{id}/memory` | like `GET/PUT /api/manager/memory` for `general/<id>/memory.md`: `{text, revision, limit, applies}`; PUT with a stale revision returns 409 `{error: "conflict", text, revision}`; 404 unknown, 409 unavailable |
| `GET/PUT /api/general/agents/{id}/character` | like `GET/PUT /api/manager/soul` for `general/<id>/agent.md` body: `{text, revision, limit, applies}`; `applies` is `next_conversation` for non-Nex and `next_voice_call` for Nex; PUT keeps the frontmatter and creates a user copy of a built-in first; 409 conflict/unavailable, 404 unknown |
| `POST /api/session/{id}/prompt` | for a Manager session, routes the text-only prompt to the owning agent's service; 409 `agent_unavailable` when that agent is broken or removed |

`POST` and `GET /api/manager/message` for `origin: "whatsapp"` mean Knuth's service, except an id Nex already holds
in memory, which stays with Nex's records; see [manager.md](manager.md) and [api.md](api.md#the-manager).
