# 102. Tickets: a board for work that outlives a session

2027-01-01 · Approved by the user ("Go"). Steps 1–5 are approved to build; step 6 waits for the trial.

**The ticket is the lasting memory of a task; sessions are temporary workers attached to it.** Any agent can pick up the
work from the ticket alone. A board shows tickets in To do, In progress and Done, per project and across all projects.
What needs the user is pinned to the top of In progress.

Tickets are for work that spans sessions or needs the user's decision. An ordinary chat or a small fix gets none. A plan
file keeps the detailed design and is linked from its ticket; the ticket holds status and questions.

## Decisions (user, 2027-01-01)

1. Files live in `~/.nexus/tickets/` (`$NEXUS10_HOME`), not in the repository: each worktree would hold its own diverging copy.
2. Only the user moves a ticket to Done. The agent asks for a review; the user accepts it or sends it back.
3. Answering a ticket resumes the work without another click, in a new session when the old one is archived.
4. Desktop, web and **phone**: the board is a fourth phone tab. (Changed the same day; first the phone was to wait and get only a
   "Needs you" list.)
5. Use it on real Nexus work for a week before automatic starts or voice.
6. The word is **ticket**, one word for the user, the files and the tool, unless the user picks another. Models already know it as
   a lasting work item with a status, comments and an owner. "Task" is taken by sub agent work and task tools; "issue" means
   GitHub and Linear. The place is called **Board**. The tool's description says these are Nexus's own tickets.

## The file

`tickets/<ID>.md`, flat. The id is `<KEY>-<n>`: `KEY` comes from the project's name (first three letters, upper case; a
digit is added when another project has it), `GEN` for tickets of no project. `tickets/index.json` keeps each project's
key and next number, so a deleted id is not reused; a missing index is rebuilt from the files. Pictures are copied to
`tickets/files/<ID>/`.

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
---
## Goal
What the user asked for, in their words.

## Done when
- [x] Results in under 100 ms
- [ ] Checked on the real database

## Now
Where it stands and the next step. Rewritten, never appended to.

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

- Log authors are a session id, `user` or `nexus`. Times in the log are local.
- Limits, enforced with an error that states the limit: title 120 characters, Now 600, a log entry 280, a decision 300,
  a question 800, 5 options of 120, 20 checklist items of 200, 4 pictures per call (PNG, JPEG, GIF, WebP; 10 MB each).
  The goal may be 8,000. The user's goal is never shortened or rewritten by an agent.
- Core is the only program that writes, one write at a time, through a temporary file and a rename. A hand edit is noticed by size and
  mtime. Unknown frontmatter keys and sections are kept as they are. A file that does not parse is listed with its error
  and never overwritten.

## The `ticket` tool

Declared up front for new sessions of primary agents, never for sub agents, `fork`s or the Manager; existing sessions
keep their frozen tools. Short definition: it is paid for in every session. No approval: it changes only tickets and
starts no agent. `id` defaults to the session's ticket.

| Action | Fields | Effect |
| --- | --- | --- |
| `list` | `status?`, `scope?` (project, global, all) | One line per ticket |
| `get` | `id?` | The brief (below) |
| `create` | `title`, `goal`, `done_when?`, `scope?` | A To do ticket; does not start work |
| `take` | `id` | Links this session, moves the ticket to In progress; refused while another session of it is busy |
| `update` | `now?`, `log?`, `decision?`, `done_when?`, `check?` (item numbers), `images?` (paths), `plan?` | At least one field |
| `ask` | `kind`, `question`, `options?`, `recommended?`, `images?` | Sets Needs you; the result tells the agent to end its turn |

Setting `done` is refused with "ask for a review instead".

A fork keeps the definition, because its request must repeat its parent's prefix for the prompt cache; calling it there is refused.
`[tickets] tool = false` leaves the tool out of new sessions.

## Sessions

- **Link.** A session works on at most one ticket, a ticket has one current session. Session JSON has
  `ticket: {id, title}` or `null`. A handoff moves the link to the new session.
- **Facts come from Core, not the agent:** it logs started, continued, handed off, answered, accepted and archived, and
  keeps `worktree` and `branch` up to date as the session's directory changes.
