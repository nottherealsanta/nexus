# 78. Polish the interaction, not just the theme

2026-12-12 · Design and validation plan only. TUI is the reference; Rune desktop/web is its peer. NSH stays frozen. Follow [mobile scope](05-mobile-and-design.md#mobile-scope), [Rune port](complete/64-rune-client.md) and the [ledger](../docs/porting-ledger.md). No proposed difference is approved.

## What I actually saw

`cargo build` and `nexus-tui/tools/shots.sh` generated 18 seeded frames. Inspected these PNGs from the real TUI dump, not live terminal/device captures. These are hypotheses to validate with people, not findings about Rune.

| Frame | Keep | Try next |
| --- | --- | --- |
| `empty-workspace-120x36-dark` | Quiet empty canvas, command hint | “No sessions yet”, “No projects yet”, “Select a model” and “No project selected” compete. Give one direct **Add project** action instead of pointing to a distant `+` |
| `session-80x24-dark` | Sticky request with Japanese text, edit count and readable answer | Two dense lines include `156Ki · 4.0Ko · 720r · 80%c` and `48.2K · 17.7% · 4.6%`. Test labelled compact metrics against raw abbreviations. Keep the request, draft and next action before secondary counters |
| `session-120x36-light` | Navigable rail, restrained colours, clear branch and edit | Test whether “0/1 subagent” conveys completed vs failed. Make the status explicit when known, preserve count and jump |
| `settings-80x24-light` | Search, selected section, key hints, restrained density | Reuse the same focus and footer language in pickers; verify long option descriptions and resize with focus inside a control |
| `confirm-delete-120x36-dark` | Cancel initially selected, destructive action distinct, clear warning | Replace “1 sub agent(s)” with exact singular/plural, test 0/1/many, long title, active child and changed count while open |

Shared semantic theme checks passed 598 comparisons. That is not a test of final composited pixels, real terminal ANSI mapping, assistive technology, pointer targets or the current Rune build. Do not start with a palette rewrite. Before retaking frames use synthetic homes, explicit loopback and the screenshot skills. No real messages or account data in visual artifacts.

## The three journeys to prototype first

### A. First useful answer without a manual

1. Empty project → **Add project** in the empty state, using the existing action, rail and command palette. Allow typing a draft immediately. Preserve it through folder selection, denied access, login failure and Cancel. Restore focus exactly. Do not silently attach a draft or image from project A to B. Coordinate future Local/Remote choice with [58](58-ssh-remote-projects.md).
2. Project present, model absent → **Choose model**. Preserve favorites and full search. On the selected row explain provider, configured endpoint type, tool/media compatibility, known limits and unavailable reason using [76](76-model-contracts.md). Distinguish “Not connected”, “Unknown limit”, “No image support” and “Temporarily unavailable”. No automatic health calls, downloading weights or fallback. Empty results keep query and offer clear/reset.
3. Ready → return to composer. One short summary of agent, destination and authority, detail via existing starting context. Initiating an incompatible send preserves the draft and points to the smallest remedy. Never remove an attachment or switch destination on behalf of the user. The test ends when the person can identify **where**, **which model**, and **what it may do** before sending.

### B. Stay in control while it works

Use one vocabulary derived from real input, turn, retry, approval and connection states. Do not invent percentage complete or an activity feed. Operational status belongs in existing chrome; only canonical messages enter the conversation. Example hierarchy, not a pixel spec:

```text
Inspect cache invalidation                         Needs you
  …ordered conversation and folded tool groups…
  Run tests in demo on main?                  Review command
  [Deny]   [Allow once]
────────────────────────────────────────────────────────────
[Draft preserved…]                                    Queue
Build · chosen model                 Context ~18%    Details
```

- Normal: prioritize input and answer. At narrow widths collapse secondary metrics into the existing **More** view, not the command or the deny action. Label estimated, measured and unknown explicitly. Keep provider quota distinct from context occupancy; confirm the backing fields before changing labels. Retain exact turn stats on demand and existing copy behavior.
- Working: show actual current activity and elapsed time, not a sentence per delta. Distinguish streaming, tool running, waiting for child, backing off until a known time, and offline. Stop remains reachable. Never imply stopping a stream rolled back a command. Controls describe their effect: steer current work, queue next, interrupt and send. Reuse current shortcuts, no competing bindings.
- Sending: pending draft → Core acknowledgment → committed message. Preserve ordering for identical text and attachment IDs. On timeout reconcile by durable identity before enabling retry. Failed sends retain editable content. Do not show an optimistic row as delivered context. Reconnecting must not duplicate a queued send or steal focus.
- Needs you: display exact effect, workspace, originating child, destination and scope. Long commands wrap and scroll, with deny reachable and no hidden suffix at confirmation. No affirming on key repeat, modal mount, stale click or IME commit. A question is not permission. If another client answers, dismiss with an explanation and restore focus. Recheck scope on submit (79).
- Following: upward scroll, selection or reading a prior turn detaches follow. Preserve anchor by message/part plus intra-row position across streaming, folding, earlier-page load, image decode, resize and reconnect. Show one jump-to-latest affordance and pending count; avoid duplicate scrolling mechanisms. Preserve pasted text, cursor and composition while a background child finishes.

### C. Review, verify, recover

Use existing turn detail and context/subagent surfaces, not a new dashboard. From a completed turn reach its observed edits, checks and unresolved actions in at most two actions. A terse example: `2 files changed · 1 check failed · Review`. Derive only from [77](77-task-continuity.md)'s evidence; otherwise show the actual tool outcomes. “No check recorded” is not “Failed”. Selecting a check goes to the matching output, not a new run. Preserve the scroll anchor on return.

For a disconnected action show **Outcome unknown** and **Inspect**, not a bright Retry. Offer Continue only when safe; explicitly distinguish continuing the same history from starting with a handoff summary. Stale evidence points to the revision checked. Child links land on the correct session even after a handoff. No mass undo for shell effects. A future revert preview must be separately authorized (79).

## Construction order and files

1. Freeze baseline scenarios before UI edits. Extend `interface/scenarios` using `first-prompt`, `optimistic-send`, `live-partial`, `session-controls`, `settings-focus`, `question-readability`, `subagent-done` and `manager-barge-in`. Each scenario specifies event order, key/pointer actions, focused ID, visible labels, enabled actions, expected API calls and negative assertions. Include a late old-session event. Verify both clients consume the scenario, not simply that the file exists.
2. Define semantic status priority: unresolved visible decision first, then lost connection affecting that decision, running/retrying, terminal summary, idle metrics. An offline decision is labelled unavailable and cannot submit. Keep simultaneous obligations accessible. Use existing `interface/manifest.toml` and `theme.toml` tokens; add strings, plural cases, keyboard names and accessibility labels once. Resolve the existing unused recorder title with its owner, not as part of this plan.
3. Implement A independently, then B in send/follow/decision slices, then C. TUI seams: `src/onboarding.rs`, `composer.rs`, `reduce.rs`, `sync.rs`, `timeline.rs`, `render/`, `keys.rs`. Rune: `onboarding_ui.rs`, `compose.rs`, `pickers.rs`, `composer_usage.rs`, `rows.rs`, `scroll_follow.rs`, `dialog_footer.rs`, `context_detail.rs`. Share wire semantics and fixture expectations, not widget implementations. Missing optional Core fields fall back to current labels. No client reads SQLite.
4. For each slice land the shared interface first, update Cargo revisions, test standalone clients and sibling validators, push both client commits and bump both pins together in Prime. Use the parity skill and paired captures. Update usage docs, and ledger only for approved differences. Keep existing layout/drafts restorable on rollback.

## Quality gates (proposed, measure baseline first)

| Dimension | Test and threshold |
| --- | --- |
| Learnability | Counterbalance current vs proposed with at least five new and five experienced users per formative round. Time A, locate a failed check, interrupt safely, identify outstanding approval. Record wrong choices and recoveries. Target ≥90% unaided on each, zero accidental grants; directional, not statistical proof |
| Interaction latency | Measure input→paint, event→paint, switch→usable, reconnect→consistent, scroll anchor shift. Warm local seeded run, ≥100 interactions per client; p95 typing <50 ms, feedback <100 ms, switch <250 ms. Record cold, remote and reduced-motion separately; HTTP timings are not paint |
| Layout | TUI 80×24, 120×36, 200×50; Rune 360-wide desktop stress, 768, 1280, 1440 and 200% zoom. Dark/light, reduced motion, TUI 256/16/mono/ASCII. Test long strings, combining characters, RTL text, CJK, emoji, code, pasted images and splits. No hidden destructive target or horizontal loss of prose |
| Accessibility | Keyboard-only route to every operation and back, visible focus through sticky controls, stable focus after reconnect, non-colour statuses, named controls. Test actual VoiceOver/keyboard output, not just screenshots. Announce state changes once, not token deltas. Aim 44 pt touch targets; web minimum 24 CSS px or documented spacing exception |
| Streaming | Replay a long history with bursty deltas and slow tool, terminal and image traffic. Count missed/duplicate events, renders, allocations, frame stalls and memory after switch-away. Coalesce paints not wire events. No lost draft, accidental follow or focus jump. Profile before adding caches |

Phone: retain Sessions/Manager/Settings only, compact non-expandable tool groups, existing decisions, no desktop inspector, context header, browser or diff workspace. Test keyboard insets, safe areas, push opening the correct session, foreground reconnection and voice interruption on physical hardware. Manager remains a control surface, not a second chat. No new phone scope without approval.

References: [WCAG focus not obscured](https://www.w3.org/WAI/WCAG22/Understanding/focus-not-obscured-minimum.html), [target size](https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html), [existing replay benchmark](../docs/turn-summary-benchmark.md). Treat accessibility on terminal, web and native as separate measurements even when behavior matches.
