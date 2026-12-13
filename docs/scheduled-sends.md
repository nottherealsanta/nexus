# Scheduled sends

A scheduled send is one user message saved for later. At the chosen time Core starts a **new** agent session with the
requested project, agent, model, effort and optional worktree, then sends the text as that session's first prompt. It is
not an [automation](automations.md): there is no condition, no run limits and no repeated schedule, and it still fires
when automations are disabled.

```mermaid
flowchart LR
  create[POST /api/scheduled-sends] --> pending
  pending -->|deliver_at reached or send-now| firing
  pending -->|DELETE| cancelled
  firing -->|session + first prompt| sent
  firing -->|error before a session exists, or prompt refused: session removed| failed
  failed -->|DELETE| dismissed[failed, dismissed]
  firing -->|Core died, older than 2 min on start| failed
```

## Record

The API returns one object, keyed `scheduled_send` where a single record is returned:

```json
{
  "id": "ss_…",
  "project": "prj_…",
  "project_name": "nexus",
  "directory": null,
  "agent": "build",
  "model": "claude/…",
  "effort": "high",
  "worktree": false,
  "text": "the message to send",
  "deliver_at": "2026-12-13T18:00:00Z",
  "created_at": "2026-12-13T17:00:00Z",
  "state": "pending",
  "session_id": null,
  "sent_at": null,
  "late": false,
  "error": null,
  "dismissed": false
}
```

`project_name` is the project's display name stored at create time (`null` for records made before it existed; it is
not refreshed). `deliver_at`, `created_at` and `sent_at` are RFC3339 UTC strings. `state` is `pending`, `sent`, `cancelled` or
`failed`. The internal `firing` state is never returned. `late` is true when the send went out more than 60 seconds
after `deliver_at` (Core was stopped or asleep; it fires on the next sweep).

## Routes

| Route | Body | Returns |
| --- | --- | --- |
| `POST /api/scheduled-sends` | `{project? or directory?, agent?, model?, effort?, worktree?, text, deliver_at}` | `201 {scheduled_send}`; `model` is required; `deliver_at` accepts any RFC3339 offset and is stored as UTC |
| `GET /api/scheduled-sends` | — | `{scheduled_sends: [...]}`: pending sends plus failed ones not yet dismissed (of any age), earliest `deliver_at` first; `?all=1` also adds finished ones from the last 7 days, dismissed included |
| `DELETE /api/scheduled-sends/{id}` | — | `{scheduled_send}`: a pending send is cancelled, a failed one not yet dismissed gets `dismissed: true`; `404` unknown, `409` otherwise (sent, cancelled, already dismissed) |
| `POST /api/scheduled-sends/{id}/send-now` | — | `{scheduled_send}` after firing now; `404` unknown, `409` not pending |

`project` and `directory` resolve like `POST /api/session`: an explicit project id, or a directory opened as a project.
`400` covers empty text, an unparseable `deliver_at`, a missing timezone, a delivery more than 60 seconds in the past,
an unknown project, an unknown or disallowed agent, a model whose provider is not known, and a missing, null or empty
`model` (`choose a model first`). A failure at fire time is recorded as `state: "failed"` with `error` (see Firing).

## Firing

The service sweeps every 5 seconds (`nexus/scheduled_sends/service.py`). A due record is claimed atomically by moving
`pending` to the internal `firing` state in the database transaction, so tick and send-now, or two processes after a
restart, cannot fire the same record twice. Core then creates the session and starts its first turn with the saved
text. The prompt text is unchanged: no "late" label is added to the model's context. The session's first message has
`origin: "scheduled"` (clients label it `via Scheduled`), and the session has `launched_by: "scheduled"`.

Before any session exists, Core checks the project, agent and model with the runtime's own session validation
(`_plan_session`, nothing stored). A missing project fails the record with `project no longer exists`; an agent or model
that is no longer valid fails it with a message naming it. No session is created. If the session is created but the
first prompt is refused synchronously, the session is deleted through the normal delete path (`session.deleted`) and
the record fails with the refusal text. Any other raise becomes `failed` with `Type: message`. A provider error after
the turn has started leaves the record `sent`; the session shows the normal `session.error`.