- **Start / Continue.** Busy current session: refused (`409`). Idle and not archived: the message goes to it. Otherwise a
  new session starts in the recorded worktree, or in the project's checkout when the worktree is gone, which the brief
  says. A first start uses the ticket's `agent`, `model`, `effort` and `run_in`. A global ticket needs a
  `directory` in the request.
- **The brief** is the first user message of a new session (`origin: "ticket"`), visible in the timeline: the ticket with its
  last 20 log entries, the user's answer, the file's path, the earlier session ids, and three rules: keep Now and the log short and
  current, ask through the ticket and end the turn, ask for a review when done.
- **Answer.** Clears Needs you, logs the answer, then does what Continue does with the answer as the message. While the session is
  still finishing the turn in which it asked, the answer is queued instead of refused. Nothing is cleared or logged when the
  message is refused.
- **Live questions.** While the current session waits on `ask` or an approval, the ticket shows `needs_you` with kind `session`;
  this is derived and never written to the file.
- **Forgotten update.** When a turn of a ticket's session completes after changing something (an edit, a command, a sub
  agent) without a `ticket` write, Core sends one short notice asking for it. Once per user turn; not after an
  interrupt or failure, nor while its sub agents or jobs are still running.

## HTTP

| Route | Body | Result |
| --- | --- | --- |
| `GET /api/ticket?project=<id>\|global` | — | `{tickets: [summary]}`; every ticket without `project` |
| `POST /api/ticket` | `{title, goal?, project?, done_when?, agent?, model?, effort?, run_in?}` | `201`, detail |
| `GET /api/ticket/{id}` | — | detail |
| `PATCH /api/ticket/{id}` | any of `title, goal, now, done_when: [{text, done}], status, project, agent, model, effort, run_in, archived: true\|false, before\|after: "<id>"`; `revision?` | detail; `409` when `revision` is stale |
| `POST /api/ticket/{id}/undo` | `{revision}` | detail; takes back the last `PATCH` while nothing else changed the ticket, else `409` |
| `DELETE /api/ticket/{id}` | — | `{deleted}`; sessions and worktrees stay; `409` while its session is busy |
| `POST /api/ticket/{id}/comment` | `{text}` | detail; the log gets a `user` entry |
| `POST /api/ticket/{id}/start` | `{agent?, model?, effort?, run_in?, directory?, text?}` | `{ticket, session, created}` |
| `POST /api/ticket/{id}/answer` | `{option?, text?}` (option from 1) | `{ticket, session, created}` |
| `GET /api/ticket/{id}/file/{name}` | — | the picture |

Accepting a review is `PATCH {status: "done"}`; sending it back is an `answer` with text. Event (no session): `ticket.updated {ids}`
after any change, including a hand edit, a deletion and a change of the current session's state.

```json
{"id": "NEX-14", "title": "Faster session search", "project_id": "prj_…", "project_name": "nexus", "status": "in_progress",
 "needs_you": {"kind": "decision", "question": "Keep the old index as a fallback?", "options": ["Remove it", "Keep it for one release"],
               "recommended": 1, "images": ["compare.png"], "asked": 1798792380.0},
 "now": "…", "checks": {"done": 1, "total": 2},
 "session": {"id": "ses_…", "title": "…", "busy": false, "archived": false},
 "worktree": "/…", "branch": "session-search", "plan": null, "agent": null, "model": null, "effort": null, "run_in": "checkout",
 "created": 1798790000.0, "updated": 1798792380.0, "done_at": null, "about": "…", "archived": null, "position": null, "revision": "…", "error": null}
```

Detail is the summary plus `goal`, `done_when: [{text, done}]`, `decisions: [{date, text}]`,
`log: [{time, by, text, images}]` (oldest first), `sessions: [{id, title, busy, archived, created}]`, `path` and `other`
(unknown sections as Markdown). `revision` changes with the file.

Order within a column: In progress has Needs you first (longest waiting on top), then busy, then latest update; To do is newest
first, then the order the user gave it (`position`); Done is latest first.

## The board (Rune, desktop and web)

- A tab, opened by a **Board** entry in the rail and the command `board.open`, always first in every project and General until it
  is closed (user, 2027-01-02; before, it replaced the sidebar and tabs). It shows all projects; a switch at the top narrows it to
  this project; all projects shows the project's name on each card.
