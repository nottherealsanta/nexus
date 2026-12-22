# 24 — Release 0.24.0: UI fixes, phone revamp, README, new video

**Released** as `v0.24.0` (2026-12-21). Remaining work moved to 0.25 on 2026-12-22: the video (now a demo video,
[25/11](../25-release/11-demo-video.md)) and the open device checks from 05 and 11
([25/12](../25-release/12-carried-checks.md)).

Replaces the old single file `plans/24_release_and_video.md` (rewritten 2026-12-20 from the user's voice request).
Each numbered file is one task an agent can take on its own. This README says **what order they go in and which can
run at the same time**. Update the status table when a step lands.

## State at the rewrite (2026-12-20)

- Design passes 1 and 2 are done and pinned (Prime `3ee4b7a8`, `0bc7ba39`, `9e233148`).
- Every submodule pin equals its `origin/main`, except `nexus-voice` (pinned at `1faf106` on purpose to match the
  clients' Cargo revs, `3160a3c0`; origin is `200d0e5`, the iOS audio work). Leave it.
- Worktrees: all deleted. The last one, `~/repos/wt/rune-pv-check` (clean, its commit `5623871` is on nexus-rune
  branch `phonevoice`), was removed with the scratch dirs `~/repos/wt/{p90-shots,p90-tasks,splash-captures}`.
  No Prime or component worktree remains. Unrelated repos (`~/repos/nexus-full-duplex` and its two worktrees,
  `nexus-wake`, `nexus-browser-engine`) were not touched.
- Unmerged branches kept, not deleted (branches are never deleted by agents): Prime `lfm-livekit-turn`; nexus-rune
  `phonevoice`, `ios-voice-rune` (phone voice, stopped by the user — do not resume unless asked), `audio-gap-probe`,
  `popups-overlay`; many old nexus-tui branches that `git cherry` still lists (rebased/squashed duplicates of work
  already on main). Ask the user before deleting any of them.
- Old homepage video: everything removed (`homepage/video/` code and the local final render). The homepage still
  embeds the published YouTube video until the new one replaces it. `~/nexus-film-v2` (script + VO round 1 from
  earlier today, outside the repo) is left on disk; step 09 starts from scratch unless the user says to reuse it.
- `lfm-voice/` and Core's `manager.mode = "lfm"` were removed together (step 01, 2026-12-20).
- A full green `scripts/nexus check` was confirmed on `bad3126d` (step 00, 2026-12-20, 769 s, exit 0, no fixes or
  flakes).

## Steps

| # | File | What | Depends on | State |
| --- | --- | --- | --- | --- |
| 00 | [00-baseline-check.md](00-baseline-check.md) | Green `nexus check` on main before UI work | — | Done (`bad3126d`, 2026-12-20) |
| 01 | [01-remove-lfm-voice.md](01-remove-lfm-voice.md) | Delete `lfm-voice/` and Core's `lfm` Manager mode | — | Done (2026-12-20) |
| 02 | [02-timeline-rail.md](02-timeline-rail.md) | Turn dots beside the scrollbar, hover-only line scrollbar; drop the tool-group `· ✕ N failed` badge (Rune + TUI) | 00 | Done (`97ea704`, `adc38d4`, `2d662c2`, 2026-12-20) |
| 03 | [03-resource-popovers.md](03-resource-popovers.md) | Subagents move from the right sidebar to a location-line chip like tabs/shells; all resource popovers wider and more readable; slash/file suggestions without animation; drop the root-agent row from the left Subagents section (Rune + TUI) | 00 | Done (`6c50ed5`, `7ca4c08`, `acfd446`, 2026-12-20); follow-up 2026-12-21: TUI root row really removed (`e697cae`), popover without parent row and `working/total` count (`98088f9`, `a9a6c97`) |
| 04 | [04-kernel-details.md](04-kernel-details.md) | Clicking a kernel shows its information (Rune + TUI) | 03 | Done (`7ca4c08`, `acfd446`, Core `last_used_at`, 2026-12-20) |
| 05 | [05-phone-revamp.md](05-phone-revamp.md) | Phone UI catches up with desktop Rune; Manager dot-field animation on phone | 00 | Done (`0854bf5`, 2026-12-20); real-device check moved to 25/12 |
| 06 | [06-integration.md](06-integration.md) | Merge, pins, both suites, `nexus check`, paired screenshots, design review | 01–05, 11–20 | Done for 01–05, 11–20 (2026-12-21; gate `9e071a42`; fixes nexus-tui `e697cae`, `a9a6c97`, nexus-rune `3029bf6`, `98088f9`; screenshot review waived). Re-run the gate once 21 lands |
| 07 | [07-release.md](07-release.md) | Release 0.24.0 | 06 | Done (2026-12-21): `v0.24.0` at `5d9f4720` (PR #115), all 11 assets, sums verified, Core restarted; includes plan-25 inline-code path links |
| 08 | [08-github-readme.md](08-github-readme.md) | Repo README with screenshots, GIFs and the video | 06 (shots), 09 (video link) | Done (`60aacc50`; video section 2026-12-22) |
| 09 | [09-video.md](09-video.md) | New ~1:30 promo video, from scratch | 06 | Superseded 2026-12-22: moved to 25/11 as a 3–5 min demo video; promo cut v2 (1:39) stays in the README until then, unpublished |
| 10 | — | Dropped 2026-12-20: the macOS "Fill code … From Messages" banner is expected to go with the rune update; 11 checks it | — | Dropped |
| 11 | [11-rune-latest.md](11-rune-latest.md) | Move nexus-rune onto the latest rune framework build (4 583 commits behind) | — | Merged (`ef4ab7b`, nexus-rune `ae9ae45`); iOS build fixed in 05 (`2ca06ce`); AutoFill check moved to 25/12 |
| 12 | [12-new-session-tab-stays.md](12-new-session-tab-stays.md) | A New session tab opens immediately and stays until closed, keeping its model/picks; it sits on the left, not the right end, in an empty project; Show archived toggle at the top of an empty list (Rune + TUI) | 00 | Done (nexus-rune `ca98cc2`, nexus-tui `6b33688`, 2026-12-20) |
| 13 | [13-image-preview-aspect.md](13-image-preview-aspect.md) | Pasted-image Mark up preview never crops odd aspect ratios (Rune + TUI) | 00 | Done (2026-12-20) |
| 14 | [14-subagent-interrupt-queue.md](14-subagent-interrupt-queue.md) | `message_session` gets `mode`: steer / queue / interrupt (interrupt stops a sub agent mid-tool, e.g. long bash) | 00 | Done (`c861b66a`, 2026-12-20) |
| 15 | [15-root-sub-agent-wording.md](15-root-sub-agent-wording.md) | Model-facing prompts and tool text say root agent / sub agent / sub-sub agent, never parent/child | 14 | Done (`7513b10c`, 2026-12-20) |
| 16 | [16-mic-requesting-spinner.md](16-mic-requesting-spinner.md) | Drop the "Requesting microphone access…" overlay in the composer; spinner on the mic after 1 s (Rune + TUI) | 00 | Done (nexus-rune `902df7c`, 2026-12-20) |
| 17 | [17-sidebar-selection-color.md](17-sidebar-selection-color.md) | Selected project tile / session row: a darker gray distinct from borders; user picks from candidates (interface + Rune + TUI) | 00 | Done (`9a5a9ad`, `1a60c8a`, `db638bb`, 2026-12-20) |
| 18 | [18-inline-code-wrap.md](18-inline-code-wrap.md) | Long inline code in replies wraps inside the column instead of running off the edge (Rune; check TUI) | 11 | Done (nexus-rune `a1eb944`, 2026-12-20) |
| 19 | [19-live-subagent-duration.md](19-live-subagent-duration.md) | Sub agent card duration counts up live while it works, instead of sticking (Rune + TUI) | 00 | Done (2026-12-20; nexus-rune `0855671`, nexus-tui `cccc638`) |
| 20 | [20-resizable-sidebars.md](20-resizable-sidebars.md) | Drag to resize the left and right sidebars, widths remembered (Rune only, user-approved 2026-12-20) | 00 | Done (2026-12-20) |
| 21 | [21-btw-interface.md](21-btw-interface.md) | `/btw`: marker tells the model to keep the reply short (Core); better side-question modal, user picks from candidate layouts (Rune + TUI + phone) | 00 | Done (2026-12-21; 21a `70542637`; 21b candidate A, nexus-rune `b123782`, nexus-tui `3b5d08d`, nexus-interface `8016692`) |

```mermaid
flowchart LR
  S00[00 baseline check] --> S02[02 timeline rail]
  S00 --> S03[03 resource popovers] --> S04[04 kernel details]
  S00 --> S05[05 phone revamp]
  S00 --> S12[12 new-session tab stays] --> S06
  S00 --> S13[13 image preview aspect] --> S06
  S00 --> S16[16 mic spinner] --> S06
  S00 --> S17[17 selection colour] --> S06
  S11 --> S18[18 inline code wrap] --> S06
  S00 --> S19[19 live sub agent duration] --> S06
  S00 --> S20[20 resizable sidebars] --> S06
  S00 --> S21[21 btw interface + short replies] --> S06
  S00 --> S14[14 sub agent interrupt/queue] --> S15[15 root/sub agent wording] --> S06
  S01[01 remove lfm-voice]
  S11 --> S06
  S02 --> S06[06 integration]
  S04 --> S06
  S05 --> S06
  S01 --> S06
  S06 --> S07[07 release 0.24.0]
  S06 --> S08[08 GitHub README]
  S06 --> S09[09 video]
  S09 -. video link .-> S08
```

## What can run at the same time

- **Wave A, now:** 00, 01 and 11 together. 11 owns `nexus-rune/Cargo.toml`/`Cargo.lock` and whatever the bump
  breaks; wave-B nexus-rune branches rebase onto it before merging (start them anyway).
  00 and 01: 01 touches only Core/Prime files (`nexus-core/nexus/manager/lfm/`,
  `config.py`, docs, plans), 00 only fixes what fails; if 00's fixes land in Core, 01 rebases.
  (02, 03 and 05 can also start right away if you accept that 00 may later ask them to rebase onto a fix; they
  must not be merged before 00 is green.)
- **Wave B, after 00:** 02, 03, 05, 12, 13, 14, 16, 17, 19 and 20 in parallel (15 after 14, same Core file — same agent is fine), each in its own worktrees and branches. 04 follows 03 (same
  files: `nexus-rune/src/resources_ui.rs`, `resources.rs` and the TUI resource popover); it may be given to the
  same agent as 03 as a second task.
- **After 11:** 18 (inline code wrapping; it may need a rune-kit change — the user picks the route).
- **Added 2026-12-21:** 21 can start now in its own worktrees (21a Core marker first, small; 21b waits for the
  user's pick of a candidate layout). 06 re-runs its gate and screenshots for 21 once it lands.
- **Wave C:** 06 alone (one integration owner) once 01–05 and 11–21 are merged.
- **Wave D:** 07, then 08 and 09 in parallel (08's screenshots/GIFs need only 06; its video embed waits for 09).

## File ownership in wave B (avoid overlaps)

| Step | Owns | Must not touch |
| --- | --- | --- |
| 02 | `nexus-rune/src/timeline_rail.rs` and its call site / scrollbar drawing; the tool-group header in `ui.rs` (~2340–2370) and its TUI counterpart; `nexus-tui/src/render.rs` rail block (~6443–6480) and TUI rail tests; manifest `appearance.turn_rail` / `appearance.scrollbar` rows | resource popovers, phone files |
| 03 / 04 | `nexus-rune/src/resources.rs`, `resources_ui.rs`, the right-sidebar Subagents section in `ui.rs`/`app.rs`/`settings.rs`; composer completion popups (`completion_popup`/`completion_overlay` in `ui.rs`); TUI right-sidebar subagents and location-line resource popovers (`nexus-tui/src/app.rs`, `render.rs` sidebar/popover blocks); manifest `session.subagents`, `session.resources` | rail, phone files |
| 05 | `nexus-rune/src/phone.rs`, `phone_ui.rs`, phone-only code paths; may extract the dot field out of `manager_ui.rs` into a shared function without changing desktop behaviour; `plans/05-mobile-and-design.md`, `plans/57-phone-overhaul.md` | desktop layout, rail, resources, TUI |
| 12 | `nexus-rune/src/new_draft.rs`, draft-tab parts of `layout.rs`/`layout_store.rs`, new-session entry points in `app.rs`; the tab strip placeholder and session-list archive toggle in `ui.rs` (~744–782, 1453–1459); TUI `show_new_session` (`app.rs`) and `app/tabs.rs`/`groups.rs` draft handling | rail, resources, phone, composer popups |
| 13 | `nexus-rune/src/image_edit.rs` (and other full-image preview code it finds); TUI markup view (`render.rs` ~14437) | everything else |
| 16 | `nexus-rune/src/compose.rs` `dictation_status`, the mic button in `ui.rs` (~3507–3514) and their tests; TUI mic indicator if needed | composer popups (03), everything else |
| 17 | new `interactive.sidebar_selected` token in `interface/theme.toml` (+ fallback256); the selected fill of the project tile (`ui.rs` ~587) and session/subagent rows (~886, ~1019–1034) and their TUI counterparts | other `row_selected` uses |
| 19 | sub agent card meta in `nexus-rune/src/rows.rs` (~740–760) and its view/tick (`ui.rs` ~2090–2130, `phone_ui.rs` ~744); TUI sub agent card duration | 05's phone layout work (touch only the duration value there) |
| 20 | `LEFT_W`/`RIGHT_W` and `right_docked()` in `nexus-rune/src/ui.rs` (~47–59) and their uses, new sidebar drag handles, width persistence in the layout store | sidebar contents (03 owns the Subagents section) |
| 21 | `BTW_MARKER` in `nexus-core/nexus/runtime.py` and its tests; `nexus-rune/src/btw.rs` (+ the btw path in `phone_ui.rs`); `nexus-tui/src/btw.rs` and the btw modal in `render.rs`; btw docs paragraphs and scenario | other dialogs, composer, timeline rendering (reuse only) |
| 14 → 15 | `nexus-core/nexus/runtime.py` (`message_session` definition and `_message_child`, interrupt path; then model-facing strings), `nexus-core/nexus/builtin_agents/*.md`, Core tests, `docs/` subagent pages; client label tweaks only if 14 needs them | client layout, rail, resources, phone |

`interface/manifest.toml` is shared: each step commits its own rows in `nexus-interface` and rebases on conflict.
TUI `render.rs` is shared by 02 and 03 in different regions; whoever merges second rebases.

## Rules for every step

- TUI and Rune change together (AGENTS.md, `.agents/skills/nexus-ui-parity/SKILL.md`). Phone (05) is Rune only.
  A client-specific difference needs the user's approval and a porting-ledger row.
- Components first: commit and push in the component repo (`origin/main`), then bump the pin in Prime. Never leave
  finished work on a branch; delete your worktree when merged.
- Verify with the screenshot skills (`nexus-tui-screenshots`, Rune `--snap`, `nexus-nsh-web-screenshots` is NSH
  only), never ad-hoc Playwright. Scratch `NEXUS10_HOME` under `/private/tmp`, never `~/.nexus`.
- Return proof: commit hashes, diff stat, exact commands with output, before/after screenshots per acceptance item.
- Update this table and the step file when a step lands.
