# 19 — Rune UX: leave a task and come back without losing your place

**Required for 0.25 · 2026-12-23 · not started.** [21](21-rune-framework.md) compares these journeys across the Rune upgrade first. Use its accepted B build as the design baseline on web, macOS and phone alongside [18](18-rune-visual-polish.md). Complete before 09. Step 18 covers what the screens look like. This plan covers what happens between them: what the user expects, what Rune does, and how to recover when something changes.

## What the research changed

**Progress (2026-12-24).** Landed in Rune `3aca8c9`: draft and answer isolation on session switch, New session and
closing tabs (`tests/draft_isolation.rs`); failed denials and sends return their text to the owning session, and lost
responses are reported as unknown (`tests/decision_recovery.rs`). User decisions, also landed: switching session **stops** a dictation and
keeps the words where it started; the phone shows failure messages above the message box. Interaction checks
(`tests/interaction_checks.rs`, desktop, Rune `6820e15`): picker dismissal, wrong target and stale reads passed; reading
position while older messages load and on Alt+D, and the detail level lost on restart (`ui.detail`), were fixed. Kept: a
clicked group toggle stays under the pointer, so the text below it moves. Left: an empty last history page moves the
passage 54 pt; changing detail in Settings does not hold it. Open: the same checks on the phone after 18, and real-device
journeys, including dictation with a real microphone.

**Dictation start cue (2026-12-28).** Rune now waits for the short cue to finish before opening the composer mic;
the TUI keeps that ordering without the fixed padding. Verify the handoff with speakers and a real microphone.

**First priority: keep an unsent draft out of another session's answer field.** A controlled desktop run reproduced text crossing session boundaries. The reader returned to the right place; the text did not. A new “Return to A” button would not address that. Next, investigate phone approval detail and failed denial notes: both have source evidence but still need interaction tests.

