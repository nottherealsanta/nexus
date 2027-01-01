# Nexus plans

One file per piece of work. Current behavior is in [docs/README.md](../docs/README.md); deliberate changes from old
Nexus are in the [porting ledger](../docs/porting-ledger.md). Older plan history is in git.

## Rules every item keeps

- Keep the visible, ordered context timeline (rules and the external worker exception are in
  `AGENTS.md`); deletion and clipping are announced.
- Rune is the preferred client and the TUI keeps its current capabilities (user, 2026-12-22). New capabilities are Rune
  only, with a ledger row; a change to something the TUI already does lands in both in the same change
  ([client rule](25-release/README.md#client-rule-user-2026-12-22),
  [parity skill](../.agents/skills/nexus-ui-parity/SKILL.md)). NSH is frozen.
- Mobile is a cut-down client ([05](05-mobile-and-design.md)); desktop surfaces never ship there.
- Real-provider calls and anything that spends money need the user's approval first.
- CI is deferred (user, 2026-11-04). Do not work on it unless asked.

When an item lands: tick it in its file and update the docs it touches. Keep "not verified" honest. Decisions go in
[decisions.md](decisions.md).

## Open work, in suggested order

| # | File | State | Next step |
| --- | --- | --- | --- |
| 26 | [Release 0.26: the Core in Rust](26_release/README.md) | Merged and released `v0.26.0` (2026-12-27) | Daily use for some days ([not verified](26_release/status.md#not-verified)), then remove the Python Core (step 7) |
| 25 | [Release 0.25.0: Nexus as an IDE and Rune UI/UX](25-release/README.md) | Released `v0.25.0` (2026-12-25) | Make GitHub CI green; device checks (12); follow-ups of 19, 23 and 25 |
| 24 | [Release 0.24.0: UI fixes, phone revamp, README, video](24-release/README.md) | Released `v0.24.0` (2026-12-21); remaining work moved to 25 | — |
| 102 | [Tickets: a board for work that outlives a session](102-tickets.md) | On `main` (2027-01-01), not released | A week of real use, then keep or stop (≥ 2027-01-08) before automatic starts or voice |
| 98 | [Nexus on WhatsApp](98-whatsapp.md) | The user's direct chat works on the real account against a separate test Nexus; groups being built on a branch | Use it for some days; finish groups; join the real Nexus only after plan 101 is approved |
| 99 | [Harness reliability: what past sessions lose time to](99-harness-reliability.md) | On `main` (2027-01-01), not released | Use it for a week, then run its "Measure afterwards" queries (≥ 2027-01-08) |
| 100 | [A phone for Nexus](100-phone.md) | Research done, design proposed; nothing approved to build | The user names the tasks and apps, and decides on the kind of phone |
| 101 | [Nexus as one assistant for everything](101-connections.md) | Being designed: many doors (WhatsApp, voice, desktop), named agents, many areas; order of work updated 2027-01-01 | Land 102, 98 groups and 103, then the umbrella reminder (104) |
| 103 | [Named agents in General](103-named-agents.md) | Nex and Annie run on the test Nexus and can ask each other (`feat/named-agents`); General is on Rune's rail (branch) | Make asking safe (step 3), then Knuth on WhatsApp; voice waits for the user |
| 104 | [Routines: an agent tells you what you asked it to watch for](104-routines.md) | Direction agreed, design proposed; built on automations | After 103 step 2: an automation that runs as Annie |
| 97 | [Desktop light mode review](97-light-mode/index.html) | Standalone mockup only; open the HTML locally | Review the macOS and web layouts before implementation |
| 96 | [Turn changes: a diff of what this agent changed in this turn](96-turn-changes.md) | Planning, deferred by the user (2026-12-28) | On the user's go-ahead: step 1, measure how often commands of different sessions overlap |
| 95 | [Phone: the Ledger look, reliability and smoothness](95-phone-ledger-redesign.md) | Landed, not released | The user tries it on the iPhone |
| 94 | [Response speed metrics](94-response-speed-metrics.md) | Core landed; client steps pending | Add live speed and per-request `output_tps` to TUI and Rune together |
| 93 | [Settings design refresh](93-settings-design.md) | First Appearance slice in progress | Validate both clients and review paired screenshots |
| 92 | [Codex: stop paying for the system prompt on every request](92-codex-instructions-cache.md) | Steps 1–3 and 5 landed; live smoke test and step 7 measurement open | Restart Core, run the smoke test, then measure Codex cache gaps (≥ 3 days) |
| 90 | [Rune desktop UX overhaul](90-rune-ux-overhaul.md) | Slices 1–6 landed in both clients | Review paired screenshots and the leading/initials prototypes with the user |
| 89 | [Token efficiency without losing quality](89-token-efficiency.md) | Landed; measuring (absorbs 70) | Re-measure with `scripts/token-usage-report` on a week after 2026-12-19 (≥ 2026-12-27) and compare with §1 |
| 88 | [A full-duplex voice front with its own tools, and the Manager behind it](88-duplex-voice-front.md) | AmphionLive audio integration; two backends chosen | Bind local STT transcripts to delegated voice turns, then verify spoken Manager work and barge-in |
| 87 | [The Manager as one assistant: relevant context, memory, works for anything](87-manager-one-assistant.md) | Planning, decisions taken; starts after 86 | Step 1 (Manager episodes in the idle archive, recap) |
| 86 | [Manager voice: text pipeline or LFM3-Audio, natural interruptions](86-manager-voice-choice.md) | Landed 2026-12-18: T + combo end of turn (TurnSense + Smart Turn) + Trelis | User restarts Core and checks it live (step 7, with 84 step 6); 10d (MaAI + noise classifier) not started |
| 84 | [LFM3 Audio as the Manager's local voice; General rail entry](84-lfm-manager-voice.md) | Superseded (LFM mode removed 2026-12-20) | — |
| 83 | [`nexus-wake`: offline wake word on Core ML](83-wake-word.md) | Phase 6 (wake word in the TUI and Rune) live-tested; gates 1–5 passed | User checks listener handover and no wake during speech; parity screenshots, lint, manifest and CPU checks |
| 82 | [Attach a terminal to a session](82-terminal-session-attach.md) | Planning, open questions | User answers Q1–Q5 |
| 81 | [Where real sessions stop or lose time](81-session-outcomes.md) | Research and planning | Add three synthetic cases to 75; prioritize stream diagnosis and 74's wait/cursor work |
| 75 | [Harness research and evaluation roadmap — start here](75-harness-lab.md) | Planning (covers 75–80) | Freeze six paired cases and negative controls before tuning |
| 76 | [Model compatibility and tool selection](76-model-contracts.md) | Planning | Read-only compatibility report, then synthetic stream conformance |
| 77 | [Task continuity and evidence](77-task-continuity.md) | Planning | Coordinate contiguous paging with 74; prove restart and steering before fan-out |
| 78 | [Interaction quality](78-interaction-quality.md) | Planning | Capture paired Rune/TUI baselines and test three journeys |
| 79 | [Trust and recovery](79-trust-and-recovery.md) | Planning | Audit dispatch and crash cases; no change to defaults |
| 80 | [Workload trials](80-workload-trials.md) | Planning | Start with disposable repository, sources and local app |
| 73 | [Share `code` data between root and sub agents](73-code-shared-tree-data.md) | Planning, decisions taken | Steps 1–5; coordinate `kernels.py` with 72 |
| 71 | [Core loop and store-lock stalls](71-core-loop-stalls.md) | In progress; 2026-12-25 round (retention, session creation, scans) on `main` | Measure on the real Core, then the ordered publish path after 0.25 |
| 68 | [Three browser modes, shared control, Agentation-style comments](68-browser-modes.md) | Planning, decisions taken | Step 1 with the current Rune-tab work, then steps 2 → 3 → 4 |
| 67 | [CEF browser engine, launched by Core](67-cef-browser.md) | In progress: steps 1–6 and 8 done on macOS | Step 7 (Linux and Windows builds); real-hardware checks |
| 65 | [Auto model pick for subagent pools](65-auto-model-pick.md) | Planning, decisions taken | Step 1 (usage access + scorer) when approved |
| 58 | [Projects on another machine over SSH](58-ssh-remote-projects.md) | Planning only; all questions answered | User approves starting milestone A |
| 57 | [Phone overhaul](57-phone-overhaul.md) | Not scheduled | The user dates and scopes it |
| 54 | [Standalone audio recorder](54-standalone-recorder.md) | Paused 2026-11-27; uncommitted partial work that does not compile | Follow the handoff in §8 |
| 27 | [Manager inspector](27-manager-inspector.md) | Not started | Design pass, then Core inspect endpoint |
| 5 | [Mobile client and the NSH look](05-mobile-and-design.md) | 5.1 implemented, unverified on device; 5.2 and 5.3 open | Answer the open questions in 5.2; audit screenshots for 5.3 |
| 9 | [Backlog carried over](09-backlog.md) | Not scheduled | Pull an area into its own file when started |
| 97 | [Manager full tools](97-manager-full-tools.md) | On `main`: ordinary tools, risk gate, spoken confirmation and no permission prompts for the Manager | Verify live |

## Complete

In `plans/complete/`. Moving a plan does not certify unchecked work complete.

| # | File | Follow-ups still open |
| --- | --- | --- |
| 91 | [Cascade Manager voice: Core STT/TTS with MiniCPM5 on hamming](complete/91-cascade-manager-voice.md) | Slow turns to first audio not re-measured end to end with MiniCPM5; planned latency mitigations |
| 85 | [LFM handles simple Manager actions locally (tier 1)](complete/85-lfm-tier1-manager.md) | Real-Luna check of two mishearings skipped (no scratch-home Copilot credential; user accepts mishearings going to Luna); 4 pre-existing `nexus check` failures (launcher and background-bash tests) |
| 74 | [Tool improvements from session history](complete/74-tool-usage-improvements.md) | Rerun `scripts/tool-usage-report` after 2026-12-26 and compare; item 9 (reread suppression) deferred by the user, now tracked in [89](89-token-efficiency.md) §7; full gate stopped at pre-existing TUI `cargo fmt` differences |
| 72 | [Better use of the `code` tool](complete/72-code-tool-usage.md) | Rerun `scripts/code-usage-report` after 2026-12-24 |
| 69 | [Composable Nexus (Nexus Prime)](complete/69-composable-split.md) | §3: Rune Linux build, CI `nsh` job, `rune_build_web` still clones `references/rune`, flaky phone-list Rune test, crates.io decision |
| 66 | [Ghostty terminal engine](complete/66-ghostty-terminal.md) | User's live vim/htop/less/nexus check; drag auto-scroll past the pane edge; OSC 8 mismatch; file-reference opening |
| 64 | [Rune client: replacing NSH](complete/64-rune-client.md) | Device/hardware checks (insets, swipe, share sheet, iOS Core connection, OS notifications, microphone); sidebar keyboard entry to the project rail; `session.wire_toggle` has no handler; the recorder (plan 54) |
| 63 | [Phone PWA experiment](complete/63-pwa-experiment.md) | None; Rune Web Push confirmed on device 2026-12-10 |
| 60 | [Edit by line range](complete/60-edit-line-ranges.md) | 60.2c live check per model family; 60.3 re-measure shell-edit ratio |

Outstanding verification from removed plans (detail in git history):

- **61 Customize agents:** user tries it after `nexus restart`.
- **62 Nexus Chromium:** real-hardware checks (headed window, the user's real Chrome via remote debugging, window
  placement, Linux/Windows).
- **52 Onboarding:** NSH's Web search step, a real sign-in and model pick from the tour, light/narrow NSH windows, a
  real first image download.

**Still being discussed:** [planning/](planning/README.md) holds ideas that are not yet plans: the
`nexus.santa.build` install script and docs site, [multiplayer](planning/multiplayer.md) and the
[NSH restart input-response fix](planning/nsh-restart-inputs.md).
