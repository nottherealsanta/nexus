# 90. Rune desktop UX overhaul

Slices 1–6 landed in both clients on 2026-12-19 (Core: message fork API, pending-edit race; interface: `message.fork`, `inspector.toggle_panel`, Copy Path for files and folders, `user_text` on `surface.panel`). Follow-ups are listed under [Landed and open](#landed-and-open). Rune desktop and TUI are peers; NSH is frozen and mobile scope is unchanged. This turns the control and readability work in [78](78-interaction-quality.md) into deliverable slices. It is not a theme rewrite.

## Landed and open

Landed (Rune `8aee82c`, TUI `721de25`, interface `13be2a5`). The code-block Copy control activates on Return (`press_on_return`), so keyboard and pointer give the same confirmation:

- **1 Composer:** labeled Send/Steer/Queue/Interrupt; Edit on steers and queued rows, Promote to steer; edit keeps id, mode, images and pastes (Core PATCH keeps pastes; 404/409 once dispatched); dispatched-during-edit keeps the text as an unsent draft; picker cancel returns focus without stealing it. The "Checking speech recognition availability…" composer line is gone (Rune; the TUI never showed it).
- **2/2a Sidebar:** Today/Yesterday/Earlier by local calendar date; Subagents section (direct children, grandchildren indented, `N active`, statuses with Working fallback, parent row); folder links reveal in Files or say why not; Copy Path (`y` in Files) for files and folders.
- **3/3a Conversation:** neutral user band, stronger active tab, reserved hover Close; per-control copy checkmarks that stay visible and never show on failure.
- **4 Timeline:** grouped, counted rail dots; a multi-message dot opens a keyboard list; quiet scrollbar kept; Jump to latest.
- **5 Fork:** `POST /api/session/{id}/fork`; Fork beside Copy and `f`; confirm opens one idle session with the message (text, pastes, images) as an unsent draft.
- **6 Notices/inspector:** dedup with `×N`, sticky actionable notices, Core update wording, badge = unread drawer entries; docked Inspector section in the right sidebar (`inspector.toggle_panel`), remembered, auto-collapsing; Rune tool-row Open in inspector.

Follow-up (2026-12-19): put desktop questions above the normal composer so typed or dictated details answer the
current question, and sort working sessions above finished sessions in the sidebar. Focused question, dictation and
ordering tests passed in both clients; Rune's existing `ask_child_is_visible_in_parent_and_child_on_desktop_and_phone`
headless failure remains. `scripts/nexus check` stopped in Core tests (three failures: two TUI launcher tests and a
background shell session-deletion test); the remaining gate did not run. Paired screenshots and microphone hardware
verification remain open.

Follow-up: removed the separate question-composer hint while keeping the composer and answer behavior unchanged in
both clients. Focused TUI and Rune question tests pass; `scripts/nexus check` again stopped on the three Core
failures listed above. Paired screenshots remain open.

Follow-up: while a question is active, the desktop composer's placeholder says **Add more details here** in both clients.

Follow-up: dismissible modal scrims close their topmost dialog in both clients using the existing cancel/close action;
blocking errors and in-flight confirmations remain protected. Paired screenshots for this follow-up have not been captured.

Open:

- Paired light/dark screenshot review and keyboard journeys were captured per slice by the builders but not reviewed together after integration; the slice-0 focus-loss baseline was not recorded.
- Prototypes still to review with the user: looser paragraph leading, neutral initial tiles (no defaults changed).
- Rune rail dots are not Tab-focusable (keyboard route: `turn.go_to`); Subagents rows' keyboard path and TUI PNG captures for timeline/fork/sidebar were unfinished when the builders stopped.
- Pre-existing failures on `main`, not from this plan: Rune `headless_smoke` (ask_child…, command_shift_f…, composer_picker_hover…, dictation_field…, sidebar_and_timeline_focus_keys…, sidebar_focus_visuals, the_busy_light_composer…, the_speaking_waveform…, the_header_animates…), `schedule_smoke`/`scheduled_smoke`, `slash_completion`; TUI `pending_queue_text_lines_up…`, `a_queued_input_from_the_browser_shows_its_origin`, the two `zmx_*` scenarios.

## Design brief

- Apple Notes for quiet chrome; Linear for navigation and selected states; Claude for readable conversation; Cursor for a tools inspector that gets out of the way.
- Keep the current font size and narrow reading measure. Compare existing paragraph leading against a slightly looser variant before changing the default. Keep model, token and timing statistics visible and legible, not behind a disclosure.
- Use black, white and neutral grays for interaction hierarchy. Reserve color for specific meanings, never as the only cue. Keep workspace initials; compare bare initials with subtle neutral tiles first. Workspace-specific tints are an optional prototype, not a new accent system.
- Keep the ordered context timeline intact. Operational notices, progress and navigation affordances belong in chrome, not synthetic conversation messages.

## Delivery slices

| Slice | Work | Done when |
| --- | --- | --- |
| 0. Baseline | Seed paired TUI/Rune captures: busy session with child agents and queued input, long timeline scrolled back, light-mode user message, and narrow window. Reproduce composer focus loss and record which transitions cause it. | Each subsequent slice has a before/after case and a keyboard journey. |
| 1. Composer control | Make Send, Queue, Steer and Interrupt labeled, state-aware actions; retain shortcuts via the shared manifest. Keep pending inputs visibly distinct; expose **Edit** on pending steers and **Promote to steer** on queued inputs. Preserve draft, selection and focus across background updates; return focus after cancelling a composer-owned popup, but do not steal it from another surface. | Typing survives streaming, activity updates, reconnects and a cancelled picker. Edits preserve the input's mode, identity and attachments. If dispatched during an edit, report that it was sent and retain the edited text as an unsent draft or recoverable copy, never silently resend. Deliberate focus moves still work. |
| 2. Sidebar and live work | Group sessions by Today, Yesterday, Earlier using local calendar dates; preserve a stable order and the active selection. Add a dedicated **Subagents** section below sessions for the selected session, with clickable rows, titles, status text and an active count. Show actual activity in the status area; keep elapsed time secondary. | Opening a child is one action; returning to the parent is obvious. Busy, waiting for approval, waiting on child, disconnected and finished are distinguishable when supported by evidence. Fall back to **Working** when no more specific state is known. |
| 2a. Folder links and paths | Activating a folder link in the conversation opens the left sidebar’s Files view, expands its parent folders, and selects the linked folder. Add **Copy Path** to the sidebar file and folder context menu (right-click in Rune, with a keyboard equivalent in both clients). | Activating a folder link reveals the correct folder without leaving the conversation. **Copy Path** copies the selected item's full path as plain text. If the folder cannot be revealed, explain why without changing the workspace. |
| 3. Conversation and tabs | Strengthen the user-message boundary, especially in light mode, with a neutral surface or border. Improve active-tab contrast and spacing without enlarging the reading column. Show Close on pointer hover, with a keyboard equivalent and no tab-width shift. Retain visible metrics. | User messages and the active tab are unmistakable in both themes; long titles truncate without moving controls. Review leading separately from the rest of the slice. |
| 3a. Copy confirmation | After a successful clipboard write, replace the activated **Copy** label or icon with a checkmark (accessible label: **Copied**), then restore the original control after a short delay. Apply to persistent copy controls in Rune and TUI, including message and code-block actions. | Only the activated control changes; it stays visible for the confirmation, without shifting layout or moving focus. Pointer and keyboard activation give the same feedback. Failed copies never show a checkmark. |
| 4. Timeline navigation | Treat scroll mechanics and landmarks separately. Prototype grouped dots in place of random ticks; coalesce overlapping marks and give each group a count, label and precise jump targets. Hide the native scrollbar only if wheel, trackpad, keyboard, visible position and accessible navigation still work. Add **Jump to latest** when away from the tail; keep the viewport anchored while reading older content. | Long histories, paging, resizing and streaming don't move the reader unexpectedly. Jump resumes tail-follow; navigation is keyboard usable and animation respects reduced motion. If dots don't provide adequate position or navigation, keep a quiet scrollbar. |
| 5. Fork from message | Add **Fork** beside **Copy** and expose it to keyboard users. Confirm source message and destination; open a separate session and put selected editable content in its composer, without starting a run. Define the history boundary and attachment handling before implementing Core/API support. | Cancel makes no copy. Confirm opens exactly one session with the agreed transcript boundary, correct unsent draft and unchanged parent, including after retry. This is not the read-only agent fork. |
| 6. Notices and inspector | Deduplicate operational notices; persistent and actionable when blocked, quiet when informational. Make the Core update notice describe the affected service, action and restart consequence. Add a collapsible right inspector for selected-session developer details, reusing existing file/diff/output surfaces where practical. Keep subagent navigation in the sidebar. | Reconnect doesn't repeat notices or steal focus; actionable notices don't disappear before they can be handled. Inspector opens and closes by pointer and keyboard, remembers its layout state, and collapses before squeezing prose below a useful width. |

## Existing building blocks

- [Core pending input API](../../docs/api.md) already accepts text edits and queue-to-steer promotion. Rune's [pending stack](../../nexus-rune/src/compose.rs#L1765) already advertises keyboard editing on a selected steer but only renders the visible Edit button on queue rows. Start by exposing the existing contract in both clients; verify dispatch races and attachment preservation before proposing an API change.
- Rune already has [subagent details](../../nexus-rune/src/ui.rs), [pane-local child navigation](../../nexus-rune/src/layout.rs), and an [inspector](../../nexus-rune/src/inspector.rs). Improve or adapt those rather than adding parallel views or state. Use the sidebar for fast child navigation and keep usage/details in the existing detail surface. Reconcile Rune's direct-child count with TUI's descendant count; use the same visible scope in both. Start date buckets from last user activity with creation as fallback, so background work alone doesn't move a session across buckets. Check [inspector entry points](../../docs/inspector.md), including Rune's missing tool-row focus action, and align the alert badge with what the drawer actually shows.
- The [TUI Jump to latest pill](../../nexus-tui/src/render.rs#L5903) is the behavior reference; Rune already implements `session.jump_latest`. Group collision buckets in [Rune's rail geometry](../../nexus-rune/src/timeline_rail.rs) without losing member IDs. Activating a multi-message dot should open a keyboard-selectable list of exact destinations, not silently pick one.
- The documented `/btw` and agent fork create read-only workers, not a user-owned session with an unsent draft. Reuse safe prefix-copy primitives if suitable, not their execution or reporting behavior.

## Contracts to settle before implementation

1. **Fork boundary:** Decided: stop the new transcript immediately before the selected user message and load that message into the new composer's unsent draft. Define how attachments are restored and reject cutoffs inside unsettled tool exchanges. Never create malformed model history or silently change the cutoff. A session fork should not imply a Git/worktree snapshot.
2. **Pending steer:** Editing ends once Core has dispatched the input; it cannot retroactively change what the model received. Check this at the server, not just in the UI.
3. **Visual prototypes:** Leading, initial tiles, and replacing the scrollbar are experiments. Review paired states before committing to a default. Equivalent TUI focus/keys are part of the design; any actual client-specific behavior requires approval and a ledger entry.

## Verification and rollout

- Start with **composer focus and pending input editing**, then sidebar/live activity. Ship the visual pass independently of the fork contract. The inspector is last so it doesn't become a workaround for sidebar or status problems.
- For each behavioral slice, use shared mock cases and focused state tests; capture matched light/dark, narrow/wide Rune and TUI frames. Exercise keyboard and Rune accessibility, particularly for tabs, dots and pending input. Use scratch Core state and synthetic sessions.
- Run both client suites and `scripts/nexus check` for implemented slices; add Core tests for new or altered contracts and shared interface validation for commands/theme. Update docs and the ledger as needed, and land paired client pins together. No tests or screenshots are claimed for this plan-only change.
