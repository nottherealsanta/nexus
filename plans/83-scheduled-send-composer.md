# 83 · Scheduled sends from the composer

**State: paused by the user on 2026-12-13, before any feature code was written.** Core and a modal UI have landed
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

## Paused work

- Rune: branch `schedule-composer` at `573a9e6` in `/Users/santa/repos/nexus-rune-schedcomp`; only the
  nexus-interface rev bump in `Cargo.toml` (`Cargo.lock` not updated).
- TUI: branch `schedule-composer` in `/Users/santa/nexus-tui-schedule-composer`; no changes.

## Steps

- [ ] TUI and Rune composer schedule mode, strip and clock button (parity, same change)
- [ ] Usage-reset option in both clients
- [ ] Sidebar Scheduled group with row menu in both clients
- [ ] Remove the modal and its tests; update `docs/scheduled-sends.md` § Clients
- [ ] Bump interface, TUI and Rune pins in one Prime commit; live check against a scratch Core

## Open questions

- Alt+Up is also `turn.prev`; whether that fires in the composer was not checked.
- A send that fails at fire time is silent (it leaves the default list). Notify, or list failed sends? Not decided.
