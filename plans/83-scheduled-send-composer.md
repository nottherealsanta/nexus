# 83 · Scheduled sends from the composer

**State: built (phases 1 and 2 landed 2026-12-13; TUI `eb242d4`, Rune `d3d73e0`); live check against a scratch Core
passed; the Cancel-dialog wording question remains.** Core and a modal UI have landed
([docs/scheduled-sends.md](../docs/scheduled-sends.md)); this plan replaces the modal with a composer schedule mode.

## What landed (2026-12-13)

- [x] Core: `nexus-core/nexus/scheduled_sends/` (own `scheduled_sends.db`, 5 s sweep, atomic claim, late flag,
  interrupted sweep each tick), routes `POST/GET /api/scheduled-sends`, `DELETE …/{id}`, `POST …/{id}/send-now`,
  global event `scheduled_send.updated`. Prime merge `bf9b9d6`. Tests `nexus-core/tests/test_scheduled_sends.py`.
- [x] Modal `/schedule` in the TUI (`5fe7314`, `src/app/schedule.rs`, `tests/schedule.rs`) and Rune (`7e7594c`,
  `src/schedule.rs`, `tests/schedule_smoke.rs`); Prime pins bumped in `6afc0cc`.
- [x] Live end-to-end check on a scratch Core with a mock model: fire on time, cancel then 409, send-now, late fire
  after a stopped Core. `scripts/nexus check` stopped at the pre-existing
  `test_background_bash_notice_output_api_and_session_delete` failure (reproduces at `1d27ef32`), so its later stages
  did not run; the client suites were run separately (TUI all pass; Rune's six `headless_smoke` failures reproduce
  on its `main`).

## Decided design (user, 2026-12-13)

1. **Entry:** `/schedule`, the palette, or a clock button next to Send (TUI: a clickable `◷` beside the send hint;
   Rune: an icon button left of Send, tooltip "Schedule"). Only the new-session composer has schedule mode; from an
   existing session it opens the new-session composer for the current project first.
2. **Strip above the composer:** `Schedule` · Project `‹ ›` (default: the current project; strip-local) · Send at:
   In 1 hour, In 2 hours, Tomorrow 09:00, When <provider> usage resets, Custom… · resolved time · `×`.
   **Alt+Up** focuses the strip (Shift+Tab is already `agent.cycle` in both clients; the user chose Alt+Up when a
   builder asked). In the strip, Tab/Shift+Tab move between fields, ←/→ change the focused field, Enter or Esc return
   to the composer; the hint reads `←/→ change · esc back`. Esc in the composer, or `×`, leaves schedule mode and keeps
   the text.
3. **Composer:** agent, model and effort are the composer's own draft chips. Send reads `Schedule` (TUI hint
   `enter schedule`); Enter posts `{project, agent, model, effort, text, deliver_at}`. Success clears the composer,
   leaves schedule mode and toasts `Scheduled for <time>`; a `400` shows in the strip and keeps the text. Drafts with
   images or pastes are refused: "Scheduled messages are text only".
4. **When usage resets:** worked out in the client from the provider usage Core already reports
   (`nexus-core/nexus/provider_usage.py`, windows with `used_percent` and `resets_at`) for the selected model's
   provider: the latest `resets_at` among windows at ≥ 100 %, else the soonest future `resets_at`; deliver 60 s after
   it. Fixed when scheduled (Core does not wait on usage). Hidden when there is no model or no future reset.
5. **Sidebar:** a `Scheduled` group (with count) at the top of the session list when the current project has pending
   sends. Dimmed rows: clock glyph, time, first line. A row's menu has Send now and Cancel (Cancel asks first). Loaded
   on project open and kept live from `scheduled_send.updated`.
6. **Remove the modal**; keep its helpers (time maths, presets, API calls, event upsert).
7. Desktop and web only; the phone stays excluded.

The interface already carries this design: `schedule.open`'s note at interface `0e8c044` (pushed; Prime still pins
`c635aeb`). Bump the Prime pin with the client pins when this lands.

## Phase 1 landed (2026-12-13)

- Core failure handling `b75cd13c`, `project_name` `79e4139a` (merge `4b705bae`); push failures `39995e39`,
  `2b343a14` (merge `b6ecfb3b`). Interface `23de581`, TUI `77778da`, Rune `fa982ae`; pins bumped in `37ab8f34`.
