# 19 — Rune UX: leave a task and come back without losing your place

**Required for 0.25 · 2026-12-23 · not started.** After 00, record baseline journeys on web, macOS and phone alongside [18](18-rune-visual-polish.md). Complete before 09. Step 18 covers what the screens look like. This plan covers what happens between them: what the user expects, what Rune does, and how to recover when something changes.

## What the research changed

**First priority: keep an unsent draft out of another session's answer field.** A controlled desktop run reproduced text crossing session boundaries. The reader returned to the right place; the text did not. A new “Return to A” button would not address that. Next, investigate phone approval detail and failed denial notes: both have source evidence but still need interaction tests.

This is preliminary research on Rune `f6bd6c6`, not completion of the post-00 baseline. Evidence below distinguishes code inspection, scripted interaction and user feedback. No participants were observed and no live approvals were issued. The [stills in 18](18-rune-visual-polish.md#how-to-see-the-baseline) establish layout only.

### Constraints from actual use

- The user asked for [instant slash and file suggestions](../24-release/03-resource-popovers.md#user-request-2026-12-20) and [a turn mark for every delivered turn, including queued, steered and Manager turns](../24-release/02-timeline-rail.md). Preserve those behaviors through the visual work. Don't animate suggestions to match the Manager wave or remove turns to simplify a crowded timeline.
- [Phone scope](../05-mobile-and-design.md#mobile-scope) deliberately allows one-tap **Allow once** in Sessions and compact cards in a conversation. Child Back goes to parent; root Back goes to Sessions. Return inserts a newline. Don't replace these decisions with desktop conventions. A new detail surface or changed grant policy needs a user decision.
- [90](../90-rune-ux-overhaul.md) already delivered queue editing, recovery of dispatched edits, Jump to latest and other interaction work. [78](../78-interaction-quality.md) studied TUI frames, not people using Rune. Neither establishes how often Rune users get lost.

## Reproduced: an unanswered question can pick up another session's draft

**Desktop headless Rune, 1200×800, synthetic HTTP server, same project, two root sessions.** Start with the shape of `waiting_body` in [headless_smoke.rs](../../nexus-rune/tests/headless_smoke.rs) 817–832. Give A 16 turns with six paragraphs per reply and B a single unanswered free-text question `q2` (“Why?”). No attachments, live generation, question resolution or network failures in the measured runs. Earlier trials with fixture connection resets were excluded.

| Time | Action and observation in the sidebar run |
| --- | --- |
| 1.4–3.1 s | Scroll up 1,200 px in A, focus the composer and type `A-PROBE-DRAFT-7Q4M`. A's input contains the marker. |
| 3.4–5.0 s | Tap B (`s2`). “Why?” appears with an empty answer field. Type nothing. |
| 5.4–7.2 s | Tap A (`s1`). Its input is now **empty**. The same turn `user-text:u13` is still at y=476 px. |
| 7.4–9.1 s | Tap B again. **A's marker now appears beneath “Why?” beside Answer.** No prompt or question POST was recorded. This shows misplaced text, not automatic transmission. |

**Controls:** entering B through `banner-waits` instead of the sidebar also left A empty on return. Repeating the sidebar trip with no pending question in B preserved the marker in A. All three round trips preserved the measured turn position. This narrows the issue to question handling in this fixture, not general navigation or all waits. It doesn't establish what happens with an approval, an answered question, a child session or a real phone.

**Likely mechanism to verify:** [select_session](../../nexus-rune/src/app.rs) 1383–1388 restores A's draft, while [question synchronization](../../nexus-rune/src/ask.rs) 492–526 can collect the current composer for the previous question and then restore a parked composer. Inspect the ordering and owner IDs at that boundary. A normal draft belongs to a session; an answer belongs to its question. Preserve both without transferring text, pastes or images between owners.

**Acceptance:** add the above A → B → A → B journey as a regression case before changing the client. Assert the field contents at every step, not just focus or final destination. Repeat with a distinct partial answer in B, then with B resolved elsewhere. A's marker must only appear in A, B's answer must never appear in A, and switching alone must not submit either. Include the no-question control and repeat on actual clients after 00.

## 1. What exactly am I approving?

**Confirmed in source and a formatter test.** The phone list truncates `compact_approval`; the opened conversation wraps the **same value**. The helper prefers a supplied reason. Otherwise, for a multiline shell command it keeps only the first nonempty line and an ellipsis. The test expects `ls` followed by `pwd` on the next line to appear as `ls …`. A patch can be represented by just its first file. Opening can reveal text clipped by screen width, but it cannot recover information the formatter discarded.

See [phone formatting and tests](../../nexus-rune/src/phone.rs) lines 214–237 and 913–919, [list and card](../../nexus-rune/src/phone_ui.rs) 291–298 and 869–900. The [desktop card](../../nexus-rune/src/ui.rs) 3494–3499 uses the command string directly but clips generic non-command arguments at 1,500 characters; automations have their own presentation.

**Test before changing emphasis in 18:** use two inert, nonexecuting fixtures with the same title, reason and first line but different second lines. Also compare a long single line and a two-file patch. Ask “Which action will happen, where, and how long does permission last?” Have the reviewer point to the evidence in Sessions and after opening. Check the actual payload before attributing missing information to rendering. Never grade this by speed to Allow.

**Decision rule:** if the relevant difference is available to Rune but absent from both views, first compare showing it in the existing approval card against today's summary. Keep summary and actual arguments distinguishable. If Core hasn't supplied the information, don't invent it. Review the compact-card limit with the user before expanding scope. A brighter Open button alone does not solve this.

## 2. What survives a failed decision?

**Source finding, not yet reproduced on a device.** On phone, Deny takes the composer's text as “what to do instead” and clears it before sending. On error the callback sets `Reply failed` without restoring the note ([phone_ui.rs](../../nexus-rune/src/phone_ui.rs) 886–892; [app.rs](../../nexus-rune/src/app.rs) 1699–1707). In contrast, the failed **question** test checks that the card and typed answer remain. That passing test does not cover denial notes.

**Core already protects the target.** [Runtime.reply](../../nexus-core/nexus/runtime.py) 5937–5972 checks approval ID and session, rejects a missing or mismatched request and an already-resolved pending request, and validates scope. A session grant covers the matching call, not every action in the session. The remaining question is what the client communicates, not whether to invent another identity system.

Test three outcomes separately on a fake Core:

| Inject | Observe before proposing a fix |
| --- | --- |
| Reject before accepting the denial | Is the exact note recoverable for the same request? Repeat with new text entered while the reply is pending. Nothing should overwrite that newer text. |
| Accept, then drop the response | Can the user tell that delivery was uncertain until reconciliation? Check the event and request log. Never automatically resubmit a decision. |
| Resolve on another client, then display a similar request | Confirm the old action cannot affect the new ID. Does the stale card disappear and can the user distinguish “no longer pending” from “connection failed”? Don't claim who replied without evidence. |

If the note is lost, prioritize preserving it for the originating request over adding a generic Retry button. Check that an unrelated draft cannot become a denial note accidentally. Don't change the approved meaning of Deny.

## 3. What happens to my next message?

There are two different kinds of interruption. [Rune's reclaim path](../../nexus-rune/src/compose.rs) 1845–1863 and the [Core API](../../docs/api.md#pending-inputs-steer-and-queue) explain why a universal “interrupt restores the queue” rule would be wrong.

| Action | Existing contract to test against |
| --- | --- |
| Plain stop via Escape in the tested busy session | Rune interrupts, fetches pending inputs and removes them from the queue to restore them to the draft. The headless case checks two texts and an image. |
| Interrupt **with a message** | Core stops the turn and starts the replacement. Pending inputs stay queued. This is not plain stop. |
| Steer or Queue as a turn finishes | Core can start either input immediately when idle. The earlier proposal to retain a steer as an unsent draft would change delivery semantics. Don't do that as a UX cleanup. |
| Edit an input while it dispatches | Rune already retains the edited text as an unsent draft in the tested race. Protect that path. |

**Unverified delivery risk:** [compose.rs](../../nexus-rune/src/compose.rs) 1156–1191 reports “Not sent” on a prompt error and restores content if the composer text is empty. A lost response is not proof of rejection. Core's [replay handling](../../nexus-core/nexus/server.py) 796–817 depends on a request key. Drop the response *after* acceptance and inspect the request key, timeline and any retry before claiming duplicate delivery. Repeat after switching sessions: which composer receives the restored text?

Give a tester two pending messages and a new draft. Ask them to predict what will run and what will return to the composer before stopping, then repeat with a replacement instruction. Compare their prediction with the actual input IDs, events and draft. Test switching sessions during queue reclamation, phone long-press cancellation, IME composition and a dropped acknowledgement separately. If the behavior is correct but predictions are wrong, test clearer action wording first, not new shortcuts or a change to dispatch.

## 4. Can I resume the original task?

[Desktop](../../nexus-rune/src/ui.rs) 496–556 opens the first other waiting session from a count, not a request picker. [Phone](../../nexus-rune/src/phone.rs) routes the waiting pill to a root session. [Session selection](../../nexus-rune/src/app.rs) 1377–1402 stores the editor state and attachments by session; [scroll memory](../../nexus-rune/src/scroll_follow.rs) tracks follow mode and offset separately. Desktop explicitly focuses the composer on ordinary session selection. Restoring arbitrary prior focus would be a behavior change.

**Post-00 journey:** in A, read an older turn, leave a selection in a draft, then follow a wait to B. Resolve it and resume A using existing navigation. Repeat with new output in A, duplicate session names, a child in B, and two waiting projects. Compare with a control run where A was following the bottom. Record the actual turn anchor, draft, attachments, selection, focused control and any unintended sends. On phone also record search, list position, edge swipe and keyboard state. Distinguish three failures:

- The right session opens but state is lost → isolate which state failed to restore.
- State survives but the user can't identify A → test whether existing project or parent context is sufficient.
- State and destination are clear but the route is hard to retrace → only then compare a shorter return path.

## Research behind the tests

- [Parnin & Rugaber, *Resumption strategies for interrupted programming tasks*](https://chrisparnin.me/pdf/parnin-sqj11.pdf) analyzed 10,000 sessions from 86 programmers and surveyed 414. Navigation commonly preceded editing. Measure whether someone resumes the right task, not just whether they reopened a tab. This was not a Rune study and gives no Rune time target.
- [Claude Code's interaction reference](https://code.claude.com/docs/en/interactive-mode) describes Escape sending queued messages next, unlike the Rune plain-stop fixture. That is a reason to check expectations, not a reason to copy another product.
- [Apple's alert guidance](https://developer.apple.com/design/human-interface-guidelines/alerts) distinguishes routine undoable actions from uncommon irreversible ones. Ask whether the user understands the consequence; don't add confirmation dialogs to every send. [WCAG status messages](https://www.w3.org/WAI/WCAG22/Understanding/status-messages.html) and [pointer cancellation](https://www.w3.org/WAI/WCAG22/Understanding/pointer-cancellation.html) inform web checks for feedback without focus theft and accidental activation. They don't certify Rune's native accessibility.

## Evidence and release checks

**Current focused run: 8 library and 9 headless cases passed.** The latter use scripted input and synthetic HTTP responses, not real Core or native devices. Reproduce from `nexus-rune` using these test-name filters:

```sh
cargo test --locked --lib -- question_waits_lock approval_replies_build draft_caret_and_selection_survive an_input_dispatched_during_an_edit steer_and_queue_rows_wait busy_follows_status_events sessions_restore_independently the_compact_approval_is_one_line
cargo test --locked --test headless_smoke -- waiting_go_to_opens_the_other_session waiting_keys_allow_deny ask_failure_keeps_the_question_and_draft ask_phone_answers_child_question opening_the_phone_manager_tab_only_reads streaming_respects_a_scrolled_up_reader composer_has_startup_and_session_switch_focus interrupt_restores_the_pending_queue_into_the_draft ask_lone_composer_answer_is_posted --test-threads=2
```

The [headless assertions](../../nexus-rune/tests/headless_smoke.rs) check that the command palette opens B, approval keys post the expected bodies, failed question text survives, a phone child question can be answered, opening Manager doesn't start it, streaming respects a scrolled reader, desktop selection focuses input, Escape restores queued content and a lone answer isn't submitted twice. None alone checks a complete interruption round trip.

**Before 09:** pair with [18](18-rune-visual-polish.md) after 00. Use the same synthetic data before and after, on web, macOS and an actual iPhone. Capture short traces or recordings with build, input method, expected and observed outcome, user hesitation and recovery. Include voice permission refusal, disconnect and resume, and desktop file → diff → original turn as separate checks; no observed defect is claimed there. Keep [device checks](12-carried-checks.md) open until run. For each verified failure, add a focused regression test and repeat the journey. Require no wrong-target action, duplicate send, unintentional recording or discarded draft in those cases. Review changes under the [client rule](README.md#client-rule-user-2026-12-22); don't add phone capabilities or change delivery or authorization semantics without agreement.
