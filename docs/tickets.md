# Tickets

A ticket is the lasting memory of a task; sessions are temporary workers attached to it. Tickets are files outside the
repositories, in `~/.nexus/tickets/` (`$NEXUS10_HOME/tickets/`), so worktrees do not diverge. HTTP and JSON are in
[api.md](api.md#tickets); the plan is [102-tickets.md](../plans/102-tickets.md).

## Files

`tickets/<ID>.md` is flat. The id is `<KEY>-<n>`: `KEY` is the first three letters of the project's name, upper case,
with a digit when another project has the same key; `GEN` is for tickets of no project. `tickets/index.json` keeps each
project's key and next number so a deleted id is not reused, and the order the user gave the To do tickets; a missing
index is rebuilt from the files, without that order. Pictures are
copied to `tickets/files/<ID>/`.

```markdown
---
id: NEX-14
title: Faster session search
project: prj_…               # null for a global ticket
status: in_progress          # todo | in_progress | done
needs_you: decision          # decision | review | blocked; absent when nothing is asked
asked: 2027-01-01T14:03:00+05:30
agent: orchestrate           # agent, model, effort, run_in: optional, used by Start
run_in: worktree             # checkout | worktree
plan: plans/102-tickets.md   # optional
worktree: /Users/…/wt/session-search
branch: session-search
sessions: [ses_…, ses_…]     # oldest first; the last one is current
created: …
updated: …
archived: …                  # when the user put it away; absent otherwise. Its status stays
---
## Goal
What the user asked for, in their words.

## Done when
- [x] Results in under 100 ms
- [ ] Checked on the real database

## Now
Where it stands and the next step.

## Needs you
Keep the old index as a fallback?

1. Remove it (recommended)
2. Keep it for one release

![](files/NEX-14/compare.png)

## Decisions
- 2027-01-01 · SQLite FTS, because it needs no new dependency

## Log
- 2027-01-01 14:03 · ses_… · Index built, 40 ms on the test data ![](files/NEX-14/timing.png)
```

Log authors are a session id, `user` or `nexus`; log times and decision dates are local. Unknown frontmatter keys and
unknown sections are kept as they are. `done_at` is kept when a ticket is done.

Limits are refused with an error naming the limit: title 120 characters, Now 600, a log entry 280, a decision 300, a
question 800, 5 options of 120, 20 checklist items of 200, 4 pictures per call (PNG, JPEG, GIF or WebP by content,
10 MB each), and the goal 8,000. The goal is never shortened or rewritten.

Core is the only program that writes, one write at a time, through a temporary file and a rename. Hand edits are
noticed by file size and mtime, so they appear in the listing and publish `ticket.updated` without a restart. A file
that does not parse is listed with its `error`, its project from a readable `project:` line or else the key in its
name through `index.json` (null only for `GEN` or an unknown key), its title and status from before it broke (else its
id and `todo`), and is never overwritten.

## Archive, order and undo

The user can put a ticket of any status away and restore it; the `ticket` tool's `list` leaves it out, and the
forgotten-update notice skips it. Starting, continuing or answering it, a status change, or its agent's next update
brings it back. Core logs Archived and Restored. An agent at work blocks archiving and deleting.

To do keeps the user's order; new tickets come on top. The last move, order, archive or restore of each ticket can be undone until
something else changes that ticket or Core restarts; Undo also removes its log entry.

## The `ticket` tool

New root sessions of primary agents (including automation runs) freeze the `ticket` control tool in their snapshot
when `[tickets] tool` is true (the default; [config.md](config.md#tickets-settings)); `false` leaves it out of new
sessions. Named sub agents, the Manager, WhatsApp chat sessions and existing sessions never get it. A fork keeps its parent's tool list and
definitions byte for byte for the prompt cache, but a `ticket` call in a fork (including `/btw`) is refused and changes
nothing: report back to the parent instead. It changes only tickets and starts no agent, so it never waits for approval
(a deny rule still refuses it).

The actions are `list` (`status?`, `scope?` `project|global|all`), `get` (`id?`: the brief with the ticket's last 20
log entries, path, sessions and rules), `create` (`title`, `goal`, `done_when?`, `scope?`: a To do ticket that starts
no work), `take` (`id`: link this session, move to In progress and log Started; refused while another current session
of the ticket is busy or this session already has another In progress ticket), `update` (`now?`, `log?`, `decision?`,
`done_when?`, `check?` 1-based item numbers, `images?` paths relative to the session directory or absolute, `plan?`;
at least one field) and `ask` (`kind`, `question`, `options?`, `recommended?`, `images?`: set Needs you, keep In
progress, and tell the agent to end its turn). `id` defaults to the session's ticket; an update or ask without one
asks the agent to take a ticket first. Setting `status: "done"` is refused: the agent asks for a review instead.
Limits, picture checks and the single write are the same as the file's; pictures are validated before any is copied.

## Sessions

Session JSON has `ticket: {id, title}` or `null`. A session works on at most one ticket and a ticket has one current
session (the last id in `sessions`). A handoff moves the link to the new session and logs Handed off. Core also logs
Started when a root user session takes a ticket and Session archived when the current session is archived; a link
naming a chat, Manager or child session is ignored, and start, answer and the forgotten-update notice never act on
it. As the current session's directory changes, `worktree` and `branch` follow a linked Git worktree and clear again
in the project checkout. All of these Core facts are logged by `nexus`.

When a turn of a ticket's current root session completes after an edit, command, sub agent launch or nested code-cell
call since the session's last successful `ticket` `take`, `update` or `ask` (or since the ticket was linked), and the
ticket is In progress with no question pending, no sub agent or background job is running, no user message or queued
input waits and the session is not archived, Core sends one visible `[Nexus notice: update the ticket]` message asking
for `ticket` `update` or `ask`, then ends the turn. The notice never repeats since the last user message (also after a
Core restart) and its own turn is not counted as new finished work for attention or push notifications. Sessions
without a ticket pay no work beyond one lookup.

**Start and Continue.** `POST /api/ticket/{id}/start` starts or continues a ticket in To do, In progress or Done (Done
goes back to In progress and clears `done_at`). A busy current session is refused with `409`. An idle, unarchived
current session receives the request's `text`, or `Continue with <ID>.` when there is none. Otherwise a new session is
created titled with the ticket's title, using the request's `agent`, `model`, `effort` and `run_in`, else the ticket's,
else the defaults. A first start with `run_in: worktree` starts with the worktree switch. A recorded worktree that
still exists is used; when it is gone the session starts in the project's checkout and the brief says so. For a new
session without a `directory`, a global ticket reuses its latest earlier session's project and directory (falling back
to that project's path when the directory is gone); only a global ticket that was never started needs `directory`,
else `400`.

Rune's desktop and web client shows the agent, model and effort of a start that creates a session beside its button, from
`POST /api/draft/context` with the fields the start would send. Only the ticket's fields and the user's picks are sent, so an
untouched default stays Core's to resolve. An idle session that is continued keeps its own, so nothing is offered there.

**Brief.** A new session's first message is the brief (`origin: "ticket"`): the ticket with its last 20 log entries,
path, earlier session ids and the three rules, followed by the request's `text` or answer under its own heading.
When answering an archived ticket, the brief leaves out the Needs you section and puts the question and its options
under `## Answer` before the answer.

**Answer.** `POST /api/ticket/{id}/answer` needs `option` or `text` and a pending question, else `409`; a derived live
question (`kind: session`) is refused with "answer it in its session". A decision or blocked answer reads
`Answer to <ID>: <option>` plus the text; a review sent back reads `Sent back:` plus the text. A busy current session
queues the answer instead of refusing it; an idle one sends it; an archived or missing one starts a new session as
above. The question is cleared, the status moved and the log written only after the prompt was accepted; a new session
whose prompt is refused is removed and the ticket stays as it was.

Log entries by `nexus` read `Started`, `Continued` or `Continued in a new session`. An answer is logged by `user` as
`Answered: …`, shortened to the log entry limit with the full text in the session. Two simultaneous starts create one
session; the second gets `409` or the same busy result.

`ticket.updated` for a linked session is published when the turn is really over (completed, failed or interrupted)
and the session is idle; the periodic tick also publishes a missed session state change.