- Both clients: rail Automations/Scheduled above Usage, Scheduled messages view, failure notifications, Alt+Up off
  `turn.prev`, `/schedule` resolves Default to a concrete model. Rune also notifies `Failed: <error>` on session errors.
- Worktrees for phase 2: TUI `/Users/santa/repos/nexus-tui-schedcomp`, Rune `/Users/santa/repos/nexus-rune-schedcomp`
  (both at their pushed `main` heads, branch `schedule-composer`).

## Scheduled view and API contract (user, 2026-12-13)

- Interface `23de581`: `scheduled.open` (`/scheduled`, "Scheduled messages"), rail placement for Automations,
  Scheduled and Usage, `turn.prev` without `alt+up`, schedule needs a model.
- Project rail bottom, top to bottom: Automations, Scheduled, Usage, Add project, Settings. Automations opens the
  existing dialog. Scheduled is a dialog like Automations: pending and failed sends of all projects. Pending: Send
  now, Cancel (asks). Failed: Copy text, Dismiss; shows the reason. The sidebar Scheduled group (project's pending)
  stays.
- `GET /api/scheduled-sends` (default) returns pending plus failed-and-not-dismissed records, any age; records carry
  `dismissed` (bool). `?all=1` unchanged. `DELETE /api/scheduled-sends/{id}`: pending → cancelled, failed → dismissed,
  else 409. `POST` without a model → 400 `choose a model first`. Each change publishes `scheduled_send.updated`.
- Fire: project, agent and model are checked before a session is created; a prompt refused after creation deletes
  that session. Either way the record becomes `failed` with a readable `error`. Clients notify "Scheduled message not
  sent" with `<project>: <error>` on a `scheduled_send.updated` whose state is `failed`; Core push does the same.

## Steps

- [x] TUI and Rune composer schedule mode, strip and clock button (TUI `ecae870`, Rune `dd22785`)
- [x] Usage-reset option in both clients
- [x] Sidebar Scheduled group with row menu in both clients (TUI `7efeff5`, Rune `937d5e3`; mouse only)
- [x] Remove the modal and its tests; update `docs/scheduled-sends.md` § Clients
- [x] Interface: drop `alt+up` from `turn.prev`'s `key_aliases`; clients drop the alias
- [x] Core: fire-time failure never silent (no half-made session, kept until dismissed, notifications, push)
- [x] Scheduled messages view and rail buttons in both clients
- [x] Bump TUI and Rune pins after phase 2 (interface already at `6e8adba`, which includes `23de581`)
- [x] Live check of the integrated build against a scratch Core (2026-12-13, scripted Core, TUI eb242d4): 400 without
  model, on-time fire with `origin: scheduled`, deleted project → failed with no session, dismiss then 409, send now,
  screenshots of rail, Scheduled view, sidebar group and schedule mode. All pass.
- [ ] Open: sidebar Cancel confirm differs (TUI shows the message and time with Keep first; Rune uses its plain
  confirm). Ask the user whether to align.

## Resolved questions (user, 2026-12-13)

- **Alt+Up:** remove the `alt+up` alias from `turn.prev` in both clients (interface `key_aliases`); previous turn stays
  `[` (TUI) / `Cmd+[` (Rune). Alt+Up only moves from the composer to the schedule strip.
- **Fire-time failure:** it never disappears silently, and the user always gets a notification.
  - Provider or other error after the turn starts: already the ordinary session error (session exists, error mark).
  - Refused before the turn starts (e.g. no model): **no session is created** (Core validates before creating, or
    removes the empty session). The record stays `failed` with its text and reason; global notification.
  - Agent or model no longer valid at fire time: no session; notification; record kept as failed.
  - Project deleted: no session; global notification "Scheduled message for <project> could not be sent: project no
    longer exists"; record kept as failed with its text, which can be copied or dismissed.
  - Scheduling without a model must be impossible: the composer and `POST /api/scheduled-sends` require a model.
- **Failed and pending sends get their own view**, like Automations: a button in the sidebar footer above the usage
  button for Automations (missing today) and one for Scheduled.
- **Session-error notifications:** a session that fails while the user is not viewing it notifies "failed" with the
  error in both clients and phone push (Rune and push currently send a generic "Finished").
