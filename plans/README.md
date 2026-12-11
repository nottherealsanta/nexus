# Nexus plans

The plan used to be a single `PLAN.md` at the repo root. Since 2026-11-11 it is this folder: one file per piece of
work; `PLAN.md` was removed. The plan before 2026-11-06 is archived in git history. **Section numbers quoted by older docs and code
comments ("PLAN.md 8.2", "14.1") refer to that file.** Section numbers below (1–40) are the ones from the
2026-11-06 plan where they existed, so "section 6" still means external workers (formerly ZMX). Current behavior is in
[docs/README.md](../docs/README.md); deliberate changes from old Nexus are in the
[porting ledger](../docs/porting-ledger.md).

## Rules every item keeps

- Preserve the visible, ordered context timeline: everything the model receives is shown in order, the UI shows nothing
  the model does not have, wire events are delivered live, deletion and clipping are announced. Exceptions: the Manager's
  own context ([docs/manager.md](../docs/manager.md)) and external worker children
  ([docs/external-workers.md](../docs/external-workers.md#what-the-session-shows-the-d2-exception)).
- **The TUI (Rust) and Rune (web/desktop/macOS/iOS) are separate, maintained peers** with a similar design and the same
  functions. The TUI is the reference and Rune always mimics every TUI function; a UI change lands in both in the same
  change
  ([.agents/skills/nexus-ui-parity/SKILL.md](../.agents/skills/nexus-ui-parity/SKILL.md)). A difference needs the user's
  approval and a ledger row. NSH is frozen. (Decided 2026-11-06: the plan to retire `nexus-tui` for the NSH terminal backend is dropped.)
- **Mobile is a cut-down client** ([05](05-mobile-and-design.md)). Desktop surfaces never ship there.
- Task tools act on the workspace; changes to Nexus state belong to the control plane.
- State is in `~/.nexus` after `nexus migrate`. Never run it against the real home from an agent session; tests use a
  scratch `$NEXUS10_HOME`. Real-provider calls and anything that spends money need the user's approval first.
- CI is deferred (user, 2026-11-04). Do not work on it unless asked.

When an item lands: tick it in its file and update the docs it touches. Keep "not verified" honest. Decisions go in
[decisions.md](decisions.md).

## Open work, in suggested order

Re-audited 2026-11-11. New requests from the user on 2026-11-11 are marked **new**.

| # | File | State | Next step |
| --- | --- | --- | --- |
| 81 | [Where real sessions stop or lose time](81-session-outcomes.md) | **Research and planning** (2026-12-12): outcomes across 4,474 turns; distinguish post-stream stalls, quota failures, polling and recovery | Add three synthetic cases to 75; prioritize stream diagnosis and 74's wait/cursor work |
| 75 | [Harness research and evaluation roadmap — start here](75-harness-lab.md) | **Planning** (2026-12-12): offline experiments, source comparisons and proposed outcome tests for 75–80 | Freeze six paired cases and negative controls before tuning |
| 76 | [Model compatibility and tool selection](76-model-contracts.md) | **Planning**: three wire formats, measured schema costs, stable profiles and local endpoints | Read-only compatibility report, then synthetic stream conformance |
| 77 | [Task continuity and evidence](77-task-continuity.md) | **Planning**: read coverage experiment, verification, handoff and delegation | Coordinate contiguous paging with 74; prove restart and steering before fan-out |
| 78 | [Interaction quality](78-interaction-quality.md) | **Planning**: seeded TUI findings, first session, steering, review, accessibility and performance | Capture paired Rune/TUI baselines and test three journeys |
| 79 | [Trust and recovery](79-trust-and-recovery.md) | **Planning**: permission boundaries, containment and uncertain effects | Audit dispatch and crash cases; no change to defaults |
| 80 | [Workload trials](80-workload-trials.md) | **Planning**: coding, research, analysis, browser, voice, automation, remote and extension trials | Start with disposable repository, sources and local app |
| 74 | [Tool improvements from session history](74-tool-usage-improvements.md) | **Planning** (2026-12-10): from an analysis of ~88,900 tool calls; honest read clipping, retained bash output and cargo-noise collapse, waiting and incremental `bash_output`, near-miss context for edit/patch, `/tmp` writes, smaller images, clearer web/browser errors, no duplicate `AGENTS.md` | User decisions (image size, `/tmp`, defaults), then Batch 1 |
| 73 | [Share `code` data between root and sub agents](73-code-shared-tree-data.md) | **Planning, decisions taken** (user, 2026-12-10): a child's kernel starts as a copy of the parent's snapshot taken at launch; an in-memory store for the session tree via `share`/`shared` (16 MB cap); published names in the child's report; explicit `kernel_id` sharing kept | Steps 1–5; coordinate `kernels.py` with 72 |
| 72 | [Better use of the `code` tool](72-code-tool-usage.md) | **Implemented**; full gate has unrelated Rune failures (user accepted landing, 2026-12-10) | Rerun the usage report after 2026-12-24 |
| 71 | [Core loop and store-lock stalls](71-core-loop-stalls.md) | **In progress**: expiry foreign-key index, bounded batches, terminal collection, scheduled archive and prompt publication | Finish the loop-side writer-lock audit and migrate hot calls; diagnose the intermittent slow context request |
| 70 | [Sub agents survive a handoff](70-subagents-across-handoff.md) | **Planning, decisions taken** (user, 2026-12-08): from the OpenCode comparison; a Core-written sub agent roster in the handoff message, the continuation inherits the children and their reports, report routes made durable | Confirm roster size (§6.4), then steps 1–6 |
| 69 | [Composable Nexus (Nexus Prime)](69-composable-split.md) | **Done, merged to `main`** (user, 2026-12-08): components extracted with history into public repos and composed as submodules; shared crates by Cargo git rev; `nexus components status\|link\|unlink`; `browser.engine` selectable | Port later pre-split branches; Rune Linux build, Rune/NSH interface pin decisions, CI `nsh` job, `rune_build_web` clone, queued nexus-tui Actions, crates.io decision |
| 68 | [Three browser modes, shared control, Agentation-style comments](68-browser-modes.md) | **Planning, decisions taken** (user, 2026-12-07): shown / background Nexus browser (pages start hidden), user's own Chromium browser chosen in Settings (`browser: "user"`), no control handover (soft yield), native comment mode with an Agentation-style toolbar | Step 1 with the current Rune-tab work, then steps 2 → 3 → 4 |
| 67 | [CEF browser engine, launched by Core](67-cef-browser.md) | **In progress**: steps 1–6 done on macOS (2026-12-07), step 8 (selectable `browser.engine`) done 2026-12-08. The CEF engine (own repo `nexus-browser-engine`, v0.1.3, installed by `install.sh`) is Nexus Browser through a token-gated CDP gateway; live Rune pane; `nexus-rune --browser-window` opens by itself for TUI users; point and comment is native in the viewer. Chrome for Testing stays a selectable engine; retiring it is withdrawn | Next: step 7 (Linux and Windows engine builds, displayless mode, native `nexus-rune` there); real-hardware checks (IME, voice, Intel Mac, two displays, sleep/wake) |
| 66 | [Ghostty terminal engine for Rune (and the TUI)](66-ghostty-terminal.md) | **Done** (user, 2026-12-07): both clients use `nexus-vt`/libghostty-vt; `vt100` is gone; `nexus check` covers the emulator | Follow-ups: user's live vim/htop/less/nexus check, drag auto-scroll past the pane edge, OSC 8 mismatch confirmation, file-reference opening |
| 65 | [Auto model pick for subagent pools](65-auto-model-pick.md) | **Planning** (user decisions 2026-12-05): `auto` (default) / `random` pool pick weighted by provider usage, resets and a preferred ref; low-usage children wrap up and the parent is told | Detailed plan written 2026-12-05 (scoring, auto fallbacks, wrap-up flow, approval-gated reset credits, steps 1–7); Step 1 (usage access + scorer) when approved |
| 64 | [Rune client: replacing NSH](64-rune-client.md) | **Done for the port, device checks open** (decided 2026-12-05): `nexus-rune` backs `nexus web|macos|build|pwa|ios`; TUI + Rune are the peers, NSH is frozen (`nexus nsh …`). Shell, timeline, composer, switcher, Files/Git, pickers, starting card, manifest palette + Settings, send modes, pending inputs, pastes/images, older pages, folded turns, sub-agent cards, diagnostics, nested tab groups/splits, file/diff tabs, session info, notifications, usage, project add/remove, dictation, the phone layout, the PWA and iOS hosts and the default switch are done | Device checks (insets, swipe, share sheet, iOS Core connection); step 7 remainder: the recorder |
| 63 | [Phone PWA experiment](63-pwa-experiment.md) | **Experimental, now served from Rune (2026-12-05)**: `nexus pwa` builds the Rune wasm with the shared host, manifest/service worker and Tailscale; NSH's PWA stays as `nexus nsh pwa` | Rune Web Push works on device once enabled in Settings (user confirmed 2026-12-10) |
| 60 | [Edit by line range, so models stop scripting edits](60-edit-line-ranges.md) | **60.1 wording implemented 2026-12-02**; 60.2 line-range `edit` is **planning only** | User answers the open questions in §5 and approves 60.2 |
| 58 | [Projects on another machine over SSH](58-ssh-remote-projects.md) | **Planning only** (revised with the user 2026-12-11): full Nexus on the remote, sessions there, proxied by the local Core; automatic setup that adopts an existing Nexus; connect on demand; one generic relay; credential leases; queued messages while disconnected; `+` asks Local or Remote; cable icon. All questions answered | User approves starting milestone A |
| 57 | [Phone overhaul](57-phone-overhaul.md) | **Not scheduled; date to be set later** (user, 2026-11-28). Collects what the phone still lacks (automations, notifications) | The user dates and scopes it |
| 54 | [Standalone audio recorder](54-standalone-recorder.md) | **paused 2026-11-27 at user request**; partial Core and client implementation is uncommitted, no milestone is ticked, and the shared native spool extraction is unfinished and currently fails to compile | See the handoff in §8: finish/review the shared spool, fix NSH cross-tab recovery races, integrate native persistence, then run paired and consented real-hardware checks |
| 27 | [Manager inspector](27-manager-inspector.md) | **new** | Design pass, then Core inspect endpoint |
| 5 | [Mobile client and the NSH look](05-mobile-and-design.md) | 5.1 implemented, unverified on device; 5.2 mobile redesign and 5.3 web/macOS look **new** | Answer the open questions in 5.2; audit screenshots for 5.3 |
| 9 | [Backlog carried over](09-backlog.md) | Not scheduled | Pull an area into its own file when started |

Outstanding verification from completed plans (files removed 2026-12-05; full detail in git history):

- **61 Customize agents:** user tries it after `nexus restart`.
- **62 Nexus Chromium:** real-hardware checks: headed window screenshots, the user's real Chrome via remote debugging
  (Chrome 158's `/json/version` 404 and unread `DevToolsActivePort` are unresolved), window placement beside Nexus,
  Linux/Windows.
- **52 Onboarding:** NSH's Web search step (query, start, Retry), a real sign-in and real model pick from the tour,
  light/narrow NSH windows, and a real first image download.

Archived plans and their outstanding verification are in git history. Archiving does not certify unchecked work complete.

**Still being discussed:** [planning/](planning/README.md) holds ideas that are not yet plans (not numbered, not scheduled).
Today: the `nexus.santa.build` install script and docs site, [multiplayer](planning/multiplayer.md) (voice, and sharing a session or project), and the [NSH restart input-response fix](planning/nsh-restart-inputs.md).

Section 7 of the old plan (the backlog overview) is now the top of [09-backlog.md](09-backlog.md). The GPUI host spike
(removed 2026-12-08) is recorded in [decisions.md](decisions.md).
