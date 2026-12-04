# Nexus plans

The plan used to be a single `PLAN.md` at the repo root. Since 2026-11-11 it is this folder: one file per piece of
work; `PLAN.md` was removed. The plan before 2026-11-06 is kept whole in
[docs/archive/PLAN-2026-11-06.md](../docs/archive/PLAN-2026-11-06.md). **Section numbers quoted by older docs and code
comments ("PLAN.md 8.2", "14.1") refer to that file.** Section numbers below (1–40) are the ones from the
2026-11-06 plan where they existed, so "section 6" still means external workers (formerly ZMX). Current behavior is in
[docs/README.md](../docs/README.md); deliberate changes from old Nexus are in the
[porting ledger](../docs/porting-ledger.md).

## Rules every item keeps

- Preserve the visible, ordered context timeline: everything the model receives is shown in order, the UI shows nothing
  the model does not have, wire events are delivered live, deletion and clipping are announced. Exceptions: the Manager's
  own context ([docs/manager.md](../docs/manager.md)) and external worker children ([zmx-design.md](zmx-design.md) section 4.3).
- **The TUI (Rust) and NSH (web/desktop) are separate, maintained peers** with a similar design and the same functions.
  The TUI is the reference and NSH always mimics every TUI function; a UI change lands in both in the same change
  ([.agents/skills/nexus-ui-parity/SKILL.md](../.agents/skills/nexus-ui-parity/SKILL.md)). A difference needs the user's
  approval and a ledger row. (Decided 2026-11-06: the plan to retire `nexus-tui` for the NSH terminal backend is dropped.)
- **Mobile is a cut-down client** ([05](05-mobile-and-design.md)). Desktop surfaces never ship there.
- Task tools act on the workspace; changes to Nexus state belong to the control plane.
- State is in `~/.nexus` after `nexus migrate`. Never run it against the real home from an agent session; tests use a
  scratch `$NEXUS10_HOME`. Real-provider calls and anything that spends money need the user's approval first.
- CI is deferred (user, 2026-11-04). Do not work on it unless asked.

When an item lands: tick it in its file, add a one-line record to [landed.md](landed.md), and update the docs it
touches. When a whole file is done, move it to [done/](done/). Keep "not verified" honest. Decisions go in
[decisions.md](decisions.md).

## Open work, in suggested order

Re-audited 2026-11-11. New requests from the user on 2026-11-11 are marked **new**.

| # | File | State | Next step |
| --- | --- | --- | --- |
| 63 | [Phone PWA experiment](63-pwa-experiment.md) | **Experimental build 2026-12-04**: `NEXUS_PWA=1` phone shell, manifest/service worker, Core Web Push and `nexus pwa` over Tailscale | Try on a real iPhone; decide whether it becomes supported, then record the client differences |
| 62 | [Nexus Chromium, the Nexus extension and per-session Chrome](62-nexus-browser.md) | **Implemented 2026-12-03** (62.1–62.6, Core, extension, TUI/NSH); supersedes 9.21's frame-stream direction | Real-hardware checks: headed window screenshots, your real Chrome via remote debugging, window placement beside Nexus, Linux/Windows; then move to done/ |
| 61 | [Customize a built-in agent from Settings](61-customize-agents.md) | **Implemented 2026-12-03**: copy a built-in into `~/.nexus/agents` only on Customize; one-time startup cleanup of old copies; Settings → Agents in TUI and NSH | User tries it after `nexus restart`; then move to done/ |
| 60 | [Edit by line range, so models stop scripting edits](60-edit-line-ranges.md) | **60.1 wording implemented 2026-12-02**; 60.2 line-range `edit` is **planning only** | User answers the open questions in §5 and approves 60.2 |
| 58 | [Projects on another machine over SSH](58-ssh-remote-projects.md) | **Planning only** (user, 2026-11-30): remote Core over SSH, proxied by the local Core; credentials stay local | User answers the open questions in §9 and approves the plan |
| 57 | [Phone overhaul](57-phone-overhaul.md) | **Not scheduled; date to be set later** (user, 2026-11-28). Collects what the phone still lacks (automations, notifications) | The user dates and scopes it |
| 54 | [Standalone audio recorder](54-standalone-recorder.md) | **paused 2026-11-27 at user request**; partial Core and client implementation is uncommitted, no milestone is ticked, and the shared native spool extraction is unfinished and currently fails to compile | See the handoff in §8: finish/review the shared spool, fix NSH cross-tab recovery races, integrate native persistence, then run paired and consented real-hardware checks |
| 52 | [First-run onboarding](52-onboarding.md) | **landed 2026-11-23**; Web search step added to desktop onboarding 2026-11-24 (TUI implemented, NSH pending) | Wire NSH's search step; user tries it on a fresh home; real sign-in from the tour unverified |
| 27 | [Manager inspector](27-manager-inspector.md) | **new** | Design pass, then Core inspect endpoint |
| 5 | [Mobile client and the NSH look](05-mobile-and-design.md) | 5.1 implemented, unverified on device; 5.2 mobile redesign and 5.3 web/macOS look **new** | Answer the open questions in 5.2; audit screenshots for 5.3 |
| 9 | [Backlog carried over](09-backlog.md) | Not scheduled | Pull an area into its own file when started |

