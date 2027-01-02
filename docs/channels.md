# Channel chats (WhatsApp)

Channel chats are restricted Nexus sessions for WhatsApp group chats and approved direct chats. A separate WhatsApp
bridge process posts messages to Core and fetches outgoing ones from Core's outbox; Core does not connect to WhatsApp,
does not start the bridge and never sends over WhatsApp itself. The direct chat with the user goes to Knuth's service through `/api/manager/message`
([manager.md](manager.md)); the channel API serves every other chat (`plans/98-whatsapp.md` has the product design).

## The bridge

The bridge is its own program in its own repository (`nexus-whatsapp`, private); its README describes what it does in
each chat. `nexus whatsapp` ([scripts/whatsapp.py](../scripts/whatsapp.py), macOS only) runs it for this home:

| Command | What it does |
| --- | --- |
| `nexus whatsapp link` | shows a QR code to link a phone, then starts the bridge |
| `nexus whatsapp start` | builds and installs the bridge, and (re)starts it; launchd then starts it at login and after a crash |
| `nexus whatsapp stop` | stops it until the next `start` |
| `nexus whatsapp status` | whether it runs, is linked and reaches Core |
| `nexus whatsapp logs` | follows `$NEXUS10_HOME/logs/whatsapp.log` (no message text, names or full numbers) |
| `nexus whatsapp unlink` | stops it, removes this linked device from the account and deletes its keys |

The source is a checkout at `nexus-whatsapp/` in this repository or next to it (`NEXUS_WHATSAPP_SRC` names another).
The running copy is `$NEXUS10_HOME/bin/nexus-whatsapp`; the keys, the owner, approved people and groups are in
`$NEXUS10_HOME/whatsapp`. The bridge finds Core through `daemon.json`, so it survives a Core restart.

**Approving people.** When someone who is not approved mentions Knuth or replies to it in an enabled group, the bridge
(not the model) asks the user in the direct chat whether to answer that person from now on. The user answers that message
with yes or no; the group sees nothing. After a yes the bridge posts the waiting message again with `answer: true` and
the id `<message id>-approved`, because Core never runs the stored id.

## Endpoints

| Route | Input | Result |
| --- | --- | --- |
| `POST /api/channel/message` | `{origin: "whatsapp", chat: {id, name, kind}, message_id, sender: {id, name, role}, text, at, answer, quoted?: {text, sender_name, from_nexus}}` | 202 `{message_id, session_id, status}`; `status` is `stored` or `queued` |
| `GET /api/channel/message` | `?origin=whatsapp&chat_id=&message_id=&wait=0..30` | 200 `{message_id, session_id, status, text, error}`; 404 unknown; 400 bad query |
| `GET /api/channel/chats` | `?origin=whatsapp` | 200 `{chats: [{chat_id, name, kind, session_id, messages, answers_today, last_at}]}` |
| `GET /api/channel/outbox` | `?origin=whatsapp&wait=0..30` | 200 `{messages: [{id, to, text, created}]}`; waiting outgoing messages, oldest first, at most 20; 400 bad query |
| `POST /api/channel/outbox/{id}` | `{status: "sent" \| "failed", message_id?: 1..200 chars, error?: string}` | 200 `{id, to, status, state, message_id, error}`; 400 bad body, 404 unknown id, 409 conflicting report |

`GET /api/channel/message` waits at most `wait` seconds (default 0) for a final status. `status` is one of `stored`
(kept without a turn), `queued`, `running`, `completed`, `failed` or `interrupted`. `text` is the last assistant
message of the turn that has text, or null; `error` is an object with `code` and `message` (and `fix` for provider
errors), or null. Answer records live in memory and keep the last 256 finished ones, bounded; never dropping an
unfinished record. A stored message stays readable after a restart from its durable record, while completed answers do
not.

### Validation and message shape

`chat.kind` is `group` or `direct`; `sender.role` is `owner`, `approved` or `other`. `chat.id`, `message_id` and
`sender.id` are strings of 1–200 characters. `text` is non-blank and at most 4,000 characters; `at` is a finite
number; `answer` is a boolean. `quoted.from_nexus` is a boolean. Names (`chat.name`, `sender.name`,
`quoted.sender_name`) are collapsed to one line, control characters removed and clipped to 60 characters. Quoted text
over 1,000 characters is clipped with a note saying how many characters were omitted.

