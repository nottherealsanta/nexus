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
  firing -->|error| failed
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

Command `schedule.open` (`/schedule`, palette), desktop and web only; the phone has no schedule surface. Time labels
everywhere: today `HH:MM`, another day this year `Dec 14 09:00`, another year `2030-01-15 14:30`.

**Shipped now (TUI `5fe7314`, Rune `7e7594c`): a modal**, "Schedule a message". Project (default: the current
project), Agent, Model and Effort are cycling choosers marked `‹ ›` (←/→ when focused, footer `←/→ change`); each
starts as "Default", which sends `null` so Core uses a new session's defaults. They are modal-local and never change
the current session's or the new-session draft's choices. Then the message and Send at: In 1 hour, In 2 hours,
Tomorrow 09:00 or Custom… (`YYYY-MM-DD HH:MM`, or `HH:MM` for its next occurrence), with the resolved local time
(`Tomorrow 09:00 · Dec 14 09:00`). Ctrl+Enter or Schedule posts it; a `400` shows inline and keeps the input. On
success the form hides, the pending list stays with a `Scheduled for <time>` toast, and `n` brings a fresh form back.
The pending list (live from the event) shows time, project, agent/model and the first line: Enter sends one now, `d`
cancels it after asking, Esc closes.

**Decided, not built: the composer replaces the modal** ([plan 83](../plans/83-scheduled-send-composer.md)). The
manifest note for `schedule.open` (interface `0e8c044`) already describes this design, ahead of both clients.

A send that fails at fire time stays in the default list as `failed` with its `error` until dismissed (`DELETE`).
