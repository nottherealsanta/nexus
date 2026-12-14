# 64 — Rune client: replacing NSH

**State: NSH→Rune parity pass landed (2026-12-06); steps 1–7, 8a (phone layout) and 8b (PWA, iOS, default switch)
done, live-tested against an isolated Core with Copilot (2026-12-05). Real microphone/STT, OS notifications, and
physical phone/iOS hardware checks remain unverified; the matching TUI catch-up landed the same day.** Started
as an experiment: a Nexus client on [Rune](https://github.com/anomalyco/rune) (a GPU-rendered Rust UI framework) with
NSH as the reference. After trying it the user decided that **Nexus moves from NSH to Rune**:

- Rune (`nexus-rune`) now backs `nexus web`, `nexus macos`, `nexus build`, `nexus pwa` and `nexus ios`; the frozen
  NSH client stays reachable as `nexus nsh web|macos|pwa|ios` for reference.
- `nexus dev web` uses Rune's development watcher to rebuild wasm and reload the page; the old NSH development host
  remains available as `nexus nsh dev web`.
- `nexus dev macos` uses Rune's guarded native hot-patching loop, including the shared `interface/` files in its mirror.
- Mobile (the phone PWA and iOS) moves to Rune too, within the mobile scope of plan 05.
- The TUI and Rune are the UI peers (AGENTS.md, the parity skill); `nexus-nsh` is frozen but kept and building.
- Rune desktop and the TUI share a click-only composer context readout with cached-input share and a **More** button, plus **Context** and **Subagents** in the right sidebar. The sidebar labels estimated token counts once per section. The breakdown separates conversation from tool history; child rows show last measured context, retained tool calls and estimated cost. Rune adds a window grid, usage bars and a session ID copy icon; see [layout](../../docs/layout.md#right-sidebar).

## Port order and status

Each step lands in Rune (and the TUI when it is a shared change), with tests and a headless snapshot.

1. **Done 2026-12-05, full Files parity 2026-12-06** (`src/panes.rs`): the session switcher (⌘K or the sidebar's search
   box; fuzzy titles plus `/api/search` message matches, Tab project/global, ↑↓ Enter Esc) in a rune-kit `Dialog`; the
   Files pane (`/api/project/{id}/files`, folders open in place, Git status letters; full context menus, file/folder
   creation, rename/delete, ignored/worktree toggles and watcher lease landed 2026-12-06) and the Git pane
   (`/api/project/{id}/git`: summary, group counts, changes by folder).
2. **Done 2026-12-05** (`src/pickers.rs`): the composer's agent · model · effort open inline pickers over the
   composer (fuzzy filter, ↑↓ Enter Esc, the model's ref/context/efforts under the list); a choice changes the open
   session from its next call (`POST …/model`, `POST …/agent`, `PATCH` effort) or the new-session draft, which
   `POST /api/session` sends and which starts from `/api/model/last`; Shift+Tab cycles the agent. A started session
   opens with its starting-context card (system prompt, instruction file, tools, skills, MCP, ~tokens and share of
   the window; each line opens its text).
3. **Done 2026-12-05** (`src/commands.rs`, `src/settings.rs`): Rune embeds `interface/manifest.toml`. The palette
   (⌘P) lists every `palette` command with its key, runs the ids Rune implements and shows the others disabled with
   the manifest's reason (or "Not in the Rune client yet"); `when` terms Rune can tell are evaluated. Global keys come
   from the manifest's `nsh` column; Esc follows the escape chain (overlays, Settings, interrupt). Settings (rail
   icon, ⌘,) draws the manifest's rail, sections, notes and rows; core rows read and `PATCH /api/config`, the
   Providers/Agents/MCP pages list Core's state, Keybindings lists the keymap. Rename, archive, delete (confirm),
   continue, copy id, project status/move and timeline detail (low/medium/high) run from the palette.
   Rune also matches the TUI's archived-session warning on send and explicit Unarchive (2026-12-14).
   `check_manifest.py` scans `nexus-rune/src` for `[strings]` use.
4. **Done 2026-12-05** (`src/compose.rs`): Enter sends (steers while busy), Tab queues and Alt+Enter interrupts and
   sends while busy; the pending stack over the composer (`GET …/input`, refreshed on `input.*` events) with edit
   (restores the draft), move up/down, steer now, remove and Send next when held; slash completion from the
   manifest's `slash` names (↑↓, Tab completes, Enter runs the highlighted command before normal send handling;
   `/search`, `/model`, `/rename` take an argument);
   pastes of 500+ characters collapse to `[Pasted ~N tokens]` markers sent as `pastes`; pasted images and (native)
   dropped image files are sent as `images`, other dropped files insert `@path`; user bands show paste chips and
   image thumbnails. User and tool-result images load from Core artifacts and open in a larger preview.
5. **Done 2026-12-05** (`src/rows.rs`): "Load older messages" (`GET …/message?before=&turns=1`, also
   `turn.load_older`); user turns fold to one band (tools · duration · status glyph) and back, plus
   `turn.fold_all_but_last` / `turn.unfold_all`; `session` and `message_session` calls are sub-agent cards (state,
   agent colour, title, model/duration or failure, `open ↗`), a child session opens with "Back to <parent>"
   (`nav.back`, `nav.root`); diagnostics from turn summaries (errors with HTTP status, recoveries) and the live
   `session.error`; tool output keeps its last 30 lines with show all, and a `raw` view of arguments and output;
   Mermaid fences render (rune-kit `mermaid`).
6. **Done 2026-12-05** (`src/layout.rs`): tab groups with their own strips; `⋯` and the palette split right or
   down, move tabs between groups, focus and close groups, and a nested row/column layout tree with draggable
   dividers (updated 2026-12-05: NSH's arbitrary nesting, no four-group or single-direction limit); file tabs (read-only, line numbers, Markdown preview/source) from the Files pane, diff tabs
   (staged and unstaged) from the Git pane, whose rows also stage/unstage; a session in a group that is not focused
   shows its own live timeline. Subagent navigation is scoped to the group, including when the same root tab is split
   (2026-12-10). The right sidebar's Session info (status, agent, model, directory, turns and calls,
   tools used, children, token totals, context in use). Desktop layouts persist per project/worktree in `src/layout_store.rs`,
   with restored session tabs and asynchronous file/terminal reconciliation. Unsaved file tabs are carried into the
   newly selected layout (and keep the project/worktree root they were read from). Header: Record, `● N` notifications (a list of finished and
   waiting sessions, mark all read) and Manager (state from `GET /api/manager`; opens its typed dropdown).
7. **Done 2026-12-06**: the provider usage popup (`GET /api/usage`: plan, per-window bars, reset countdowns,
   reserve, reset credits, notes, errors, Refresh via `POST /api/usage` and `r`, Escape to close; the same row
   filtering, empty and unavailable states, snapshot age) in `src/usage_ui.rs`; `project.add` asks Core to open the
   native folder picker on its host (`POST /api/project/pick`, shared with the TUI; `Tx::open_folder` is refused on
   web), falling back to a typed-path dialog when Core has no picker, then `POST /api/project`;
   `project.remove` confirms and `DELETE`s; project order already moves from the palette
   (`POST /api/project/{id}/move`). **Dictation** (`src/voice.rs`, `voice.dictate`, the composer's mic): the first
   press records 48 kHz mono through `rune-media`, and while recording it shows partial transcripts about every
   0.4 s of new audio at the cursor where recording began. The second press makes a 16 kHz PCM16 WAV and posts
   it to `/api/voice/transcribe`; the final text is committed into the composer and the preview clears. Partial
   requests are single-flight and `voice_busy` is skipped. Esc stops recording and keeps the final text in the draft;
   before the first preview, an empty composer shows static `Listening…` instead of animated dots (2026-12-07).
   **Not done in this step: the recorder** (plan 54: capture lease, chunked PCM upload, durable
   transcript, recovery) — a separate, large feature. A first building block, `src/recorder.rs`, ports the
   TUI's continuous 16 kHz resampler with block-boundary tests; it is not wired to capture or the UI.
8. **8a and 8b done 2026-12-05** (the phone layout `src/phone.rs` rules and state, `src/phone_ui.rs` view; the
   PWA and iOS hosts, the default switch). The phone layout is chosen by `phone::phone_layout`: an iPhone in any
   orientation, any window narrower than 600 logical px, or a web page whose primary pointer is coarse/touch and
   whose shorter viewport side is under 600 (a landscape phone). An iPad is desktop, as NSH decides by idiom (the
   host asks `UIDevice.userInterfaceIdiom` on iOS). Desktop windows are unchanged. A window narrower than 600 px
   draws the cut-down phone client of plan 05's mobile scope instead of the desktop shell.
   - **PWA host:** `nexus pwa` builds the Rune wasm into `nexus-rune/dist-pwa/`, adds Nexus's manifest, icons,
     iOS standalone meta tags and a shell-only service worker (`nexus-rune/scripts/pwa-assets.mjs`; `/api/*` is
     never cached), and serves it through the shared `nexus-nsh/scripts/serve.mjs --pwa` host over Tailscale.
   - **iOS host:** `nexus ios` uses Rune's `scripts/ios-app` to bundle the same binary for the simulator and a
     device, patches ATS/local-network/Info.plist keys before signing, and bundles a `nexus-core.json` address
     (simulator: this Mac's daemon URL; device: Tailscale/LAN; `--core`/`NEXUS_RUNE_CORE` override). `net.rs` reads
     `NEXUS_URL`, then that bundle file, then `Documents/nexus-core.json` on iOS (no `daemon.json` there). It
     installs and launches on a simulator when a runtime exists. Dictation reports unavailable on iOS (rune-media
     has no iOS audio input wired).
   - **Defaults:** `nexus web|macos|build|pwa|ios` now run Rune; `nexus nsh web|macos|pwa|ios|build` keeps the
     frozen NSH client reachable, and `nexus rune …` stays an alias.
   - The three tabs, Back and a left-edge swipe, Sessions sections with Allow once and subagent counts, the reduced
     timeline with tool-group summary rows and subagent cards, compact approval/question cards, the phone composer
     (Return = newline, long-press Send, three-letter agent, effort short), the read-only Files browser and viewer,
     the typed Manager tab (opening it starts nothing) and the manifest's mobile Settings as pushed pages are as
     described below for 8a.
   - Three tabs only (Sessions, Manager, Settings), hidden in a conversation, whose Back returns (a subagent goes
     back to its parent); a left-edge swipe (`on_edge_drag`, `swipe_back`) goes back too; the Sessions tab carries a
     waiting count.
   - Sessions: Needs you / Running / Recent, a project chip (a project or all projects) and a title search, `+` for a
     new session; a Needs-you row shows the asked command with Open and Allow once; a root's row counts its
     subagents.
   - Conversation: a header with the status (Working with its timer, Waiting on you), the project or "Subagent of
     <parent>", Back and Files; only user messages, agent replies, one always-collapsed summary row per tool group
     (running/waiting/done, counts, `+N −M`), subagent cards that open the child, error diagnostics and "Load older";
     a compact approval card (Deny, Always allow, Allow once; the composer's text is "what to do instead": Deny or
     Send with an approval waiting denies with it as the note), a compact question card and a pill when another
     session waits.
   - Composer: Return inserts a newline and only Send sends (no key handler on the phone); a long press on Send while
     the agent works offers Queue / Interrupt and send; agent as its first three letters, model truncated in the
     middle, effort abbreviated, no chevrons; slash completion for mobile-supported manifest slash commands (44 px
     rows); the pickers' rows are 44 px; targets 44 px. No microphone button on the phone composer.
   - Files: a read-only browser of the session's directory (`…/files?path=&session=`, folders, path search, the
     session's changed files marked with a dot from its successful `edit`/`write`/`patch` calls) and a viewer with
     Share: `rune::Share` opens the system sheet with the file itself (iOS `UIActivityViewController`, macOS
     `NSSharingServicePicker`); the web uses `navigator.share` with the text of the file (not the file).
   - Manager: a typed conversation (`GET /api/manager`, the privacy notice with Accept, `POST /api/manager/start`
     with `audio:false` only when the first message is sent, `/say`, `/cancel`, `/stop`; captions and cards (as text
     lists) from `manager.*` events). **Opening the tab only reads `/api/manager`; it never starts the Manager or
     voice** (headless tests assert no `POST /api/manager*`, no connected state, and no Disconnect button on open);
     voice starts only from Connect or the first send. The tab has the braille wave and Connect/Disconnect and
     Mute/Unmute controls. No orb, no debug-session view.
   - Settings: the manifest's `[settings.mobile]` sections as pushed pages with only its rows (Appearance, Providers,
     Voice and speech, Manager, Notifications, About); "Sessions shown" drives the phone's list scope.
   - Desktop surfaces are unreachable on the phone: `phone::desktop_only` (NSH's list) makes the palette and keys say
     "Not available on a phone", and `app.settings` / `manager.header` / `nav.back` run as tab and Back actions.
   - Insets: the view pads with `Cx::safe_area()` and `keyboard_inset()` (`phone::shell_bottom_inset`; the tab bar
     takes the home-indicator inset, a conversation takes the keyboard's or the safe area). 2026-12-10: the home-screen
     PWA no longer adds 44 pt for iOS's form accessory bar (the measured keyboard already includes it; on device it
     left a 44 pt gap under the composer), and the composer card centres its draft (16 pt top padding, 4 pt spacer).
   - **Phone polish done 2026-12-05:** the session row's long-press menu, the conversation's overflow menu, pull
     to refresh on Sessions (top-edge pull), the Manager tab's attention dot, and the bottom sheet's
     `max(safeArea.bottom, 12)` inset. **Phone remainder done 2026-12-05:** the Connect/pairing screen (`src/phone_connect.rs`:
     a `nexus pair` link or address, checked with `GET /api/info`, saved to `Documents/nexus-core.json` on iOS and
     `localStorage` for the PWA, and used by `net.rs`); Web Push (the service worker's `push`/`notificationclick`
     handlers, the PWA Settings control and Core's `/api/push/*`, `src/phone_push.rs`); 44 pt pending-input rows
     (`compose.rs`); `UIImpactFeedbackGenerator`/`navigator.vibrate` haptics; and Dynamic Type from the iOS preferred
     content-size category (`src/phone_device.rs`). **Not done:** a composer microphone. Nothing was verified on a
     device or a real phone browser: safe-area and keyboard insets, the edge swipe (headless scripts have no touch),
     the touch long-press on Send (headless used a secondary press), haptics, Dynamic Type, push delivery and the
     native Core connection are unseen. The iOS and PWA hosts landed in 8b.

## What exists

- `nexus-rune/`: one Rust crate, built natively (macOS window) and to wasm (browser). Rune is pinned to `dev` rev
  `e071ec47` together with its `[patch.crates-io]` list; the toolchain is Rune's (`rust-toolchain.toml`, 1.99.1).
  `references/rune` (gitignored) is a checkout of Rune for its docs and its `scripts/web-build.sh`.
- Modules:
  - `net.rs`: the Core contract NSH and the TUI use: `/api/info`, `/api/snapshot`, `/api/event` with durable
    cursors, backoff and resync; JSON calls plus a binary-body call (`/api/voice/transcribe`). Desktop native reads
    `daemon.json` (token to loopback only); iOS reads `NEXUS_URL`, a bundled `nexus-core.json` (`nexus ios` writes
    it) or `Documents/nexus-core.json`, because it has no `daemon.json`; the web build is same-origin and is served
    by the shared host (`nexus-nsh/scripts/serve.mjs --static`), which adds the token.
  - `model.rs`: the reducer (projects, sessions incl. `parent_call_id`, status, messages, live deltas, turn
    summaries with usage/errors/recovery, approvals, questions, `starting`), with unit tests.
  - `rows.rs`: the timeline rows (user bands, Markdown, activity groups, tool rows, thoughts, sub-agent cards,
    diagnostics, footers, older-page row), pure and tested.
  - `app.rs` (state, sync glue, actions) and `ui.rs` (the view).
  - `panes.rs` (session switcher, Files, Git), `pickers.rs` (composer pickers), `commands.rs` (manifest commands,
    palette, rename/confirm dialogs), `settings.rs`, `compose.rs` (send modes, pending inputs, slash, pastes/images),
    `composer_usage.rs`, `layout.rs` (tab groups and splits), `layout_store.rs`, `voice.rs` (dictation and speech),
    `manager.rs` + `manager_ui.rs` (dropdown, cards, typed call, wave), `manager_live.rs` (GPT-Live audio socket,
    microphone/speaker and PCM16 framing), `browser_ui.rs` (header browser chip), `browser_pane.rs` (live browser tab
    pane), `rail_hover.rs` (project/usage hover cards), `timeline_menu.rs`, `markdown_links.rs`, `scroll_follow.rs`,
    `entry_list.rs`, `inventory.rs`, `context_detail.rs`, `starting_context.rs`, `learn.rs`, `btw.rs`, `automations.rs`,
    `alerts.rs`, `connect_ui.rs`, `retry_notices.rs`, `splash.rs`, `os_notify.rs`, `recorder.rs` + `recorder_ui.rs` +
    `recorder_web_spool.rs`, `fmt.rs` (formats), `icons.rs` + `icons/` (NSH's SVGs, `stroke="currentColor"` so Rune
    tints them).
- The shell, drawn with plain Rune `row`/`col`:
  - top bar (48 px): panel toggle, Sessions/Files/Git tabs, Record, `● N` notifications, Manager, right-panel
    toggle; `window_drag`, after the macOS traffic lights (`titlebar_inset`);
  - project rail (40 px): `position` order without inactive projects, one uppercase letter per project with
    collision colours, the four
    `projectCounts` corners (`*` past nine, a hairline when all are zero), current/active/quiet label colours; a
    click selects the project or toggles the sidebar on the current one; usage, add and settings icons at the foot;
  - sessions sidebar (272 px, current project): New session, Search ⌘K, rows with status slot (◆ / spinner / chat
    icon), `⌥ branch` from `/api/project/{id}/worktrees`, relative time and child count, Show archived;
  - tab strip per group (status, title, ×), `+`, `⋯` (split/move/close); ⌘W, ⌥], ⌥[;
  - timeline: NSH's grouping and footer; user bands with `steer · #n · 09:40` meta and a compact sticky
    header that returns to the user message when clicked; reading column capped at 946 px; rows memoised one by
    one, live deltas rebuild only live rows;
  - composer: NSH's placeholders, agent (agent colour) · model and provider · effort, context use, mic, send or a
    stop square, the mono location line (`~/repos/nexus ⌥ branch`, `Working · 1m 10s`); approvals and questions
    docked above; pending steers and queues reserve space above the composer, while slash and pickers stay
    overlays. Compact selector padding keeps the first
    label aligned with the draft and folder line in both desktop clients. The context readout is smaller and
    optically centred beside the mic and send controls in Rune, and muted on the same row in the TUI;
  - right sidebar (Session info) and the Settings page in the centre column.
- `NEXUS_RUNE_SESSION=<id>` (native) opens a given session first, for headless snapshots.

## Parity pass 2026-12-06

A full NSH→Rune parity pass landed on `main` (through `c5dbb9a2`):

- **Shell & layout:** header Nexus browser chip (`browser_ui.rs`: Show/Hide, Take control/Hand back, Chrome front/revoke,
  compact form) and `browser.download`/`browser.clear`; project rail hover card and usage hover preview
  (`rail_hover.rs`); right sidebar Session info parity (copy id, model source, tools on/off, children running/failed,
  context bar, cost, totals-since, unknown usage); sessions sidebar hover Archive/⋯ (the Project/All projects chips
  and inline title filter added here were removed from Rune on 2026-12-07; scope stays in `sessions.scope_toggle` and
  `appearance.session_scope`); subagent back rail jumping to root; group menu New terminal; tab close
  labels; hidden-group overflow (`layout::collapsed`, `layout.hidden_groups.*`); press active tab to rename;
  Cmd/Ctrl-click a session row to open to the side (not headless-tested); heading meta compaction. **Browser tab pane**
  (`browser_pane.rs`; Rune-only, user-approved: NSH only had a placeholder).
- **Files pane (`panes.rs`):** entry/blank context menus, new file/folder, rename, delete, show ignored, project/worktree
  root toggle, open system/external, reveal, insert `@path`, copy path, open to side, and watcher lease + status. Two
  header buttons are Rune-only, user-approved.
- **Composer & session:** interrupt reclaims pending inputs into the draft; question-waiting send lock; send waits for
  final dictation; failed first message restores draft (text, images, pastes); slash aliases (`/compact` ⇄ `/handoff`,
  `session.handoff`); `session.export`, `session.open_origin`, `session.worktree_info`, `waiting.go_to`; `composer.*`
  commands marked implemented; prompt-start pending tracking.
- **Timeline:** handoff and compacting cards; copy actions (`copy.*`) hover/focus-only (user decision, matches TUI);
  timeline right-click row menu (`timeline_menu.rs`; Rune-only, user-approved); markdown links (`markdown_links.rs`);
  scroll-follow (`scroll_follow.rs`, older-page anchor); per-tool rendering fixes (bash command/exit/duration, edit/write
  diffs, read counts); long user message fold; paste/inline chips open (`text_detail`); clickable notices and Subagent
  done modal; tool waiting/denied states, `· N denied` and `+N −M` group totals; open fork; external-worker sidechain;
  adaptive side-by-side diff ≥1100 px (timeline, Git diff tab, editor Diff); image preview dialog.
- **Skills, MCP & context:** `entry_list.rs`, `inventory.rs`, `context_detail.rs`, `starting_context.rs`, `learn.rs`:
  live `tools/skills/mcp.configure`, `/learn`, MCP empty state, and starting-context worktree line.
- **`/btw` & Automations:** `btw.rs` (hidden read-only side fork) and `automations.rs` (project/all list, details,
  recent checks, pause/resume, run now, edit, delete).
- **Alerts & connection:** toast stack + history + notification detail (`alerts.rs`), connection banners with
  `app.start_daemon`/`app.restart_core`, desktop Connect screen + header Core button (`connect_ui.rs`), session status
  strip, provider retry notices (`retry_notices.rs`), splash (`splash.rs`), OS notifications (`os_notify.rs`,
  `rune-notify`; unverified on hardware), incompatible-Core blocking dialog + `Conn::Incompatible` + header status
  marks, and confirm dialog busy/error state (`confirm_done`). Phone keeps its inline notice (user decision: no phone
  toasts).
- **Smaller parity:** Manager context modal (`manager.context`), composer usage hover card (`composer_usage.rs`),
  dictation speech-model consent + `voice.download/remove_stt/tts`, terminal notice+error together + rename Cancel, sign
  in/out opening Settings › Providers, provider pending sign-in text, and switcher failed dot.
- **Recorder modal (`recorder_ui.rs`):** labelled rows, timestamped transcript, recent page + focus, 8-bar meter, quit
  confirmation, and `app.quit`.
- **TUI catch-up (landed 2026-12-06, merge `7d0ce23f`):** confirm busy/error (spinner, in-dialog error, late replies
  ignored), terminal notice + error banners and rename Cancel, `recorder.delete` on the current recording and
  `recorder.recent` opening a closed recorder; `nexus-tui` tests 1328 passed.

## Still to port (gap list)

- **Table Copy and tab marquee:** implemented in Rune, with the marquee also in the TUI. Rune splits
  assistant Markdown around tables, preserves selection across segments and copies plain TSV; phone omits the
  control as NSH does; prose following a table keeps its paragraph gap. The marquee measures titles using a layout probe, holds for 600 ms, then scrolls at
  60 px/s; the TUI advances in terminal cells. Nested Markdown table containers and broader visual checks
  still need verification.
- **Core session-search snippets** in the sidebar filter: done 2026-12-06 in Rune and the TUI (scope-limited, inline
  `· snippet`, "Search sessions").
- **Sidebar keyboard flow:** entry from the session list to the project rail remains to be wired; focused rail tiles
  now return to the sessions list with Esc or Right.
- **`session.wire_toggle`:** no handler in any client.
- **Device & hardware verification:** OS notifications (`os_notify.rs`, `rune-notify`), real microphone/STT (dictation
  and standalone recorder), speaker/audio playback, real provider/MCP OAuth sign-in, and physical phone/iOS checks
  (safe-area/keyboard insets, edge swipe, touch long-press, haptics, Dynamic Type, Web Push delivery, iOS share sheet,
  native Core connection).
- **Headless test limitation:** headless scripts cannot test modifier-click (Cmd/Ctrl-click a session row to open to
  the side).
- **Test counts at `main` `c5dbb9a2`:** `lib` 248, `headless_smoke` 211, plus `files_smoke`, `skills_smoke`, `btw_smoke`,
  `timeline_smoke`, `browser_pane_smoke`, `recorder_ui_smoke`, `ui_sweep_smoke`, `git_smoke`, `terminal_smoke`,
  `editor_watch_smoke` and `copy_selection` suites green.

## Verified

- **Sidebar search and rail return (2026-12-06):** Rune and the TUI add Core message hits and snippets to the
  inline session filter after a 150 ms debounce, constrained to the selected scope; both ignore stale replies.
  Snippets share the metadata line with the time and child count. Rune's focused project rail returns to
  the sessions list on Esc or Right. Fake-Core and TUI tests cover the search, and Rune's headless test covers both keys.

- **Nested splits 2026-12-05** (`src/layout.rs`, `src/ui.rs`): the groups now live in NSH's row/column tree
  (`Node::Split` with children and ratios, normalized so a split of the same direction merges into its parent), with
  no direction or four-group limit. `layout.split_right` / `layout.split_down` insert beside the focused group,
  `layout.join_right` / `layout.join_down` move its tabs into the neighbour and collapse the split, the focus/move
  keys pick neighbours by geometry, and the group menu mirrors the manifest's split, join, close-tab and close-group
  rows. Edge drops split in any direction because the old single-direction check is gone. Dividers are rune-kit
  `SplitPane` handles with NSH's 200 x 120 minimums, drag resize and keyboard stepping; the n-ary tree is rendered as
  nested two-pane splits so ratios stay per boundary. Terminal tabs, file/diff tabs, the editor and every other
  `layout.groups` consumer keep working. `cargo test`: 90 unit tests (8 layout tree/split/close/collapse/move/drop/
  divider tests) and 56 headless tests (three new drag tests making a nested row/column layout at 1200x800,
  1440x900 and 1000x700, asserting every group rect stays inside the window and every group has a composer); the
  wasm `cargo check --target wasm32-unknown-unknown` is clean. Snapshots (fake Core, inspected):
  `/Users/santa/repos/nexus-wt/splits/nexus-rune/target/snapshots/nested-splits/nested-split-1440.png` and
  `…/nested-split-1000.png`. The split tree sits in a grow/min-width wrapper so its panes divide the centre's
  remaining width instead of the window (the first snapshot overflowed the right column by the sidebars' width);
  timeline empty text wraps. A non-focused session group now draws NSH's `PeerComposer`: that session's saved draft
  (drafts are saved when focus leaves a session and restored when it returns), its agent · model · effort row with
  the provider at 560 px and a muted send arrow, the folder path under the card, the busy hint/steer line, and a
  working bar while busy. The headless tests assert the card, hint, row, folder line and busy hint, and that the
  old "Click to write in this session" line is gone.
  (Layout persistence/restore has since landed; see the gap list.)
- **Standalone recorder 2026-12-05** (plan 54): `src/recorder.rs`/`recorder_ui.rs` add the header `Record`
  states and modal, native `rune-media` capture into a continuous 16 kHz resampler, browser `getUserMedia` capture,
  a Rune-owned durable `nexus-recorder-spool`, pending-create persistence, sequential Core
  create/chunk/heartbeat/stop transport with lease/recovery headers, stream rebind, spool reconciliation and
  recovery, `POST /api/client/view` stream binding, and `recorder.*` transcript/state events. The TUI recovers only
  its own spools; the spool change is covered by `nexus-recorder-spool` tests. Tests: unit tests for a one-hour
  synthetic stream through the durable spool, spool reconciliation, pending-create recovery and segment
  revisions; headless fake-Core tests for idle/live/start/chunks/stop, lease heartbeats, a long synthetic capture,
  transcript loading and an interrupted-spool recovery after restart; and the same wire against a scratch Core
  (create/chunk/heartbeat/stop, WAV export, `transcription_state: unavailable` without a voice model). Snapshots
  (fake Core, inspected): `/Users/santa/repos/nexus-wt/recorder/nexus-rune/target/snapshots/recorder/recorder-idle.png`,
  `…/recorder-recording.png`, `…/recorder-flow.png`. **Remaining:** browser IndexedDB durability/cross-tab locking;
  no real microphone and no real STT model ran.
- **Manager voice 2026-12-05** (audit item 7, part 2): the braille wave/header, Live start/stop, mute, measured
  levels, `manager.speech` playback with barge-in, and the phone controls are in. Snapshots (fake Core, inspected):
  `/Users/santa/repos/nexus-wt/mvoice/nexus-rune/target/snapshots/manager-voice/manager-live-dropdown.png`,
  `…/manager-live-wave.png`, `…/manager-live-stop.png`, `…/manager-live-phone.png`. `cargo test`: 95 unit tests
  (wave state, braille, PCM16 framing/levels) and 63 headless tests; native and wasm `cargo check` clean.
  **Not verified:** no real GPT-Live call or WebRTC service, no microphone/speaker was heard, browser permission and
  Web Audio were not exercised, echo/barge-in acoustics are untested, and iOS call audio reports unavailable.
- **Voice 2026-12-05** (audit item 8): `session.speak` fetches `/api/voice/speak` as a WAV, plays it natively through
  `rune-media` (streamed into a 500 ms ring buffer) and on the web through Web Audio, with `session.speak_stop`
  flushing local playback and `POST /api/voice/speak/stop`; a “Speaking…” callout is visible while it plays. Web
  dictation now asks `getUserMedia` for audio, collects samples with a ScriptProcessor, and posts the same 16 kHz
  WAV to `/api/voice/transcribe`; push-to-talk uses the same path. Tests: WAV decode unit test, two headless cases
  (speak notice and stop). `cargo test`: 87 unit tests (two new in `voice.rs`) and 53 headless tests (two new);
  native and wasm `cargo check` clean. Snapshot (fake Core, inspected): `/tmp/rune-speak-shots/speak-answer.png`.
  **Not verified:** no audio was heard (the headless Core and silent output), and the browser microphone permission,
  capture and Web Audio playback were not exercised in a browser; iOS has no audio input/output yet.
- **Manager dropdown (part 1) 2026-12-05** (audit item 7): a fake-Core headless run opens the header dropdown,
  shows the approval card and the `via Manager` timeline label, starts a typed call and sends the line, and
  dismisses the card. `cargo test`: 86 unit tests (one in `manager.rs`) and 51 headless tests (three new);
  native and wasm `cargo check` clean. Snapshot (fake Core, inspected):
  `/tmp/rune-manager-shots/manager-dropdown.png`.
- **Onboarding 2026-12-05** (audit item 7): a fake-Core headless run offers the welcome step on a first-run
  home, walks to the provider and agent steps, picks the session model and opens its effort step, starts the
  search service once on entering that step, skips (writing `ui.onboarded`), and reopens the tour from Settings
  › About. `cargo test`: 85 unit tests (two new in `onboarding.rs`) and 48 headless tests (eight new); native and
  wasm `cargo check` clean. Snapshots (fake Core, inspected): `/tmp/rune-onboarding-shots/onboard-welcome.png`,
  `/tmp/rune-onboarding-shots/onboard-agents.png`.
- **Inspector 2026-12-05** (audit item 7): a fake-Core headless run opens the inspector from the session row menu
  and Settings › About, switches to Conversation, pages older and newer with `n`/`p`, applies a search filter
  from `/`, expands a clipped row and loads its full record. `cargo test`: 83 unit tests (three new in
  `inspector.rs`) and 40 headless tests (four new); native and wasm `cargo check` clean. Snapshot (fake Core,
  inspected): `/tmp/rune-inspector-shots/inspect-row.png`.
- **Resources view 2026-12-05** (audit item 7): a fake-Core headless run opens the location line's kernel, shell
  and browser counts, filters each list to the viewed session tree, stops a running shell, expands a browser tab
  whose screenshot was requested again while it stayed open, and calls Core's Front and Close; `/resources`
  lists all three sections. `cargo test`: 80 unit tests (two in `resources.rs`) and 36 headless tests (six new);
  native and wasm `cargo check` clean.
  Snapshot (fake Core, inspected): `/tmp/rune-resource-shots/resource-preview.png`.
- **Composer parity 2026-12-05** (`scripts/nexus`'s audit item 1): `@` file mentions with Core's
  `/api/project/{id}/files/search` (pool + per-prefix cache, NSH's `fileCandidates`/`fileMenu` ranking, ↑↓ Tab/Enter,
  Esc, directory rows reopen the next segment); prompt history from `/api/project/{id}/prompts` (↑ on the first line
  recalls newest-first, ↓ returns to the draft, Ctrl+R opens a filterable dialog that replaces the draft); the
  pending stack's keyboard flow (↑ from an empty draft selects the newest row; ↑↓, Enter edit, Backspace remove,
  Shift+↑↓ move, `s` steer, `n` send next, Esc) with the selected row's hints; browser file drops through
  `on_drop_file_handles` (images read asynchronously into attachments, other files insert `@name`); image
  attachments now draw real previews decoded by `ImageCache` with a remove control. Phone gets the shared
  attachment previews only; mentions, history keys, pending keyboard selection and file drops stay desktop/web
  (mobile scope has no file browser). Tests: 55 unit tests (new mention token/ranking, recall, pending step) and
  10 headless tests (new mention popup and Ctrl+R history), native + wasm check clean. Snapshots:
  `/tmp/rune-composer-shots/mention.png`, `/tmp/rune-composer-shots/history.png` (fake Core, inspected).
- **Ctrl+X leader 2026-12-06** (`src/commands.rs`, `src/app.rs`): a capture-phase arm takes the manifest's `leader`
  keys for three seconds (Esc or another key cancels), so Ctrl+X then M/T/N/O/B/V/… works native and web even with
  the composer focused, and Ctrl+X never cuts there; unit and headless tests cover it.
- `cargo test` before step 8a: 19 unit tests (reducer, rows grouping/folding/footer, rail labels and counts, formats, WAV header,
  manifest parsing, fuzzy match, picker filtering by ref and name, request bodies for approvals and questions, slash
  filtering, layout split/move/close, settings config-path mapping, `when` terms and key chords), all passing; no
  build warnings. A native and a wasm `cargo build` (plus a wasm `cargo check`) complete without warnings.
- A scripted headless smoke test (`tests/headless_smoke.rs`) runs the built binary against a tiny in-test HTTP Core:
  no real Core is needed, and it asserts the shell, composer, tab and rendered session history
  (`cargo test` runs it; about 3 s).
- **Live pass 2026-12-05** against an isolated Core (`NEXUS10_HOME` a temp home, port 4851) with the real Copilot
  provider (`copilot/gpt-6-luna`, `copilot/claude-sonnet-5.5`); the user's real sessions were untouched. Driven with
  `--realtime --snap`/`--tree` and `--script` taps and typing:
  - new-session draft → first send → streamed reply (mid-stream text seen); send, steer while busy, Tab queue,
    Alt+Enter interrupt-and-send, the stop button and an interrupt; the pending stack's edit, move, steer-now and
    remove actions, plus Send next after an interrupt left the queue held;
  - changing a **running** session's model, agent and effort from the composer pickers (Core confirmed all three);
  - an approval allowed from the dock, and an `ask` question answered by picking an option and submitting;
  - a `session`-tool sub-agent card (state, agent, meta, `open ↗`) and opening the child, whose timeline shows
    "Back to …";
  - rename, archive, unarchive and delete through the palette and its confirmation;
  - split right and split down (three groups), closing a group, and the group menu;
  - Files (folder listing, Git status letters) opening a Markdown file tab, the Git pane's summary/groups/folders,
    and an unstaged diff tab;
  - `PATCH /api/config` from Settings (usage refresh 10 → 11, isolated home only); provider usage popup; project
    add through the folder dialog and project remove through the confirmation;
  - loading older messages on a 205-message session (palette command; the page loads and the older row disappears)
    and folding a user turn from its fold control.
- Headless renders against the live Core (earlier pass): the shell and timeline (light and dark), the session
  switcher, Files and Git panes, model/agent/effort pickers, the new-session draft flow, the starting-context card
  opening a section, a long paste collapsing to its marker, the slash list, sub-agent diagnostics, folded turns, a
  split with a Markdown file tab, the right sidebar's Session info, and the provider usage popup. Compared with NSH
  screenshots of the same Core where a comparison applied (shell, timeline, footer, composer).
- The wasm build (`nexus rune web`) loads, streams, switches projects from the rail, and serves the new panes
  (checked through its accessibility tree: the browser tool could not capture the Rune canvas).
- Fixed in this pass: `scripts/nexus` put the pinned Rune toolchain first on `PATH` (a Homebrew `rustc` had no wasm
  target); the model picker matches a typed ref (`copilot/claude-sonnet-5.5`) as well as the display name; `Send
  next`, "Load older messages", the turn fold control and a child card's `open ↗` have element keys; the composer
  truncates its agent/model/effort labels instead of overlapping them in narrow split groups.
- **Not verified:** dictation against a real microphone (the permission prompt was not triggered from an agent
  session); the recorder (not built); `nexus rune web` this pass was a wasm build/check, not a browser session.

- **Composer dictation visuals (2026-12-06, updated):** TUI and Rune share a vignetted, level-driven dot
  ribbon, fading after capture, but transcript words now appear plainly with no scramble/decode effect.
  Both clients show partial previews while recording and commit the final transcript on stop. Reduced
  motion keeps the ribbon static. Synthetic headless frames exercise both clients; a subsequent visual
  pass separates the brighter wave from the faint grid, hides the empty placeholder, and dims the field
  behind draft text. Real microphone and device verification remain open.

- **Phone pass 2026-12-05 (step 8a)**, headless at 390x844 (light and dark) against the same isolated Core (port
  4851, Copilot `gpt-6-luna` and `claude-sonnet-5.5`; the user's real `~/.nexus` untouched): every tab, a conversation
  with a tool-group summary row, a compact approval card (**Deny with a typed note** reached Core: the model saw "the
  user declined this tool call: Do not delete anything…"), a compact question card (option plus free text answered),
  **Allow once from a Needs-you row** (the command ran), the composer, the model picker, the long-press Send choice
  on a running session, Files list and viewer (changed files dotted), pushed Settings pages, and the Manager chat
  (privacy notice, Accept, typed message, the Manager's card). A subagent card and the tab/Back flow come from the
  fake-Core headless tests (the models would not call `session`). Desktop at 1440x900 renders as before.
  Snapshots: `/tmp/rune-phone-shots/final/` (not committed). `cargo test`: 37 unit tests (18 new rule tests in
  `phone.rs`: breakpoint, tab bar and insets, swipe rule, sections, subagent text, compact approval, status,
  composer labels, desktop-only commands, mobile settings, tool-group summary, kept rows, changed files, Files
  back, Manager consent and cards) and 7 headless tests (6 new: phone sessions, conversation, Manager opens without
  POSTs, Settings pages, Files, desktop width unchanged). Native and wasm builds: no warnings.

- **Step 8b pass 2026-12-05:**
  - The layout rule is a pure function (`phone_layout`) with a unit test covering a narrow desktop window, an
    iPhone in portrait and landscape, an iPad, a coarse-pointer landscape web viewport and a coarse tablet.
  - `nexus rune pwa --no-tailscale --port 4833` built `nexus-rune/dist-pwa/` (built and served locally) and the shared
    host served `manifest.webmanifest` as `application/manifest+json`, `sw.js` as `text/javascript` with
    `Service-Worker-Allowed: /` and `no-cache`, with `/api/*` left uncached. In a phone-sized browser tab
    (`new_phone_tab(..., device="iphone")`, 390x844, coarse pointer) the phone layout rendered (Sessions/Manager/
    Settings, "No projects yet") and a tap on the Manager tab switched pages; the service worker reached `active`
    and controlled the page (scope `/`); the canvas screenshot is blank, as before. Not verified: a real iPhone
    install, Web Push, Tailscale serve.
  - `nexus ios --target both --no-install` built a simulator `.app` (aarch64-apple-ios-sim) and a device `.app`
    (aarch64-apple-ios) from the same binary, with the ATS/local-network Info.plist keys, an ad-hoc simulator
    signature and the per-target `nexus-core.json` (`http://127.0.0.1:4851` simulator, the Mac's Tailscale address
    device). `nexus ios` with install enabled prints that no simulator runtime is installed
    (`xcodebuild -downloadPlatform iOS`); no device launch was attempted (the iPhone is offline). Not verified: the
    app running on a simulator or phone, its Core connection, the share sheet and iOS audio.
  - `nexus web`, `nexus pwa`, `nexus macos`, `nexus build` and `nexus ios` dispatch to Rune; `nexus nsh
    web|macos|pwa|ios|build` keeps NSH reachable. A `nexus web --no-open --port 4834` run built and served the Rune
    bundle against the isolated Core.

## Reference numbers

The wasm is about 14.2 MB (5.1 MB gzip) with Mermaid included; a headless frame took about 2.6 ms CPU at p50 on a
~1000-node timeline before the NSH layout.

NSH vs Rune benchmark (2026-12-07, release builds, 3 runs, web and macOS native): see
[reports/client-benchmark-2026-12-07.md](../../reports/client-benchmark-2026-12-07.md). At `3a3881b6` Rune scrolls a
2,000-message session at p95 18 ms (NSH 67 ms) and matches NSH idle and typing; streaming one long paragraph is still
worse (p95 lag 727 ms vs 72 ms, 13% dropped frames).

## Next step

Verify device/hardware behaviour (real iPhone / simulator, OS notifications, real microphone/STT), table and marquee
edge cases, and close the remaining desktop item (keyboard entry from the session list to the project rail).

### Parity priorities (user report, 2026-12-05)

The user found these in daily use of Rune; iOS is handled separately, so these are the current focus. Also requested:
remove the outline around the subagent row in the timeline. **Done 2026-12-05:** the child-session row is NSH's plain
row on desktop and phone: no border and no fill, only a hover tint.

1. **Settings not fully working.** Audit every Settings page against NSH (`nexus nsh web`) and fix what does not
   save, load or apply; the step 3 gaps (client preferences not persisted, provider sign-in, MCP editing, agent model
   pools, notifications.sound) are part of this. **Partial:** Theme, Sidebar, Details sidebar, Archived sessions and Sessions shown
   persist in Rune's per-client storage (`$NEXUS10_HOME/rune-prefs.json`, default `~/.nexus/rune-prefs.json`, or
   browser localStorage) and load at startup, as do automation-run visibility, the push-to-talk shortcut and
   notification sounds. A shared poll saves changes from other UI controls too. The remaining rows have been audited;
   gaps are listed under the step 3 gap entry below.
   **Settings follow-up 2026-12-05:** Automation runs filters finished automation roots in the desktop session list;
   active and waiting trees remain visible. The push-to-talk shortcut can be captured and persisted (desktop hold and
   release); the browser build now records through `getUserMedia` (Web Audio + ScriptProcessor) and sends a
   16 kHz WAV, while iOS dictation is still unavailable and microphone behaviour has not been verified on hardware.
   Notification sounds are a persistent client preference, using native desktop output or Web Audio for the NSH cue
   notes on session completion, input requests and automation notices; the typed phone Manager start also cues.
   Native iOS output is not wired, browser autoplay can suppress sound, and audible output was not verified on hardware.
   **Settings audit 2026-12-05:** `ui.time_format` (24h/12h/system) now formats every clock Rune draws (timeline
   times, turn footers, session info and the phone timeline); "Sessions shown · all projects" now drives the desktop
   session list too, grouping sessions under project headers as NSH does; the automation-run filter is persisted;
   the MCP tool limit uses the manifest's 1–1000 bounds; Providers shows the `/api/model` catalog source, per-provider
   model counts and Refresh models; and About › Versions shows the client/Core API versions from `/api/info`.
   Tests cover the preference round trip, both clock modes, the MCP bounds, the Providers catalog/refresh, the
   desktop scope and the About versions.
   **Settings layout audit 2026-12-06:** Settings rows keep a 280 px label column and cap controls at 340 px (text
   fields 300 px), so notes no longer collapse to one word per line; the wrapping tool chips take their own line
   under the label. Section notes wrap instead of truncating. About shows the Core API as `1.7` (the TUI's
   format), and Keybindings names contexts in words (Anywhere, Sessions, Timeline, …) while command ids and context
   ids still match the search. Unit tests cover the version format, context labels and keybinding search.
2. **Can't copy code.** Code blocks (and other timeline text) need NSH's copy affordance and working selection/copy.
   **Done 2026-12-05:** fenced code blocks in assistant replies draw a header with the language and a Copy button
   (`Markdown::code_frame` in rune-kit, `Tx::copy`), on desktop and phone. Timeline selection still copies with
   Cmd/Ctrl+C (`selectable`); an integration test selects a reply and checks the clipboard. The TUI already had its
   `CopyCode` action.
3. **Terminal not working.** Terminal tabs (step 6 gap) must open, run and render as in NSH.
   **Done 2026-12-05 (desktop; native and wasm):** `src/terminal.rs` and `src/terminal_ui.rs`. Ctrl+\` (`terminal.open`,
   also Ctrl+Shift+\`/`~`) focuses the most recent terminal tab, else adopts a running Core terminal of the project, else
   creates one in a split below; `terminal.new`, `terminal.rename`, `terminal.close`, `terminal.acquire`/`release` and
   `terminal.copy` run from the palette-less toolbar and the commands. The tab attaches while its pane shows (the
   others detach, the shell keeps running), replays `GET …/stream` into a `vt100` screen (the TUI's crate and version;
   it also builds for wasm32), takes control, sends keys (Ctrl, Alt, arrows with modifiers, F-keys, bracketed paste on
   ⌘V / Ctrl+Shift+V / Shift+Insert) as sequenced base64 `/input` requests, resizes the PTY to the pane (7.42×18 pt
   cells), and after a dropped stream reattaches with `after=<seq>` (0.5…16 s backoff; a lost-frames error restarts from
   the replay). Closing the tab deletes the terminal, asking first while `busy`. Phone does not get terminals. Tests:
   `src/terminal.rs` unit tests and `tests/terminal_smoke.rs` (fake Core: create, attach, drop, reattach, control,
   typed input). **Follow-up 2026-12-05:** wheel scrollback (a program that asked for the mouse gets wheel reports
   instead), drag selection that copies on release (as NSH's screen does), a tab mark (red shell icon after a failed
   exit, faint after a clean one, a ◆ for a bell rung while the tab was not looked at), notices in the toolbar (they
   must not resize the pane, which is the PTY's size), and the cell width measured from the drawn font at run time
   (an invisible probe row; 7.418 pt natively) rather than a constant. `vt100` moved to 0.18.1: 0.15.2 panics
   when the scrollback offset exceeds the screen height. The TUI now uses 0.18.1 too (vendored only to keep its
   ratatui 0.29 pin on unicode-width 0.2.0), with a regression test that scrolls past a four-row screen. A captured real zsh
   session is a regression test (the earlier `-total`/missing-`ls` oddities were typed-ahead keystrokes echoed by the
   tty, not rendering faults). **Gaps closed 2026-12-05:** programs that request the mouse now get button, drag and
   release reports (wheel already did), double- and triple-click select a word or line, and "Attach selected output"
   freezes the selection as the shared terminal-evidence payload and adds it to the draft after confirmation.
   The web build's width probe was verified in a browser on 2026-12-06 (see the gap list). The
   control button is NSH's lock/unlock icon with its tooltip label (done 2026-12-05).
4. **Composer line spacing.** Lines in the composer sit slightly too close vertically; match NSH's line height.
   **Done 2026-12-05:** `rune-kit`'s `TextArea` always took `TextAreaMetrics::kit`'s 13/1.35 line (17.5 px) even when
   the kit set 16/24, so `composer_kit`'s 24 never reached the field. It now sets `metrics.text_area` to 16 on 24 for
   the desktop and phone composers (and the phone Manager field), and headless tests measure 24 px per line.
5. **Full parity sweep.** Walk NSH feature by feature (gap list above, plus anything found on the way) and close
   the remaining differences; each client-specific difference needs the user's approval and a ledger row.
   **Audit 2026-12-05** (order, most user-felt first; TUI has all of these):
   1. Composer: `@` mentions, prompt history (Ctrl+R), web file drop, pending-row keyboard flow. **Done
      2026-12-05:** see "Composer parity 2026-12-05" under Verified.
   2. Timeline: sticky user header, image previews, message rail + scroll bar (and their settings), stored
      `session.notified`/directory-change diagnostics, row context menus.
      **Message rail, scroll bar and stored diagnostics done 2026-12-05** (row context menus remain): `src/timeline_rail.rs`
      ports NSH's `turn-rail.ts` geometry (marks per user turn, viewport band, scrub, `#n · first line` tooltip) with
      unit tests; the timeline reports its viewport, content and user-row rects (`State::rail`) and draws a 12 pt rail
      at its right edge once a session has two user messages (click a mark to jump, click or drag the track to scrub, seen
      marks in the accent colour). Without the rail, a 4 pt scroll bar (`theme scrollbar`) shows for about a second
      after a scroll, then fades (its life is read from the one-second poll, so it hides within a second of NSH's
      timing). `appearance.turn_rail` and `appearance.scrollbar` are editable and persist in `rune-prefs.json` /
      browser storage as client preferences (not Core config, as NSH); the phone has neither (mobile scope).
      `session.directory_changed` and `session.notified` come from `GET /api/session/{id}/event?type=…` on open (and live
      from the event stream) and sit between messages by time, worded as NSH (`directory changed: A → B`, `child
      finished: <id>`; the TUI says `directory changed · A → B`). **Rail keyboard stepping done 2026-12-05**
      (`turn.prev`/`turn.next`, ⌘[ / ⌘] and ⌥↑/↓): it steps the user rows from the selected one (clicking a message
      selects it) and reveals the target. Gap: the rail's tooltip is the platform `help` text.
   3. Navigation: session-row menus, tab dragging, project-rail drag reorder; nested splits (L).
      **Done 2026-12-05**, nested splits included: `src/row_menu.rs` opens the
      manifest's `row_menu` commands on right-click (or Shift+F10 / the Menu key, which Rune turns into the same
      press) of a session row (rename, archive/unarchive, delete, export, inspector, copy id) and a project-rail tile
      (move up/down, status, remove), selecting the row first as NSH does; unavailable items stay, dimmed with their
      reason. The phone's session-row long press (Rune's secondary press on touch) opens the same list as a bottom
      sheet limited to the phone's commands (rename, archive, delete), and the phone now has the rename/confirm dialogs.
      Tabs drag with Rune's in-app drag: drop on a tab (before/after by half) or a strip's end to reorder or move
      between groups (Alt copies, never a terminal; a tab a group already shows only moves), or on a group body: the middle
      moves it in and any outer edge splits a new group that way, nesting rows and columns freely; a hint rectangle shows
      the zone. Project tiles drag onto another tile and call `POST /api/project/{id}/move`
      (`before`/`after`, NSH `dropMove`). Tests: layout/drop and `drop_move` unit tests, and headless right-click, rename-from-menu,
      phone long-press, drag-to-split and a two-drag nested row/column split. A dragged tab shows an insertion marker
      at the index it will land on (headless: marker while held, gone after the drop). Gaps: Esc-cancel and Alt-copy
      are Rune's defaults/untested in headless. The rail hides inactive projects; the
      Projects overview (`src/projects_overview.rs`, palette or Left on the rail) lists all projects, sessions
      and archived roots, and restores inactive projects with r. Unit and headless tests cover the hidden project
      and restore request. The phone sheet now keeps the bottom safe-area inset.
      The overview dims passive projects and shows failed sessions, tracking failure from snapshots, opened
      history and live errors until a new busy turn, like NSH.
   4. New session: context preview with skill/MCP/tool toggles, switch-cost confirmation.
      **Done 2026-12-05** (desktop; the phone's mobile scope has no starting-context view): `src/draft_context.rs`. The new-session
      view asks `POST /api/draft/context` for the draft (project, agent, model, effort and the switches) and shows what
      Core answers, as NSH does: System prompt, AGENTS.md, Tools, Skills and MCP with Core's token counts, `n off`, each
      list opening to switches (a tool's name, `skill:<name>`, `mcp:<server>` in `disabled_tools`), a locked row refusing
      with "Available in a new session.", and the total with its window percentage. It asks again on every draft
      change (agent, model, effort, a switch) and shows "Loading the starting context…" until Core answers; creation sends
      the same `disabled_tools`. Switching an open session's model or agent first calls `GET …/switch-cost` and confirms
      ("Switch model/agent", the reasons and the cold-cache token count) only when `cache_lost`; a failed check does not
      block. Tests: unit (sections, keys, `switch_warning`) and headless (preview, toggle asks Core again, confirmation
      before any `POST …/agent`). The draft Worktree switch (plan 48) is offered when Core reports it available, replans
      the preview and sends `worktree` at creation; its notice opens inline. Gaps: per-skill/server detail dialogs are not
      ported, and a section's text is only opened inline.
   5. Files editor (edit/save/find/replace) and Git commit/branch actions.
      **Files editor done 2026-12-05 (Git commit/branch actions remain):** `src/editor.rs`. A file tab is an editable
      rune-kit `CodeEditor` buffer (language by extension, line numbers, wrap) over the file Core read; Save (⌘S,
      `editor.save`; the header button) writes `PUT …/file {content, expected_revision}` with the revision the read returned
      and takes the new one; a failed save re-reads the revision and marks "changed on disk · reload" when it moved (the text
      stays). Reload re-reads. The tab shows `● name` and the header `● modified` while the text differs from the saved
      text; closing a dirty file tab (✕, `editor.close`, `layout.tab_close`) asks "Unsaved changes" (Discard), and closing a group
      with one is refused with a notice. ⌘F (`editor.find`) opens a find bar (rune-kit `FindBar`: count `n of m`, next/previous,
      Aa match case, all matches highlighted) with Replace and All; Markdown opens as a preview with Source/Preview
      (⌘⇧P, `editor.preview`). The editor keys work while a file tab is focused (manifest context `editor`). Verified
      on a scratch Core (`$NEXUS10_HOME` chmod 700): the headless client edited and saved a file on disk. Tests: unit (matches,
      replace, count label, dirty, language) and headless (save with revision, dirty marker + find count, close prompt).
      **Watcher and diff done 2026-12-05:** a `files.changed` event re-reads a clean buffer (its text and revision
      follow disk) and marks a dirty one "changed on disk" without touching its text, as NSH does; the header's
      Diff/Text toggle shows a line diff of the saved text against the buffer. Remaining gaps: Esc does not close a
      file (as NSH), and no undo of Replace All beyond the editor's own history. The find bar now scrolls exactly to
      the match's visual line through the editor's active-line marker (done 2026-12-05).
      **Git actions done 2026-12-05** (`src/git_actions.rs`): the Git pane has Commit, New branch, Fetch, Pull and Push
      buttons and a branch name that opens the local-branch picker (the manifest's `git.commit`, `git.switch`,
      `git.branch_create`, `git.branch_delete`, `git.branch_delete_force`, `git.fetch`, `git.pull`, `git.push` also run from
      the palette). As NSH's `confirmGit`, each asks Core who is working in the checkout (`GET …/git/live`), shows them in a
      confirmation (push names the upstream it will set from `push_upstream`), then POSTs `…/git/action` with a fresh
      `Idempotency-Key` and `confirmed_live`; stage and unstage now send the key too (Core requires it, so they had been
      refused). The text dialog takes the commit message or branch name. Verified with a real commit on a scratch Core and
      git repo; tests: unit (bodies, confirmation text) and `tests/git_smoke.rs` (keyed commit and switch bodies, dialog and
      picker). Discard selects a pane row and confirms the named path and live sessions before posting; a `worktree_live`
      409 re-reads and re-confirms the working sessions. The worktree selector lists project checkouts and scopes Git
      status, diffs and actions to the selected checkout. Force delete shows a preliminary warning ("can permanently
      lose unmerged commits") before the live-session confirmation, as NSH does (done 2026-12-05).
   6. Settings leftovers: notifications.sound, push-to-talk key, keys for every supported command.
      **Inspector and Manager keys done 2026-12-05** (`src/commands.rs`, `src/inspector_ui.rs`): `binding_for` /
      `dispatch_context_key` read the manifest's `nsh` column per `key_context`; the inspector's 28 keys (1–6, j/k,
      Enter, e, n/p, c, i, =/-, h/l, z, /, f/s/t/x, r/w, [/]) and the Manager's global chords (⌘⇧Space talk,
      ⌘⇧S speech stop, ⌘⇧C cancel) now dispatch through it, with unit and headless tests. Settings › Keybindings
      lists the `inspector` and `manager.*` contexts. **The remaining context keys done
      2026-12-05:** the focusable timeline (`nav.root` ←, `session.jump_latest` ⌘↓, `turn.prev`/`next`), the session
      list (`session.search` ⌘⇧F), the project rail (`project.move_up/down` ⌥↑/↓), the composer (`voice.dictate`
      ⌘⇧D, through its key preview) and a focused tool row (`tool.open_inspector` `i`); unavailable bindings fall
      through. Gaps: the rail and tool row take focus by click or Tab, and the timeline is the target only while it
      or nothing is focused (a focused composer keeps its own keys).
      Rail project tiles now explicitly participate in keyboard focus, like NSH's focusable project buttons;
      tool-row headers already participate in Rune's Tab order. A headless test reaches both using Tab alone.
      Manager dropdown context keys now dispatch through the manifest for details scrolling, typed send and card mic.
      `manager.send` is implemented for the recorded-listening send/transcription path; live voice streams continuously.
   7. Desktop surfaces: browser tabs, Manager dropdown/call/cards, onboarding, inspector.
      **Resources view done 2026-12-05** (`src/resources.rs`, `src/resources_ui.rs`): the composer's location
      line shows the viewed session tree's counts (NSH's `location-indicators`): `kernel`, `N shell` for running
      background jobs and `N tab(s)`, each opening its section; `session.resources`/`/resources` opens all three.
      Kernels (`GET /api/kernel?summary=1`), shells (`GET /api/bash`) and browser tabs (`GET /api/browser/tabs`)
      are filtered to the tree (kernels by creator or user, jobs by root/session, tabs by session) and reload on
      snapshots, on `code.cell`/`kernel.deleted`/`bash.started`/`bash.finished`/`browser.tabs`/
      `browser.control`, and every 2 s while the session works or the modal is open, as NSH does. An expanded
      browser tab shows Core's screenshot (`…/tabs/{id}/screenshot`, on the tab's own CDP session) refreshed
      every 2 s, with Front (`POST …/front`) and Close (`DELETE …`) and Stop (`DELETE /api/bash/{id}`) for a
      running shell; keyboard ↑↓/Enter/s/x/f/Esc. Tests: `resources` unit tests (parsing, labels, tree filtering)
      and six headless cases (kernel list and filtering, shells + Stop, browser tabs and filtering, expanded
      preview refreshes, Front/Close, and `/resources` listing all three). **Terminal-shell chip done 2026-12-05:**
      the location line's `N terminal shell` chip counts the project's Core terminals (all but closed) and opens the
      terminal tab. Removed 2026-12-12 (user decision: it is project-scoped, so it implied session context).
      **Inspector done 2026-12-05** (`src/inspector.rs`, `src/inspector_ui.rs`): the TUI's Inspector API v2 state
      machine ported to Rune (`Inspector`, per (target, view) pages, sequence numbers, head polling only after
      coalesced stream invalidations) and NSH's modal: `session → inspecting <child>`, the six views and their
      keys (1–6), live/paused/disconnected status, filter line plus search and event-type inputs, kind/status
      cycling and Clear, the session-tree selector (`[`/`]`), Timing zoom/pan/fit and ruler, the session-lifetime
      and displayed-page cache panel, omitted/notes, paged rows (oldest first, 60 around the selection) with
      expandable exact JSON, clipped/full records, and Refresh/Pause/Newer/Older/Load full/Cache info/Copy.
      `app.open_inspector`, `session.open_inspector` (the session-row menu) and `tool.open_inspector` open it, and
      Settings › About's row is wired. Tests: `inspector` unit tests (coalescing, filters/cursors and head moves) and four
      headless cases (row menu, About, views + search + paging, full record). Timing bars show a first-byte tick;
      keyboard selection scrolls into view and each session/view restores its scroll offset, covered headlessly.
      **Onboarding done 2026-12-05** (`src/onboarding.rs`, `src/onboarding_ui.rs`): the manifest's `[onboarding]`
      tour as a full-window view: wordmark, dots, `n / N`, Skip, the title/lines/tip with `{key:…}` filled for
      Rune, Back/Next/Finish, and `ui.onboarded` written on either Finish or Skip (Finish without a project opens
      Add project). Provider rows show connected/pending state and open the existing provider modal; agent rows
      choose the session model (POST `/api/model/last`), a per-agent model (`agents.models`), the default root
      agent, and efforts (`agents.efforts` / session effort); the search step shows Core's service state,
      auto-starts it once and Retry; the browser step shows `GET /api/browser` with Retry. First run offers it
      when `ui.onboarded` is exactly false (desktop only), and `app.onboarding`/`/onboarding` replay it;
      Settings › About's Replay onboarding row is now live. Keys: ←/Esc back, →/Tab next, ↑↓ rows,
      Enter row/next, `e` effort, `s` skip. Tests: `onboarding` unit tests and eight headless cases (first run,
      provider/agents, session model + effort, Skip completion, About replay, search auto-start, provider modal,
      browser status). Gaps: the
      model/effort picker is Rune's dialog rather than NSH's inline composer overlay, and provider sign-in is the
      existing settings modal (not re-verified against a real provider in this pass).
      **Manager dropdown, cards and voice done 2026-12-05** (`src/manager.rs`, `src/manager_ui.rs`,
      `src/manager_live.rs`): the header Manager button (only while the Manager is enabled) toggles NSH's
      notification-style dropdown over a 40% scrim: caption/state, the Manager's card, the typed field
      (Enter starts a control call with `audio: false`, then `POST /api/manager/say`), the privacy notice with
      Accept/Cancel, Dismiss card (`POST /api/manager/card/dismiss`) and Open Manager session. All seven card
      types draw natively (board and session rows are numbered and open the session; approval shows its diff;
      question its options; diagram/excerpt/note use the Markdown/Mermaid path; clipping says “… cut”).
      The header indicator is NSH's ten-cell braille wave (idle/thinking/listening/speaking/muted/still, measured
      mic and speech levels); the scrim keeps its box undimmed and hovering it shows **Stop**. The dropdown has
      Connect/Disconnect and Mute/Unmute, starts Live on open by default, keeps the control call when audio stops,
      and handles `live_consent`. `manager_live.rs` opens the raw PCM16 24 kHz audio socket (native tungstenite +
      rune-media devices; wasm WebSocket + Web Audio) with 20 ms framing, mute frames, barge-in flush and levels.
      `manager.speech` is queued through `/api/voice/speak` (with barge-in via `manager.cancel`) outside Live.
      The phone's Manager tab carries the same wave and round voice controls. `manager.*` events update only the
      held call (a different holder clears it as “Moved to another client”); `via Manager` was already rendered
      from message origins. Esc closes consent, then the dropdown. Tests: wave/call-state, braille and PCM16
      framing unit tests; headless cases for dropdown/card/typed call, Live start + wave + controls, mute,
      Disconnect keeping the field open, hover Stop, and the phone controls. Not verified: real GPT-Live audio,
      microphones/speakers, browser permission, echo, and iOS call audio (unavailable).
   8. Voice and capture: `session.speak`, web dictation and the recorder are done (2026-12-05); the recorder's
      browser IndexedDB spool landed 2026-12-06; real microphone/STT checks remain.
   9. Phone polish: row long-press, conversation overflow, pull to refresh, Manager attention dot and the sheet
      safe inset are done (2026-12-05). Connect/pairing, Web Push and device checks remain.
   10. Standalone recorder: Rune native capture, transport, recovery and long synthetic runs are built and tested
       (2026-12-05, above); the browser durable spool landed 2026-12-06; real capture/STT checks remain.
   11. **Connection trust & Manager consent polish 2026-12-06** (`manager.rs`, `net.rs`, `compose.rs`, `app.rs`):
       Manager consent no longer triggers from startup status sync when closed/disabled; SSE/HTTP loss reports
       reconnecting/offline with backoff, gates composer send, exposes `State::connection()` / `State::is_live()` /
       `State::connection_status()` and `compose::can_send` / `compose::placeholder`, and re-syncs state on reconnect.
   12. **Palette, onboarding, Git empty state & usage CTA polish 2026-12-06** (`commands.rs`, `onboarding_ui.rs`, `panes.rs`, `usage_ui.rs`):
       Command palette and turn picker use fixed 440 px height anchored near the top with instant open/close; onboarding
       centres a 560 px column vertically with 180 ms ease-out step transitions (opacity-only under reduced motion) and
       clearer progress dots; Files › Git shows "Not a Git repository" with a collapsible raw output disclosure; Usage
       popup's empty state offers an "Open Settings" button that closes Usage and opens Settings › Providers.
   13. **Phone failures, Manager page & code blocks 2026-12-06** (`rows.rs`, `phone.rs`, `phone_ui.rs`):
       phone tool groups containing a failed tool render in the neutral muted tone rather than green "Done" (without
       counting failures in group headings, per `docs/porting-ledger.md`); phone Manager tab gets a header with "Manager",
       a status line, the braille wave, a centred blocked/empty state with a "Manager settings" CTA when off, and disabled
       composer controls when off; phone Markdown code blocks disable `wrap_code` and enable `scroll_wide(true)`.
   14. **One-letter project rail 2026-12-06** (`model.rs`, `ui.rs`, `rows.rs`, `theme.rs`; TUI `app.rs`, `render.rs`):
       both clients show the project's first alphanumeric letter and give colliding letters distinct agent colours in
       rail order (blue, teal, rose, gold, violet, green); unique letters keep the normal text colour. User decision.
   15. **Dialog, Manager wave & Git disclosure polish 2026-12-06** (`ui.rs`, `manager_ui.rs`, `phone_ui.rs`, `panes.rs`, `settings.rs`):
       dialogs now fade in over 100 ms (strong ease-out) while their 0.98 scale settles over 180 ms, and the scrim is
       retimed to the same fade instead of the kit's 0.3 s default; a still/off Manager wave rests on a flat braille
       baseline and the phone hides it when the Manager is off; the Git error's Details toggle no longer takes part in
       a presence transition and its raw output enters over 120 ms; the Nexus Chromium row names the install state
       ("Not installed") instead of printing the Chromium build id next to "missing".
   16. **Live reply streaming 2026-12-07** (`net.rs`, `ui.rs`, tests): the sync loops took a pending resync with
       `cursor.is_none() || resync.swap(false)`, so once the first stream set a resync after `server.connected` and
       cleared the cursor, the `||` short-circuit left the flag set. Every later SSE stream then cancelled itself at
       `server.connected` (~300 ms reconnect loop), and live `text_delta` events were almost never applied; the reply
       appeared only when a durable snapshot/message eventually carried it. `take_resync` now always consumes the
       request before the snapshot decision, in both native and web. Added a built-binary headless test that streams
       one delta from the fake Core and asserts it renders before any `message.added`, plus a net unit test for the
       short-circuit. Measured with the benchmark's 1,200-token scenario after the fix: median lag 51 ms
       (p95 97 ms; NSH 58/96 ms) versus 4,708 ms before, and streamed frame p95 18.6 ms (was 18.1 ms).
   17. **Long-session scroll and idle performance 2026-12-07** (`app.rs`, `rows.rs`, `fmt.rs`, `timeline_rail.rs`,
       `ui.rs`): the 2,000-message benchmark (release wasm, 1440×900, 50 wheel steps bottom-to-top) now runs at
       p50 16.7 / p95 18.6 / p99 38.5 ms with 1,439 ms of script, against 3,745 ms and p95 50.4 before and NSH's
       2,852 ms and p95 66.6 on the same data; idle script over 1.2 s fell from 146 ms at the bottom (58 ms after
       preload) to 5.8–6.1 ms, and the native macOS app idles at 0.3% CPU with the session open. Root causes and
       fixes: the once-a-second `poll` rebuilt the whole view at rest (it now redraws on a minute boundary or while a second-level value such as a running timer, recorder, usage countdown or Manager wave is visible); every
       timeline layout callback dirtied the view on each scroll frame, so all rows re-flattened, re-measured and
       rebuilt while the rail/scrollbar also moved (the layout callbacks now update their live rail/thumb values and
       set `Tx::live_only`, with one settle rebuild 120 ms after the gesture for rail marks and timed bar-fade
       rebuilds); sticky message bars were conditionally mounted from a `sticky_pinned` set (every pinned message
       change rebuilt the view), so each bar's visual stays mounted under its sticky sentinel and a per-message
       `Live<f32>` opacity moves it while scrolling; the bar is accessibility-hidden and inert, and only the held
       sentinel carries the "Scroll to message" label, role and press target, mounted at the gesture's settle rather
       than on every step; `clock_with` asked the platform hour cycle on every
       footer even for the fixed 24h/12h formats (`fmt.rs:109`); `turn_meta` scanned all turns for every user turn
       (`rows.rs:326`), now a binary-searched slice. Regression test: `an_idle_state_does_not_need_a_view_rebuild_every_second`.
       Benchmarks: `/tmp/rune-scroll-bench/bench_scroll.mjs` and the NSH variant `/tmp/rune-scroll-bench/bench_scroll_nsh.mjs`
       with `/tmp/rune-scroll-bench/bench-home`. Not changed: the row list is still fully built (no virtualization), so
       flattening all rows remains the floor; the rail fix targets that cost rather than removing it.
   18. **Optimistic send and phone attachment speed 2026-12-10** (`src/compose.rs`, `src/app.rs`, `src/rows.rs`,
       `src/ui.rs`, `src/phone_ui.rs`, `src/timeline_images.rs`; TUI `src/app.rs`, `src/timeline.rs`, `src/render.rs`,
       `src/actions.rs`): a sent, steered or queued message shows a dimmed local row with its text and images until Core
       confirms it with `message.added` / `input.added`; the confirmation replaces the row, a failure removes it and
       restores the draft when the composer is empty, and pending rows are FIFO per session and never enter model
       context. Attachments register their optimization before send can observe them and send waits briefly for it, so
       phone sends keep the optimized image and timeline updates. Both clients cover the shared
       `scenarios/optimistic-send.json` (interface a954d29) with tests.
   19. **Core-owned PWA host 2026-12-10** (`nexus-core/nexus/pwa_host.py`, `config.py`, `server.py`, `scripts/nexus`;
       interface manifest): `pwa.enabled` (default off, Settings → Tools → Phone app (PWA)) makes Core build a stale
       Rune PWA bundle, supervise the existing `nexus-nsh` static host on 4830, configure and remove Tailscale HTTPS,
       restart a crashed child with backoff, and report the row through `GET /api/services` as
       `{state, url, error, note}` with `pwa.changed`. `nexus pwa` now prints Core's URL when Core already serves it;
       `nexus pwa build` builds only the bundle. The clients still need to draw the toggle and status row.