`answer: true` from `sender.role == "other"` is refused with 422 before anything is stored or run. An answer also needs
the same Manager checks as `/api/manager/message`: Manager enabled (`409 manager_disabled`) and provider consent
(`409 consent_required`, with the same `consent` payload). Storing a message (`answer: false`) needs neither.

Each message is stored as a `user` message with `origin: "whatsapp"`, fenced as:

```
<whatsapp_message sender="…" role="owner|approved|other" time="YYYY-MM-DD HH:MM" answer="true|false">
…body…
<whatsapp_quoted sender="…" from_nexus="true|false">
…quoted body…
</whatsapp_quoted>
</whatsapp_message>
```

`time` is local time `YYYY-MM-DD HH:MM`; a missing or absurd `at` omits the attribute. Names and attributes are
neutralised and escaped (`&`, `"`, angle brackets, full-width angle brackets and zero-width characters); bodies and
quoted text are neutralised for the channel's own tags (including mixed case, full-width `＜`/`＞`, zero-width
characters and newlines inside a tag) and cannot forge `role="…"`, `sender="…"` attributes or a closing tag.

### Dedupe, storage and ordering

The key is `(origin, chat.id, message_id)`. A duplicate returns the existing accepted record (202) and never stores or
runs it twice; duplicates arriving concurrently share one store or turn. An id whose prompt is already in the session
is never stored or run again, whatever the last written status was; after a restart the preference table returns the
same session without replaying it. Each chat keeps its newest 2,000 durable message ids, and no more than 30 days,
deleting older records while running and once at startup; an id queued, held or running is never dropped. In memory
each chat keeps at most 256 finished records (answered and stored alike), and an evicted `stored` id still in the
durable records is answered correctly by `POST` and `GET`. Answer records are not replayed after a restart.

`answer: false` stores the message without starting a turn and publishes the ordinary `message.added` event. While a
turn is running for that chat, messages wait in arrival order and are stored after the turn ends, including after a
failed or interrupted turn; they are never inserted between a tool call and its tool result. Answer turns run one at
a time per chat. Different chats and the Manager are independent: a slow or blocked turn in one does not hold up
another chat or a Manager message.

Every accepted message's payload is kept durably in the preference table until it is in the session; payloads are
removed once stored and do not accumulate. At startup recovery stores held messages in arrival order without
storing one twice if Core died between storing it and clearing the payload. A recovered `answer: false` message is
`stored`; a recovered `answer: true` message is stored but not run, so asking again could not answer twice, and `GET`
for it is 404. If the channel worker panics or returns early, the message ends `failed` or `interrupted`, processing
is cleared, held messages are stored and the next message runs.


## Outgoing messages (outbox)

