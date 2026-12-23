# 20 — Stop user-triggered context compaction

**Done 2026-12-23.** After 00, before 09. Applies only when the user explicitly
starts context compaction. Automatic compaction and background diagnostic cleanup stay unchanged.

## Interaction

**What it applies to (2026-12-23):** the user's `/compact` (`session.handoff`, `reason = "user"`), which writes a
summary and continues in a new session. Stopping it means no continuation session is created and the original session
is untouched. Lands in Rune desktop and the TUI, since both already run `/compact`.

1. While manual compaction is running, show **Stop** on its entry in the context timeline. Pressing `Esc`
   in that session does the same thing. Neither action should also interrupt an unrelated turn or clear a draft.
2. Cancel the actual work, not just the progress indicator. While cancellation is pending, prevent repeat
   requests. Once Core confirms it stopped, leave the entry in place, mark it **Stopped**, and change the
   same button to **Remove**.
3. **Remove** dismisses only that stopped compaction entry from the context timeline. It does not retry
   compaction, delete conversation content or remove other entries. The dismissal survives reopening the session.

## Acceptance checks

- [x] Exercise `Esc` and **Stop** separately in Rune desktop and TUI. Capture paired running and stopped states.
- [x] Verify the original context remains intact after stopping and after removal. A late result must not
  replace it with a summary. If completion won the race, show the completed state, not **Stopped** or **Remove**.
- [x] Switch sessions, reconnect, and start another manual compaction. Stale actions must not affect another run.
- [x] Automatic compaction never gets these controls or the new `Esc` behavior. Test both triggers with a fake
  provider and cover the stopped-to-removed transition in the timeline tests.

Both clients were run against a real Core with a waiting fake provider for **Stop**, `Esc` and **Remove**; the race,
stale-id and automatic cases are covered by tests. Paired stills: `reports/25-wave1/20-compaction/`. The phone shows
the running and stopped rows without buttons (mobile scope unchanged).