A failed record stays in the default list, whatever its age, until dismissed (`dismissed: true` in the record, set by
`DELETE`). The `interrupted` record below is failed and shows the same way. A record claimed just before
Core died stays `firing`; each sweep, including the first after a restart, fails one older than 2 minutes as
`error: "interrupted"` and never re-fires it (a session may already exist). A firing this process is still running is
never swept, however long it takes.

State lives in `<home>/scheduled_sends.db`, in its own SQLite file with WAL, created on first open.

## Event

`scheduled_send.updated` is global (no `session_id`) and carries `{scheduled_send: {...}}` on create, cancel, sent and
failed. See [stream-events.md](stream-events.md#scheduled-sends-global-not-in-a-session).

## Clients

Desktop and web only; the phone has no schedule surface (decisions of 2026-12-13 in
[plans/decisions.md](../plans/decisions.md)). Time
labels everywhere: today `HH:MM`, another day this year `Dec 14 09:00`, another year `2030-01-15 14:30`.

**Scheduling: the new-session composer's schedule mode** (`schedule.open`: `/schedule`, the palette, or the clock
button next to Send; from an existing session it opens the new-session composer first). A strip above the composer
holds `Schedule` · Project `‹ ›` (default: the current project; strip-local) · Send at: In 1 hour, In 2 hours,
Tomorrow 09:00, When <provider> usage resets, Custom… (`YYYY-MM-DD HH:MM`, or `HH:MM` for its next occurrence) · the
resolved local time · `×`. Alt+Up moves from the composer to the strip; there Tab/Shift+Tab move between fields, ←/→
change one, Enter or Esc go back (hint `←/→ change · esc back`). Esc in the composer or `×` leaves schedule mode and
keeps the text. Agent, model and effort are the composer's own chips; a model is required (`Choose a model first`).
The Send button reads `Schedule` (TUI hint `enter schedule`); Enter posts, success clears the composer with a
`Scheduled for <time>` toast, a `400` shows in the strip and keeps the text. Images and pastes are refused
(`Scheduled messages are text only`).

**When <provider> usage resets** is worked out in the client from `GET /api/usage` for the selected model's provider:
the latest `resets_at` among windows at 100 % or more, else the soonest future `resets_at`, plus 60 s. It is fixed when
scheduled and hidden when there is no model or no future reset.

**Scheduled messages view** (`scheduled.open`: `/scheduled`, the palette, or the clock button in the project rail
between Automations and Usage): every project's pending and failed sends in time order, with time, project
(`project_name`), agent/model and the first line; failed rows show their `error`. Pending: Send now, Cancel (after
asking). Failed: Copy text, Dismiss. Live from the event.

**Sidebar group:** `Scheduled (N)` at the top of the session list when the current project has pending sends, at most
five dimmed rows (clock, time, first line). Mouse only (keyboard navigation skips them): a click opens the Scheduled
messages view, right-click offers Send now and Cancel (after asking). Accepted client differences (user, 2026-12-13):
the TUI's Cancel confirm shows the message and time with Keep first, Rune uses its plain confirm; the TUI hides rows
when the sidebar is very short, Rune's rows scroll with the session list.

**Failure notice:** a `scheduled_send.updated` whose record is `failed` and not dismissed raises "Scheduled message not
sent" with `<project_name>: <error>` once per record, in both clients and as a phone push. A session whose turn fails
notifies "failed" with the error rather than "Finished" (TUI `Nexus: <title> failed`, Rune `Failed: <error>`, push
`Failed: <error>`).

**Code:** Core `nexus-core/nexus/scheduled_sends/` (tests `nexus-core/tests/test_scheduled_sends.py`), push
`nexus-core/nexus/push.py`; TUI `src/app/schedule.rs` (composer mode), `src/app/scheduled.rs` (view),
`src/app/scheduled_sidebar.rs`; Rune `src/schedule.rs`, `src/scheduled.rs` (view and sidebar group).