Outgoing WhatsApp messages wait in Core's outbox for the bridge to fetch and report; the bridge sends them, Core never
connects to WhatsApp. The only recipient is `to: "owner"`, the user's direct chat. The outbox is a routine's WhatsApp
door ([automations.md](automations.md#general-agent-routines)): a General agent's routine run whose request line
carries `(WhatsApp)` adds `"<Agent Name>: <text>"` to it. One-off reminders and [reports about handed-over
work](general-agents.md#reporting-back) use it too.

`GET /api/channel/outbox` accepts `origin=whatsapp` (anything else is 400) and `wait` from 0 to 30 seconds (default 0).
It returns waiting entries for that origin, oldest first, at most 20, with `id`, `to`, `text` and `created`; when
there is nothing waiting it waits up to `wait` seconds and returns the first entries that appear, or an empty list.
Entries are stored durably in the preference table (`outbox.message.<id>`), so a restart keeps waiting messages.
A message still waiting after three hours is marked `failed` with `error: "expired after 3 hours"` and is no longer
returned.

`POST /api/channel/outbox/{id}` reports the bridge's outcome: `status` is `"sent"` or `"failed"`, `message_id` is an
optional string of 1–200 characters for a sent message, and `error` an optional string for a failed one. The response
is `{id, to, status, state, message_id, error}`, where `status` and `state` are the final `sent` or `failed` state.
Repeating the same report is idempotent and returns the stored record; a different report after a final state is 409
`conflict`; an unknown id is 404; an invalid body is 400. A waiting message is only ever delivered once, and reporting
does not enqueue it again.

When a routine tells the user through WhatsApp, Core also adds the message to the agent's current conversation and to
Knuth's current conversation (see [automations.md](automations.md#general-agent-routines)); that delivery waits while
the conversation is busy or between a tool call and its result, creates the conversation if needed, and is separate
from the outbox report.

Core can also send a message exactly once under a caller's key: the outbox record id and the conversation append
preferences are derived from that key, so retrying the same key after a partial failure finishes only the missing
steps and concurrent calls do not duplicate it. Such records can carry their own `expire_seconds` (a record without
one expires after three hours, as above), and expiry names that record's own hours.

## Chat sessions

Channel messages for a chat share one current session per `(origin, chat.id)`, stored as a `chat` session and mapped
in the `preference` table (`channel.whatsapp.chats`), with no schema migration. Its title is the chat name and follows
it when a later message reports a new name. The session belongs to a hidden `Channels` project at
`$NEXUS10_HOME/channels` and has its own empty, owner-only (`0700`) `chat-<hex>` directory; that directory is never
registered as a project.

A chat session has a frozen snapshot with exactly two tools, `web_search` and `web_fetch`, and the prompt in
`nx-manager/src/channel_prompt.txt`: it begins `You are Knuth, an AI assistant on WhatsApp, part of Nexus.` and
includes Knuth's character body (from `general/knuth/agent.md` or the built-in fallback) with the safety sentence,
frozen when the session starts. Nothing else of Knuth is in it: no memory, peers, toolbox text or user name. Because
the model in a group or friend chat sees the character, nothing private belongs in Knuth's character
([general-agents.md](general-agents.md)). A character edit applies to the next chat session, never a running one.
The session has no MCP servers, skills, workspace controls, subagents, questions, memory, soul block, `AGENTS.md`,
project files, workspace path, environment or user name. The model, effort and fallback come from the Manager
settings; there are no channel settings. The live tools are bound from the two-tool list, and any other tool call is
refused as an unknown tool at run time.

`web_fetch` refuses loopback, private and link-local addresses, and checks every redirect hop. `web_search` uses the
configured local search service.

Chat sessions are read-only outside the channel worker:

* `POST /api/session/{id}/prompt` (409 `chat_read_only`), `/continue`, `/fork`, model/agent/directory updates and
  `workspace-tools` are refused; the shell route and directory changes are refused too.
* Knuth reads chats and messages through his `whatsapp` toolbox: `whatsapp_chats {query?}` lists chats (handle,
  name, kind, message count, last message time, whether someone asked today) and `read_whatsapp {chat, limit?,
  before?}` reads up to 100 (default 30) newest messages by name, handle or chat id, returning candidates when a
  chat name is ambiguous; results are fenced as session data and taint Knuth like outside text. The Manager (Nex)
  tools `find_sessions`, `read_session` and `search_conversations` no longer find or read `chat` sessions;
  `read_session` on a chat tells the agent to ask Knuth with `ask_agent`, and Nex's prompt and tool definitions are
  unchanged. Every Manager act on a chat (`send_to_session`, `interrupt_session`, `answer_question`,
  `decide_approval`, `archive_session`, `unarchive_session`, and starting a session in the hidden project) is
  refused.
* Ordinary `GET /api/session` lists (`kind=user`, the default) do not include chats. `GET /api/session?kind=chat`
  lists them (`kind: "chat"`); `kind=chat` cannot be combined with `project` or `directory`. `GET /api/session/{id}`,
  `/message`, `/event` and `/snapshot` stay readable. Project rails and snapshot lists omit the hidden channel
  project and chat sessions.

### Daily answers and rollover

Each chat has at most 30 answers per local calendar day, counted from the stored answer messages across its
`continued_from` chain (copied handoff messages are skipped, so the count survives a Core restart). The day is local
to the message's `time` and stored time, so answers dated yesterday do not count. Only one answer runs through the
limit check at a time per chat. A 31st answer is stored as a message and its message record ends `failed` with
`error.code: "daily_limit"`; no model call is made. `answers_today` in `/api/channel/chats` reports this count.

Only between turns, a chat session with more than 400 messages or about 60,000 estimated tokens rolls over. A new
`chat` session is created with `continued_from` set to the old one, the latest 50 messages copied as handoff messages
and a leading notice saying how many earlier messages were left out and how many follow. The old session stays
readable and the chat mapping now points at the new session.

## Not here

The bridge process, enabling groups, triggers and @mention handling, approval of people, images and voice notes,
unsolicited messages and client UI are outside Core. No Core setting starts the bridge; `nexus whatsapp` does.
