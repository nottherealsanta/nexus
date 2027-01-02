# 18 — Rune visual polish: web, macOS and phone

**Required for 0.25 · designs approved by the user and landed 2026-12-24; real shells and devices open (below).** After [21's isolated Rune upgrade](21-rune-framework.md), use its accepted B captures to review the visual direction alongside [19](19-rune-ux.md) before changing defaults. Complete before 09. Keep the existing [phone scope](../05-mobile-and-design.md#mobile-scope).

## User-directed design changes

- [x] Phone (user, 2026-12-24, after the first prototype): "make the phone UI even better. more polished. feel free to change
  things". Existing screens and flows may be redesigned freely; no new phone capability is implied.
- [x] Desktop (user approved 2026-12-24, Rune only): attention line, turn rhythm, code header, composer footer, header and tabs.
- [ ] Open for 09: hover and keyboard focus, the context popover from its new place, real web and macOS windows, and an
  iPhone (keyboard, scrolling, motion, long press). Stills: `reports/25-wave4/` (local, not committed).
- [x] Files sidebar and new-session Context: replace the folder triangles with a thin, unfilled chevron matching the supplied reference (right when collapsed, down when expanded). Use the same right chevron after **Worktree** for its details. Rune and TUI; no interaction changes.
- [x] Rune desktop timeline: make the activity row's `+N −M` counts open the existing multi-file diff directly. Remove the separate **Open changes** label. TUI and phone are unchanged; neither has this diff action.

## Direction: a quiet page with a live signal

Keep the neutral workspace, the narrow reading column and the phone's square Send button. Make Rune recognizable through something it already does well: **dots that show work**. The little matrix next to Scout, the running-session mark and the Manager wave should look like different scales of the same instrument. Use the same dot shape and spacing proportions, not the same animation. A finished child is still, running work has a small local pulse, and only live voice gets the full wave. Preserve distinct status shapes and labels. No decorative dots on idle controls.

The first visual test: squint at a screenshot. The open session, request and reply should still form a clear path. A waiting decision should interrupt that path once. Tool metadata, rules and disabled controls should recede. If the strongest shape is a toolbar or a permission grant, try again.

## How to see the baseline

Rune `f6bd6c6`, using the [snapshot fixture](../../../nexus-rune/tests/phone_revamp_snapshots.rs) with synthetic sessions. To reproduce from the Prime root:

```sh
cd nexus-rune
mkdir -p /private/tmp/rune25-review
NEXUS_RUNE_SNAP_DIR=/private/tmp/rune25-review cargo test --locked --test phone_revamp_snapshots -- --nocapture
NEXUS_RUNE_SNAP_DIR=/private/tmp/rune25-review cargo test --locked --test headless_smoke composer_polish_snapshots_render_in_both_themes -- --exact --nocapture
```

These are Rune renders of the shared desktop layout (1440×900) and phone layout (390×844 and 430×932), in light and dark. They show what Rune draws, not browser or macOS window chrome, iOS keyboard behavior, safe areas on a device or the feel of motion. Check those separately before shipping.

## Web and macOS — put the conversation first

Compare `desktop-conversation-light.png` and `desktop-conversation-dark.png`. The same waiting session appears as an amber diamond in the sidebar, “1 other waiting” in the header and a full-width information strip with **go** at the far edge. Below that, the actual request occupies less width than the notice. In dark mode the notice, user turn and code block are three nearly identical gray rectangles.

### 1. Give each layer a job

- **Window:** let the header and tab strip share a continuous sidebar surface. Keep the active tab connected to the canvas with its existing top mark. Try removing the intervening rule where the fills already distinguish regions. Preserve obvious pane boundaries, resize targets, native drag space and keyboard focus. Check with several tabs, including an unsaved file, before agreeing on the chrome with [08](08-ide-chrome.md).
- **Attention:** keep the global count quiet and the source session marked. Replace the edge-to-edge notice treatment with one compact line aligned to the conversation. Put the existing action directly beside the explanation, e.g. `◆ 1 other session waiting for input   Go →`. Don't make the reader cross a whole monitor. Retain the destination and keyboard path. Test multiple waits and ensure a new one doesn't pull a reader away from history.
- **Navigation:** the tiny counts around the lone `S` look detached from the workspace. Compare bare initials with the neutral tile from [90](../90-rune-ux-overhaul.md), anchoring the counts to consistent corners, including double digits. Keep the selected session's single neutral fill. Align status marks, names and trailing metadata across sessions and the lower Subagents list. Keep hover lighter than selection and focus distinct from both.

### 2. Make a turn read as a unit

The current request and composer already share outer edges. Use those as the grid. Keep their text and the reply on a common inner edge. Try **4 px** between related metadata, **8 px** between work rows, **16 px** before the answer and **24 px** between turns. Preserve body size and line length; compare leading separately from spacing. Don't stretch a single short turn to fill the viewport.

- Keep the user's slim leading rule and soften its fill. Leave replies unboxed. Keep the desktop disclosure for expandable tools. Treat the Scout task as the main text, with its mark and name identifying who ran it; indent model and time under the task. Don't merge events or move them out of order.
- Give code a clearly bounded surface with language and Copy in a single inset header attached to the code. Today `rust` and Copy float between the answer and the block. Keep the result footer quieter and outside the block so it doesn't read as code metadata. Check long lines, selection and copied feedback.

### 3. Finish the bottom edge

The composer has a good silhouette, but its path, child count and thin usage line appear to float below it. Try one aligned footer just inside the composer's outer width. Keep the path leading, child count centered and meter aligned with its percentage. Reserve space for the controls before truncating the path. Keep the input itself visually dominant.

Compare `composer-images-two.png` with `busy-composer-glow-a.png`: the right edge has to accommodate labeled Send, a square Stop and a working timer below. Anchor that edge as the draft grows. Keep thumbnail labels and inline image references paired, with a clear focus state for each remove button. Use a crisp focus edge distinct from the working glow. Make enabled Send easy to distinguish from disabled Send without moving the button. Keep Send, Queue, Steer and Interrupt distinct; no shortcuts or behaviors change. A picker must not shift the timeline.

## Phone — make the next decision easy to see

### Sessions: review before acting

In `phone-sessions-390-light.png`, **Allow once** is the darkest object on the entire screen. The command it authorizes (`rm -rf build` in the fixture) is smaller and gray. The ordering of Needs you, Running and Recent is good; the emphasis inside the first row is backwards.

- Start with [19's approval comparison](19-rune-ux.md#1-what-exactly-am-i-approving). Open currently wraps the same compact summary and cannot reveal omitted command lines. Distinguish a reason from a literal command; only the latter gets the monospace inset. Keep the amber diamond and requester. Compare filled Open with outlined Allow once **only after** checking what opening reveals. Keep both targets at least 44 pt high and separated; never imply approval before confirmation.
- Align section labels, search and the leading status column to a 16 pt gutter. Give every title the same start after its mark. Keep time and child count together at the trailing edge, with the title taking the remaining width. Test with `2m`, `Yesterday` and a long project name; `2973w` is fixture data, not evidence of a production bug.
- Keep ordinary rows on the page rather than putting each session in its own card. Test ten running sessions as well as one: the waiting request should still be the first thing you find.

### Conversation: separate the work from the answer

In `phone-conversation-390-light.png`, the tool summary and Scout have matching green **Done** labels, but only Scout opens. The small triangle by the summary looks like a disclosure. The bottom strip reads “Needs approval needs you” because the session title is itself a status.

- Give the non-interactive summary a static group mark instead of a disclosure. Give the child a trailing chevron, align both status labels in one column and retain the model and elapsed time. Keep both rows in order and the group permanently collapsed. Leave more space before the answer than between the two work rows.
- Separate the waiting state and title typographically: `◆ Needs you · Needs approval  ›`. Keep the state intact and truncate only the title. Align this strip to the composer edges; use a shared seam instead of two competing outlines. Tapping the strip must still open the other session, never send the draft.
- Keep the provider mark, borderless selectors and square Send. Protect Send and the usage readout first; use the approved abbreviations and middle truncation before shrinking type. Check a multiline draft with the keyboard up, including a picker, a pending request and the home indicator. The latest line and Send must remain reachable.

### Manager and Settings: give each a different rhythm

`phone-manager-idle-390-light.png` has a nearly invisible field above the intro. In `phone-dot-speaking-dark.png` the violet wave is beautiful but hugs the header above a blank page. Make the field the signature of the empty conversation:

- While there is no transcript, center the wave and existing state/intro content as one group in the space between header and composer. Try a taller wave envelope for live speech, fading at the edges. Retain the state word in the header; do not repeat it. When the first message arrives, settle the wave into the compact header position without moving already visible messages. Compare both positions with a keyboard open.
- Keep the existing state colors. Idle is still, off has no field, reduced motion gets a static pose with the same label. No new audio behavior or automatic connection. Preserve the [phone revamp](../24-release/05-phone-revamp.md) controls.
- `phone-settings-390-light.png` already has two clear groups. Keep them. Inset the six destination rows’ dividers to the label edge, align Change and the chevrons to one trailing gutter, and let the connection name lead its address. Avoid six more icons or extra cards. Follow [93](../../93-settings-design.md) for deeper settings pages.

## Prototype with Rune's own examples

Use the [upstream examples index](https://github.com/anomalyco/rune/blob/dev/examples/README.md) to find patterns. The source links below use `ef4ab7b`, the Rune revision in [Nexus's Cargo manifest](../../../nexus-rune/Cargo.toml), not a moving `dev` branch. Use the examples as controls; judge changes in the real Nexus fixtures above, with our fonts, tokens, long labels and live data. No dependency upgrade or shipped gallery is part of this step.

### First comparison: one composer, three frames

Take a **draft**, **model picker open** and **busy with a queue** at identical width and scroll position. Compare the current version with one candidate. Don't change spacing, motion and button hierarchy all at once.

| Borrow from Rune | Apply to the candidate | Reject the change if… |
| --- | --- | --- |
| [Kit Gallery](https://github.com/anomalyco/rune/tree/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/kit-gallery), `ui-button--variants`, and [Playground hover & press](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/playground/src/hover_press.rs) | Compare the same Send, Stop and picker triggers at rest, focused, hovered, pressed and disabled. Use fill/border changes without changing bounds. With the picker open, move over a covered row; only the popup should respond. | A hidden control highlights, keyboard focus disappears, or a state change shifts a neighboring target. Verify actual input separately in [19](19-rune-ux.md#rune-interaction-checks). |
| [Odometer header](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/odometer/src/main.rs) | Borrow the trailing alignment first, not the rolling digits. Step the usage label through `9% → 10% → 100%` and elapsed time through `59s → 1m`. Measure the right edge of the readout and the button rectangles. Compare reserved width against natural growth. | The action under a pointer moves, a selector becomes unreadable, or a number needs motion to be understood. Keep static digits unless motion demonstrably helps. |
| [Web Hello chat](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/web-hello/src/lib.rs) | Compare its four safe-area insets and separate scroll region with [Rune phone layout](../../../nexus-rune/src/phone_ui.rs), which already reads `safe_area()` and keyboard height. Draw the usable bounds over a 390 pt capture, then rotate and open a multiline draft on device. | Insets are counted twice, the last line falls behind the keyboard, or the picker changes the reading position. Don't copy the demo's unconditional scroll-to-bottom behavior. |

### Manager: test the cost of the signature animation

[Live values](https://github.com/anomalyco/rune/blob/ef4ab7b7b8bfff0fd99704362dd12ccc052dcf16/examples/live-values/src/main.rs) compares live bindings with view rebuilds. [Nexus's splash](../../../nexus-rune/src/splash.rs) already uses `Live` and `LiveText`. Before changing [the Manager grid](../../../nexus-rune/src/manager_ui.rs), replay one fixed speaking envelope in the header and phone view. Compare current rendering with a prototype that updates only decorative intensity. Keep state words, accessibility and call controls in ordinary application state. Record frame times and idle redraws on the same hardware, including while typing. Prefer the simpler path if there is no measurable benefit. Off, idle and reduced-motion views must not run an animation loop for decoration.

For a standalone reference, run from the **upstream Rune checkout**, not `nexus-rune`:

```sh
cargo run --locked -p kit-gallery -- --scene ui-button--variants --snap target/buttons.png --theme dark --size 720x300
cargo run --locked -p web-hello -- --snap target/chat.png --size 390x844
```

Both recipes rendered at `ef4ab7b`. In the button capture, Contrast and Submit both draw the eye; compare them as alternatives, not two primary actions side by side. The chat capture keeps the input and Send separate from the fading scroll region. Borrow the boundary, not the repeated message cards. Repeat on B. These references are not native iPhone evidence. Keep a matching Nexus capture beside each and record which change was kept or rejected and why.
## Review and delivery

1. **Compare stills first.** Show current and proposed versions of the same desktop turn and phone approval, then an empty and populated Manager. Use identical data, scale and scroll position. Review before adopting any of the proposed measurements. Ask someone to point out the open session, what ran, the answer and what needs them. On phone, ask which row opens and what the approval will run. Revise if they have to guess.
2. **Implement in small passes after approval.** Start with hierarchy and spacing, then interactive states, then Manager motion. Use Rune `src/theme.rs` and [interface tokens](../../../interface/theme.toml); avoid per-screen color literals. Coordinate shared desktop changes with the [client rule](README.md#client-rule-user-2026-12-22), paired TUI review and [parity checklist](../../../.agents/skills/nexus-ui-parity/SKILL.md). No new capabilities, timeline filtering or changes to approval semantics.
3. **Check the edges.** Repeat light/dark snapshots. Test a narrow web window, macOS with both sidebars, phone at 390 and 430 pt and a small phone with larger text. Check keyboard focus, pointer hover, touch, reduced motion, long names, failed/unread states and live updates. Keep text at 4.5:1 and meaningful marks at 3:1 against their actual backgrounds. No clipping, overlapping targets, scroll jumps or status conveyed only by color.
4. **Verify the real shells.** Run the same journeys on web, macOS and an iPhone with the software keyboard. Record what was actually tested alongside before/after images and a short Manager transition recording. Run focused client tests, theme validation and `scripts/nexus check` before landing implementation. Leave untested device checks open.
