# 19 — Rune UX: leave a task and come back without losing your place

**Required for 0.25 · 2026-12-23 · not started.** After 00, record baseline journeys on web, macOS and phone alongside [18](18-rune-visual-polish.md). Complete before 09. Step 18 covers what the screens look like. This plan covers what happens between them: what the user expects, what Rune does, and how to recover when something changes.

## The experience to design for

> I'm halfway through a follow-up when another session needs approval. I want to check what it will run, decide, and return to exactly the sentence I was writing.

Make that the first prototype. It exercises navigation, trust, live updates and drafting in one short trip. A faster approval is not a win if the user approves the wrong command or loses a draft.

The [current screenshots](18-rune-visual-polish.md#how-to-see-the-baseline) show several entry points to the same wait, a composer whose actions change while work runs, and a phone session with both tool and child rows. **Stills do not prove a draft is lost, a shortcut misfires or a return path is missing.** The journeys below are proposed contracts. Run them against the current client first; where Rune already passes, keep that behavior and add a regression check rather than another control. Build on [78](../78-interaction-quality.md) and the [landed work in 90](../90-rune-ux-overhaul.md).

## P0 — Protect intent

### 1. Handle an interruption and return

1. In session A, scroll to an older answer, select some draft text and leave the cursor mid-sentence. On desktop include an attachment. Session B asks for permission. A keeps focus and its reading position; no automatic switch, jump or keyboard dismissal.
2. Follow the waiting notice. For one wait, open the actual request in B, not just the bottom of its transcript. For several, use the existing waiting list where available. Identify the project, session and requesting child before asking for a decision. Opening a request never answers it.
3. Read the command, including its end. If the preview cannot show enough to judge it, make **Open** the route to the full request before allowing a grant. Distinguish a one-time grant from any broader permission. Keep denial and alternate instructions available. A question and a permission are different: answering a question must never grant permission.
4. After a decision, show its outcome at the request. **Do not immediately jump to the next wait** under the user's pointer. On desktop prototype a temporary **Return to A** action in the existing notice area. On phone use existing navigation: child Back returns to parent; root Back returns to Sessions. Preserve list position and make A easy to resume. Don't change Back to mean two different things.
5. Reopen A. Restore its draft, selection and scroll anchor, even if new output arrived. On desktop restore the focused control. On phone don't raise the keyboard over the answer unless the user resumes editing. If A was following live output, continue following; if reading history, stay there.

**Race to test:** approve B on desktop while its card is open on the phone. The old card must become non-actionable. If the original request expired, say so; never apply a late tap to a replacement request. Test this with two identical commands in different sessions. A count is not a request identity.

### 2. Make sending predictable when the agent changes state

The busy desktop fixture advertises `Enter steer · Tab queue · Alt+Enter interrupt`. A person writing a correction shouldn't need to monitor the agent's timing to know where their words went.

| Intent | What Rune should make clear | Failure or race |
| --- | --- | --- |
| Send a new turn | Which session receives it and whether the agent is idle | If delivery is unknown, preserve the text and check for the original turn before offering resend. Never silently send twice. |
| Steer current work | The message is for the running turn | If that turn finishes first, keep the draft and offer ordinary Send rather than silently starting a new turn. |
| Queue a follow-up | It will run later; show the pending item and its existing edit controls | If dispatch wins an edit race, retain the edited text as an unsent draft, as in 90. |
| Interrupt or stop | Distinguish stopping alone from stopping to send a replacement instruction | Don't show work as stopped until confirmed. Repeated input while pending must not target a later turn. |
| Answer a question | The active question owns the answer; show which question next to the input | If it closes elsewhere, don't reinterpret the answer as a new prompt. Preserve any unrelated draft separately. |

Keep the existing keys. Test pointer, keyboard, dictation and phone long-press separately. On phone, Return inserts a newline; releasing outside the long-press choices cancels. On desktop, completing an IME composition or accepting a picker item must not also send. When the intended action becomes unavailable, explain what changed beside the draft; don't make ordinary sends require a confirmation.

## P1 — Reduce the cost of getting oriented

### 3. Start or resume the right session

- **First visit:** distinguish no connection, no workspace, no sessions and no search matches. Offer one relevant next step using existing actions: reconnect, choose a workspace, start a session or clear the filter. A loading list must not briefly claim there is nothing there.
- **Returning user:** test two sessions with the same title in different projects. Show enough project and parent context to tell them apart before opening. Preserve search text and list position on return. A live reorder must not move a different row underneath a press or change the keyboard selection by index.
- **Quiet completion:** reading a long answer should not require chasing the scroll. Keep the current paragraph anchored while output streams or a tool row changes height. On desktop use the existing Jump to latest to resume following. Check that returning to the bottom restores follow mode without a second action.

### 4. Follow the work without getting lost

- **Desktop:** start in a reply, open a referenced file, inspect a diff and return. Reuse the existing tab if it represents the same file and workspace; never replace unsaved edits. Restore the originating turn and keyboard focus. Coordinate with [link routing](04-link-routing.md), [editor](05-editor-quality.md) and [diffs](06-diff-viewer.md); don't add a second navigation system here.
- **Phone:** a tool summary stays a summary. A child opens its own session and names the parent. The existing read-only viewer returns to the same file list and session. Test both the back control and edge swipe. No editor, inspector or extra tab.
- **Both:** when a child fails, distinguish that outcome from the parent's status. Let the user retrace the existing parent/child path. Keep the timeline in order; no generated recap standing in for actual messages or tool events.

### 5. Make voice and connection state trustworthy

Opening Manager is not consent to start a call. Ask a tester to distinguish dictating a draft from talking to Manager, then to stop each. A draft should remain editable; the live call should say when it is listening, muted or ended. Test microphone refusal, a dropped connection mid-utterance and returning from the background. Don't suggest audio was delivered when delivery is unknown. Never start recording just because a screen was reopened.

For any interrupted action, answer three questions in place: **What happened? What survived? What can I do now?** For example, if the draft is intact but delivery is uncertain: “Connection lost. Your draft is here. Check the conversation before sending again.” Use this wording only when the client knows those facts. On reconnect, reconcile pending decisions before enabling them again.

## How to decide what ships

1. **Baseline first.** Use synthetic projects A and B, a nested child, duplicate titles, two waits and a slow stream. Record the current path and the first point of hesitation. Classify each item as already works, reproducible problem, or needs a user decision. Record build and device; don't infer native behavior from headless frames.
2. **Compare one change at a time.** Start with the return path, then busy-composer transitions. Give the tester goals, not button names: “Check the other request without approving it; finish your draft,” “Save this instruction for later,” and “Find the failed child and get back to its parent.” Ask what will happen *before* the final action. Record wrong turns, lost context, unexpected actions and time to resume typing. Prefer fewer detours, not faster grants.
3. **Release criteria for each approved slice:** no wrong-target actions, duplicate sends, unintended recordings or discarded drafts in the scripted races. All journeys must finish without a reload or a mouse on desktop, and without a hardware keyboard on phone. Compare against baseline for unnecessary steps. Test a screen reader, reduced motion, large phone text and the real software keyboard. Check live announcements don't repeat on every streamed token.
4. **Evidence:** save paired interaction recordings or event traces and focused regression tests for the failing transitions. Verify web, native macOS and iPhone separately. Record untested cases explicitly. Follow the [client rule](README.md#client-rule-user-2026-12-22) for shared desktop behavior and [mobile scope](../05-mobile-and-design.md#mobile-scope) for phone. Any new phone capability or change to permission or delivery semantics requires a separate decision before implementation.