Archived at user request (2026-12-02): [55 Claude direct](done/55-claude-direct.md), [6 external workers](done/06-zmx.md), [49 Markdown links](done/49-markdown-links.md), [50 Core performance](done/50-rust-core.md), [43 ghostty-web](done/43-ghostty-web-terminal.md), [37 /continue feedback](done/37-continue-feedback.md), and [34 network errors](done/34-network-errors-no-fallback.md). These plans retain their unchecked work and unverified checks; moving them does not certify those items complete.

Also archived as implemented: [59 orchestration limits](done/59-orchestration-limits.md), [56 automations](done/56-automations.md), [51 Firecrawl](done/51-firecrawl.md), [48 context header](done/48-context-header-modes.md), [46 adaptive orchestration](done/46-adaptive-orchestration.md), [44 session review tooling](done/44-session-review-tooling.md), [28 Manager indicator](done/28-manager-indicator.md), [10 fork](done/10-fork.md), and [24 harness audit](done/24-harness-audit.md). Verification and observation still outstanding are recorded in those plans. Firecrawl’s external release assets and real installation remain unverified.

Done: [39 worktree header](done/39-single-session-worktree-header.md), [45 tabs and splits](done/45-tabs-and-splits.md), [26 launch splash](done/26-launch-splash.md), [47 questions in the composer slot](done/47-question-in-composer.md), [4 tests and lints](done/04-tests.md), [8 provider usage table](done/08-provider-usage-table.md),
[53 question choice UX](done/53-question-choice-ux.md),
[22 remove `/continuation`](done/22-remove-continuation.md), [25 interrupt and send](done/25-interrupt-and-send.md), [33 right-sidebar Git removed](done/33-remove-git-from-right-sidebar.md), [29 session commands](done/29-session-commands.md),
[30 questions](done/30-questions.md), [31 pending queue actions](done/31-pending-row-actions.md), [40 Git tab summary](done/40-git-tab-summary.md), [41 terminal separation](done/41-terminal-user-only.md),
[32 worktree indicator](done/32-worktree-indicator.md), [35 timeline notice rows](done/35-timeline-notice-rows.md),
[1 release](done/01-release.md), [2 terminal](done/02-terminal.md), [3 Manager](done/03-manager.md),
[21 session status](done/21-session-status.md), [23 `/btw`](done/23-btw.md), [42 `/btw` parity](done/42-btw-modal-parity.md), [36 shared Rust builds](done/36-shared-rust-builds.md), [38 Ctrl+V text](done/38-ctrl-v-text.md) (11-11; each keeps its unscheduled
hardware/approval-only checks).
Physical phone/touch was not verified.
Plans 40 and 41 lack paired screenshots; plan 41's inspector job lane is tracked in [backlog 9.18](09-backlog.md).

**Still being discussed:** [planning/](planning/README.md) holds ideas that are not yet plans (not numbered, not scheduled).
Today: the `nexus.santa.build` install script and docs site, [multiplayer](planning/multiplayer.md) (voice, and sharing a session or project), and the [NSH restart input-response fix](planning/nsh-restart-inputs.md).

Section 7 of the old plan (the backlog overview) is now the top of [09-backlog.md](09-backlog.md). The GPUI host spike
is in [decisions.md](decisions.md).

## Working tree on 2026-11-11

When this folder was made, another session had uncommitted work in the tree (terminal toggle: Core `terminal_api.py`,
TUI keys/layout/render, NSH header, manifest; `reports/terminal-toggle-2026-11-11/`). Its PLAN.md line ("Scout tool
budget") was carried into [landed.md](landed.md). That work is not part of this plan's audit.