- Card (the same for every state; see Look): title, id, the question when it needs the user, checklist progress, whether its agent or any subagent is running, its
  running shells and open browser tabs (user, 2027-01-02), and how long it has waited or since its last update. Begun tickets show Now, the others what they are for.
- Opening a card shows the ticket in a modal over the board (user, 2027-01-02; before, a panel at the right that squeezed the
  columns). Redesigned on 2027-01-02 (user): under the title its state, which opens the ticket's menu. Left: the question with numbered options and its answer box, Now, Goal, and the log
  as **What happened** with pictures. Right: Done when, which the user can tick, Details (sessions, worktree, branch, plan) and Decisions. One text box, used for a comment or a message, with
  **Start**, **Continue** or **Open session**. A review has **Accept** and **Send back**; once an option is picked, **Send answer**.
  Beside Start, and beside a Continue that needs a new session, are the agent, model and reasoning effort it will use; each opens
  the composer's list (user, 2027-01-02).
- **New ticket** asks for a title, a goal, the project and "Work in a new worktree" (off), with **Create** and **Create and start**. Mic dictates live into the goal (user, 2027-01-02). Without a title, the goal's first
  sentence is used, cut at a word within 80 characters. With a project it also has the agent, model and effort, kept on the ticket when picked.
- Done holds the last 24 hours; older ones are under **Archived**, a closed row with a count below it (user, 2027-01-02).
  The user can also put any ticket there (`archived` in the file) and restore it. Its status stays, and it opens and continues as before.
- The user moves, orders, archives and deletes tickets by dragging or from the card's menu (user, 2027-01-02). Moves, orders and archiving
  can be undone; Delete asks first. Archive and Delete wait until the agent stops. Moving a ticket to In progress does not start an agent: the
  message offers **Start agent**. Moving a review to Done accepts it.

### Look

Settled with the user on 2027-01-02 in a mock-up; before, weight followed urgency (filled, outlined and plain).

- **Every ticket is the same card**, to do, in progress or done: same height, fill and brightness, with enough in it to recognise the work.
- Three columns: **To do** | **In progress** | **Done**. In progress has what needs the user on top, then working, then paused.
- Colour, marks, corners and type follow [DESIGN.md](../DESIGN.md).
- An empty board says in one sentence what a ticket is for and offers **New ticket**.

### Phone

A fourth tab: Sessions, **Board**, Manager, Settings, with a mark when a ticket needs the user, as Sessions has. It follows
`nexus-rune/docs/phone-design.md`.

- One list with sections, not columns: In progress (needs you on top), To do, Done (the last day), **Archived** (closed). The title is the project
  switcher, as in Sessions, with All projects.
- A ticket opens as a full page with the same content and order as the panel, with Back and the left-edge swipe. The answer box sits
  at the bottom like the composer; options are full-width rows under the question, so that none is hidden. Pictures open full screen.
- The user can answer, accept, send back, start, continue, comment, open the session, and write a new ticket (a button above the tab bar).
  Moving, archiving and deleting are in the card's and the page's menu; the phone has no dragging.
- Worktree and file paths are text only.

## Steps

- [x] 1. Core: files, service, HTTP, event, docs, Rust server tests (the Python Core has no ticket routes, so no parity scenario).
- [x] 2. Core: `ticket` tool, session link, start, answer, brief, forgotten-update notice.
- [x] 3. Rune: the board, ticket panel, New ticket.
- [x] 4. Rune: the Look section on desktop, and the phone tab.
- [x] 5. A real run on a scratch Core: start, ask, answer after the session is archived, review, accept (2027-01-01, Rune web on
  desktop and at phone size, with the mock model). It found seven defects, all fixed.

  Not verified: how well real models keep a ticket short and current; whether a real agent enters the new worktree when
  asked; a real iPhone; the native macOS window.
- [x] 5b. The redesign of 2027-01-02: one card, three columns, dragging, order, archive, undo, and the new ticket window.
- [ ] 6. After a week of use (≥ 2027-01-08): keep or stop. Keep it if waiting items are answered sooner and new agents continue
  without explanation. Then: automatic starts and the Manager.