This is preliminary research on Rune `f6bd6c6`, not completion of the post-00 baseline. Evidence below distinguishes code inspection, scripted interaction and user feedback. No participants were observed and no live approvals were issued. The [stills in 18](18-rune-visual-polish.md#how-to-see-the-baseline) establish layout only.

### Constraints from actual use

- The user asked for [instant slash and file suggestions](../24-release/03-resource-popovers.md#user-request-2026-12-20) and [a turn mark for every delivered turn, including queued, steered and Manager turns](../24-release/02-timeline-rail.md). Preserve those behaviors through the visual work. Don't animate suggestions to match the Manager wave or remove turns to simplify a crowded timeline.
- [Phone scope](../05-mobile-and-design.md#mobile-scope) deliberately allows one-tap **Allow once** in Sessions and compact cards in a conversation. Child Back goes to parent; root Back goes to Sessions. Return inserts a newline. Don't replace these decisions with desktop conventions. A new detail surface or changed grant policy needs a user decision.
- [90](../90-rune-ux-overhaul.md) already delivered queue editing, recovery of dispatched edits, Jump to latest and other interaction work. [78](../78-interaction-quality.md) studied TUI frames, not people using Rune. Neither establishes how often Rune users get lost.

## Reproduced: an unanswered question can pick up another session's draft

**Desktop headless Rune, 1200×800, synthetic HTTP server, same project, two root sessions.** Start with the shape of `waiting_body` in [headless_smoke.rs](../../../nexus-rune/tests/headless_smoke.rs) 817–832. Give A 16 turns with six paragraphs per reply and B a single unanswered free-text question `q2` (“Why?”). No attachments, live generation, question resolution or network failures in the measured runs. Earlier trials with fixture connection resets were excluded.

| Time | Action and observation in the sidebar run |
| --- | --- |
| 1.4–3.1 s | Scroll up 1,200 px in A, focus the composer and type `A-PROBE-DRAFT-7Q4M`. A's input contains the marker. |
| 3.4–5.0 s | Tap B (`s2`). “Why?” appears with an empty answer field. Type nothing. |
| 5.4–7.2 s | Tap A (`s1`). Its input is now **empty**. The same turn `user-text:u13` is still at y=476 px. |
| 7.4–9.1 s | Tap B again. **A's marker now appears beneath “Why?” beside Answer.** No prompt or question POST was recorded. This shows misplaced text, not automatic transmission. |

**Controls:** entering B through `banner-waits` instead of the sidebar also left A empty on return. Repeating the sidebar trip with no pending question in B preserved the marker in A. All three round trips preserved the measured turn position. This narrows the issue to question handling in this fixture, not general navigation or all waits. It doesn't establish what happens with an approval, an answered question, a child session or a real phone.

**Likely mechanism to verify:** [select_session](../../../nexus-rune/src/app.rs) 1383–1388 restores A's draft, while [question synchronization](../../../nexus-rune/src/ask.rs) 492–526 can collect the current composer for the previous question and then restore a parked composer. Inspect the ordering and owner IDs at that boundary. A normal draft belongs to a session; an answer belongs to its question. Preserve both without transferring text, pastes or images between owners.

**Acceptance:** add the above A → B → A → B journey as a regression case before changing the client. Assert the field contents at every step, not just focus or final destination. Repeat with a distinct partial answer in B, then with B resolved elsewhere. A's marker must only appear in A, B's answer must never appear in A, and switching alone must not submit either. Include the no-question control and repeat on actual clients at both checkpoints in 21 and after the fix.

## 1. What exactly am I approving?

**Confirmed in source and a formatter test.** The phone list truncates `compact_approval`; the opened conversation wraps the **same value**. The helper prefers a supplied reason. Otherwise, for a multiline shell command it keeps only the first nonempty line and an ellipsis. The test expects `ls` followed by `pwd` on the next line to appear as `ls …`. A patch can be represented by just its first file. Opening can reveal text clipped by screen width, but it cannot recover information the formatter discarded.

See [phone formatting and tests](../../../nexus-rune/src/phone.rs) lines 214–237 and 913–919, [list and card](../../../nexus-rune/src/phone_ui.rs) 291–298 and 869–900. The [desktop card](../../../nexus-rune/src/ui.rs) 3494–3499 uses the command string directly but clips generic non-command arguments at 1,500 characters; automations have their own presentation.

**Test before changing emphasis in 18:** use two inert, nonexecuting fixtures with the same title, reason and first line but different second lines. Also compare a long single line and a two-file patch. Ask “Which action will happen, where, and how long does permission last?” Have the reviewer point to the evidence in Sessions and after opening. Check the actual payload before attributing missing information to rendering. Never grade this by speed to Allow.

**Decision rule:** if the relevant difference is available to Rune but absent from both views, first compare showing it in the existing approval card against today's summary. Keep summary and actual arguments distinguishable. If Core hasn't supplied the information, don't invent it. Review the compact-card limit with the user before expanding scope. A brighter Open button alone does not solve this.

## 2. What survives a failed decision?

**Source finding, not yet reproduced on a device.** On phone, Deny takes the composer's text as “what to do instead” and clears it before sending. On error the callback sets `Reply failed` without restoring the note ([phone_ui.rs](../../../nexus-rune/src/phone_ui.rs) 886–892; [app.rs](../../../nexus-rune/src/app.rs) 1699–1707). In contrast, the failed **question** test checks that the card and typed answer remain. That passing test does not cover denial notes.

**Core already protects the target.** [Runtime.reply](../../../nexus-core/nexus/runtime.py) 5937–5972 checks approval ID and session, rejects a missing or mismatched request and an already-resolved pending request, and validates scope. A session grant covers the matching call, not every action in the session. The remaining question is what the client communicates, not whether to invent another identity system.

Test three outcomes separately on a fake Core:

| Inject | Observe before proposing a fix |
| --- | --- |
| Reject before accepting the denial | Is the exact note recoverable for the same request? Repeat with new text entered while the reply is pending. Nothing should overwrite that newer text. |
| Accept, then drop the response | Can the user tell that delivery was uncertain until reconciliation? Check the event and request log. Never automatically resubmit a decision. |
| Resolve on another client, then display a similar request | Confirm the old action cannot affect the new ID. Does the stale card disappear and can the user distinguish “no longer pending” from “connection failed”? Don't claim who replied without evidence. |

If the note is lost, prioritize preserving it for the originating request over adding a generic Retry button. Check that an unrelated draft cannot become a denial note accidentally. Don't change the approved meaning of Deny.

## 3. What happens to my next message?

There are two different kinds of interruption. [Rune's reclaim path](../../../nexus-rune/src/compose.rs) 1845–1863 and the [Core API](../../../docs/api.md#pending-inputs-steer-and-queue) explain why a universal “interrupt restores the queue” rule would be wrong.

| Action | Existing contract to test against |
| --- | --- |
| Plain stop via Escape in the tested busy session | Rune interrupts, fetches pending inputs and removes them from the queue to restore them to the draft. The headless case checks two texts and an image. |
| Interrupt **with a message** | Core stops the turn and starts the replacement. Pending inputs stay queued. This is not plain stop. |
| Steer or Queue as a turn finishes | Core can start either input immediately when idle. The earlier proposal to retain a steer as an unsent draft would change delivery semantics. Don't do that as a UX cleanup. |
| Edit an input while it dispatches | Rune already retains the edited text as an unsent draft in the tested race. Protect that path. |

**Unverified delivery risk:** [compose.rs](../../../nexus-rune/src/compose.rs) 1156–1191 reports “Not sent” on a prompt error and restores content if the composer text is empty. A lost response is not proof of rejection. Core's [replay handling](../../../nexus-core/nexus/server.py) 796–817 depends on a request key. Drop the response *after* acceptance and inspect the request key, timeline and any retry before claiming duplicate delivery. Repeat after switching sessions: which composer receives the restored text?

Give a tester two pending messages and a new draft. Ask them to predict what will run and what will return to the composer before stopping, then repeat with a replacement instruction. Compare their prediction with the actual input IDs, events and draft. Test switching sessions during queue reclamation, phone long-press cancellation, IME composition and a dropped acknowledgement separately. If the behavior is correct but predictions are wrong, test clearer action wording first, not new shortcuts or a change to dispatch.

## 4. Can I resume the original task?

[Desktop](../../../nexus-rune/src/ui.rs) 496–556 opens the first other waiting session from a count, not a request picker. [Phone](../../../nexus-rune/src/phone.rs) routes the waiting pill to a root session. [Session selection](../../../nexus-rune/src/app.rs) 1377–1402 stores the editor state and attachments by session; [scroll memory](../../../nexus-rune/src/scroll_follow.rs) tracks follow mode and offset separately. Desktop explicitly focuses the composer on ordinary session selection. Restoring arbitrary prior focus would be a behavior change.

**Post-00 journey:** in A, read an older turn, leave a selection in a draft, then follow a wait to B. Resolve it and resume A using existing navigation. Repeat with new output in A, duplicate session names, a child in B, and two waiting projects. Compare with a control run where A was following the bottom. Record the actual turn anchor, draft, attachments, selection, focused control and any unintended sends. On phone also record search, list position, edge swipe and keyboard state. Distinguish three failures:

- The right session opens but state is lost → isolate which state failed to restore.
- State survives but the user can't identify A → test whether existing project or parent context is sufficient.
- State and destination are clear but the route is hard to retrace → only then compare a shorter return path.

## Rune interaction checks

Use the [Rune examples](https://github.com/anomalyco/rune/blob/dev/examples/README.md) as test patterns, not evidence that Nexus passes. Source links use the client dependency revision `ef4ab7b`. Pair each interaction trace with the matching [visual comparison in 18](18-rune-visual-polish.md#prototype-with-runes-own-examples). Run the first case **before** changing the composer. A visually identical empty field can still belong to the wrong session.

### 1. Assert what a user can read and activate

Borrow the assertions from [react-port's end-to-end test](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/react-port/tests/port.rs), not its selectors. It specifies focus, selection, validation announcements and focus return through `Runtime::accessibility_json()`. In the existing Nexus headless harness use the element and accessibility trees plus the fake server log, not just an internal draft map.

**Upstream check at `ef4ab7b`:** `cargo test --locked --offline -p react-port --test port` compiled but **both tests failed** looking for `item-1` after load or retry. Rune warned that `memo("row-1", …)` replaced the root key `item-1` ([two keys in the example](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/react-port/src/lib.rs#L289-L304)). This is not a passing reference or a diagnosis of the Nexus draft bug. Before replaying any journey, check the emitted keys, roles and labels. If a target is missing, stop and report a fixture failure rather than passing an absence check on a nonexistent node.

- **Draft isolation:** sample the four stops above. Identify the selected session, question ID if present, accessible field name, actual input value and enabled action together. Expected sequence: `A / draft α → B:q2 / empty → A / draft α → B:q2 / empty`. With `β` typed into B, the last field must contain only `β`. Check the accessible representation for misplaced text as well as the drawn field. Assert zero prompt and answer posts while navigating. A focus-return call cannot fix data ownership.
- **Picker dismissal:** open the model picker by keyboard, navigate and cancel. The choice stays unchanged and focus returns to the initiating control. Explicitly focus the composer and type a character; it must not filter the closed picker or edit another field. Test selection and cancellation separately. If the trigger vanished while open, verify a visible fallback in the same session. Don't turn a nonmodal picker into a modal just to reuse the example.
- **Reply failure:** follow [react-port's live-region pattern](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/react-port/src/lib.rs) to test that a failed decision is discoverable without moving focus or rereading the whole timeline. Compare one announcement per failure against repeated frames. Verify with a real screen reader; a JSON assertion alone is insufficient.

### 2. Measure a passage, not just a scroll offset

The upstream Playground scroll and hover tests in sections 2–3 passed at `ef4ab7b`. Replay them in 21. Their scope is the example runtime, not the Nexus timeline or phone.

[Playground's scroll-anchor test](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/playground/src/scroll_anchor_story.rs#L157-L175) measures a keyed row through a prepend, then a passage **inside** a tall row when content above it collapses. Nexus already excludes the older-history placeholder from anchoring in [ui.rs](../../../nexus-rune/src/ui.rs). Keep that behavior. Pick a visible paragraph below an expanded tool group; record its key and viewport y, prepend history, then collapse the group. Measure after each layout settles. At fixed size and scale target less than one logical pixel of drift, as in the example. When keyboard or width changes cause reflow, check that the same passage remains readable instead of requiring identical coordinates. Separately verify live follow at the bottom.

### 3. Try to activate the wrong target

[Playground's popup test](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/playground/src/hover_press.rs#L107-L130) counts hover callbacks under a cover. Extend it: open a picker over a live timeline, press inside it, move outside and release over an underlying action. Repeat with a long-press menu on phone and a reordered waiting list. Check both the UI and request log: no covered control fires, no permission is granted and no message is sent. Hover blocking alone doesn't prove release or touch behavior.

### 4. Separate stale reads from uncertain writes

[Fetch](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/fetch/src/lib.rs#L69-L98) uses a sequence check with `update_if` on web and `Latest` on native. Use that pattern as a control for replaceable **reads**: delay A's search results, switch to B, deliver B first and A last. A must not replace B's list or focus. Test the reverse order too. **Do not discard older write results this way.** A permission, prompt or note may already have taken effect. Reconcile each against its original session/request and check that a late error cannot populate the currently visible session's composer. Never drop ordered timeline events.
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

The [headless assertions](../../../nexus-rune/tests/headless_smoke.rs) check that the command palette opens B, approval keys post the expected bodies, failed question text survives, a phone child question can be answered, opening Manager doesn't start it, streaming respects a scrolled reader, desktop selection focuses input, Escape restores queued content and a lone answer isn't submitted twice. None alone checks a complete interruption round trip.

**Before 09:** pair with [18](18-rune-visual-polish.md) on the framework revision accepted in 21. Use the same synthetic data before and after, on web, macOS and an actual iPhone. Capture short traces or recordings with build, input method, expected and observed outcome, user hesitation and recovery. Include voice permission refusal, disconnect and resume, and desktop file → diff → original turn as separate checks; no observed defect is claimed there. Keep [device checks](12-carried-checks.md) open until run. For each verified failure, add a focused regression test and repeat the journey. Require no wrong-target action, duplicate send, unintentional recording or discarded draft in those cases. Review changes under the [client rule](README.md#client-rule-user-2026-12-22); don't add phone capabilities or change delivery or authorization semantics without agreement.
