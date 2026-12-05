# 64 — Rune client: replacing NSH

**State: porting, steps 1–6 done and 7 partly done (2026-12-05); live-tested against an isolated Core with Copilot
(2026-12-05).** Started as an experiment: a Nexus client on
[Rune](https://github.com/anomalyco/rune) (a GPU-rendered Rust UI framework) with NSH as the reference. After
trying it the user decided that **Nexus moves from NSH to Rune**:

- Port NSH's features to `nexus-rune` first; switch the default launchers (`nexus web`, `nexus macos`,
  `nexus build`, then `nexus pwa` and `nexus ios`) once Rune covers NSH. Until then use `nexus rune web|macos`.
- Mobile (the phone PWA and iOS) moves to Rune too, within the mobile scope of plan 05.
- The TUI and Rune are the UI peers (AGENTS.md, the parity skill); `nexus-nsh` is frozen but kept and building.

## Port order and status

Each step lands in Rune (and the TUI when it is a shared change), with tests and a headless snapshot.

1. **Done 2026-12-05** (`src/panes.rs`): the session switcher (⌘K or the sidebar's search box; fuzzy titles plus
   `/api/search` message matches, Tab project/global, ↑↓ Enter Esc) in a rune-kit `Dialog`; the Files pane
   (`/api/project/{id}/files`, folders open in place, Git status letters) and the Git pane (`/api/project/{id}/git`:
   summary, group counts, changes by folder).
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
   `check_manifest.py` scans `nexus-rune/src` for `[strings]` use.
4. **Done 2026-12-05** (`src/compose.rs`): Enter sends (steers while busy), Tab queues and Alt+Enter interrupts and
   sends while busy; the pending stack over the composer (`GET …/input`, refreshed on `input.*` events) with edit
   (restores the draft), move up/down, steer now, remove and Send next when held; slash completion from the
   manifest's `slash` names (↑↓, Tab completes, Enter runs; `/search`, `/model`, `/rename` take an argument);
   pastes of 500+ characters collapse to `[Pasted ~N tokens]` markers sent as `pastes`; pasted images and (native)
   dropped image files are sent as `images`, other dropped files insert `@path`; user bands show paste and image
   chips.
5. **Done 2026-12-05** (`src/rows.rs`): "Load older messages" (`GET …/message?before=&turns=1`, also
   `turn.load_older`); user turns fold to one band (tools · duration · status glyph) and back, plus
   `turn.fold_all_but_last` / `turn.unfold_all`; `session` and `message_session` calls are sub-agent cards (state,
   agent colour, title, model/duration or failure, `open ↗`), a child session opens with "Back to <parent>"
   (`nav.back`, `nav.root`); diagnostics from turn summaries (errors with HTTP status, recoveries) and the live
   `session.error`; tool output keeps its last 30 lines with show all, and a `raw` view of arguments and output;
   Mermaid fences render (rune-kit `mermaid`).
6. **Done 2026-12-05** (`src/layout.rs`): tab groups with their own strips; `⋯` and the palette split right or
   down, move tabs between groups, focus and close groups (one split direction, up to four groups, instead of
   NSH's nested tree); file tabs (read-only, line numbers, Markdown preview/source) from the Files pane, diff tabs
   (staged and unstaged) from the Git pane, whose rows also stage/unstage; a session in a group that is not focused
   shows its own live timeline. The right sidebar's Session info (status, agent, model, directory, turns and calls,
   tools used, children, token totals, context in use). Header: Record, `● N` notifications (a list of finished and
   waiting sessions, mark all read) and Manager (state from `GET /api/manager`; opens its settings).
7. **Partly done 2026-12-05**: the provider usage popup (`GET /api/usage`: plan, per-window bars, reset countdowns,
   notes, Refresh); `project.add` opens a folder picker (`Tx::open_folder`) and `POST /api/project`;
   `project.remove` confirms and `DELETE`s; project order already moves from the palette
   (`POST /api/project/{id}/move`). **Dictation** (`src/voice.rs`, `voice.dictate`, the composer's mic): the first
   press records 48 kHz mono through `rune-media`, the second makes a 16 kHz PCM16 WAV and posts it to
   `/api/voice/transcribe`, and the text lands in the composer (native only; the browser build reports it as
   unavailable). **Not done in this step: the recorder** (plan 54: capture lease, chunked PCM upload, durable
   transcript, recovery) — a separate, large feature.
8. **Not started: phone and iOS.** NSH has phone layouts (plan 05 scope), a PWA over Tailscale and an iOS app
   (Mac Catalyst / native). Rune has no phone layout here and no iOS project; this needs design work against the
   mobile scope before code, and it is the gate for switching the defaults.

## What exists

- `nexus-rune/`: one Rust crate, built natively (macOS window) and to wasm (browser). Rune is pinned to `dev` rev
  `e071ec47` together with its `[patch.crates-io]` list; the toolchain is Rune's (`rust-toolchain.toml`, 1.99.1).
  `references/rune` (gitignored) is a checkout of Rune for its docs and its `scripts/web-build.sh`.
- Modules:
  - `net.rs`: the Core contract NSH and the TUI use: `/api/info`, `/api/snapshot`, `/api/event` with durable
    cursors, backoff and resync; JSON calls plus a binary-body call (`/api/voice/transcribe`). Native reads
    `daemon.json` (token to loopback only); the web build is same-origin and is served by the NSH host
    (`nexus-nsh/scripts/serve.mjs --static`), which adds the token.
  - `model.rs`: the reducer (projects, sessions incl. `parent_call_id`, status, messages, live deltas, turn
    summaries with usage/errors/recovery, approvals, questions, `starting`), with unit tests.
  - `rows.rs`: the timeline rows (user bands, Markdown, activity groups, tool rows, thoughts, sub-agent cards,
    diagnostics, footers, older-page row), pure and tested.
  - `app.rs` (state, sync glue, actions) and `ui.rs` (the view).
  - `panes.rs` (session switcher, Files, Git), `pickers.rs` (composer pickers, starting card), `commands.rs`
    (manifest commands, palette, rename/confirm dialogs), `settings.rs`, `compose.rs` (send modes, pending inputs,
    slash, pastes/images), `layout.rs` (tab groups and splits), `voice.rs` (dictation), `fmt.rs` (formats),
    `icons.rs` + `icons/` (NSH's SVGs, `stroke="currentColor"` so Rune tints them).
- The shell, drawn with plain Rune `row`/`col`:
  - top bar (48 px): panel toggle, Sessions/Files/Git tabs, Record, `● N` notifications, Manager, right-panel
    toggle; `window_drag`, after the macOS traffic lights (`titlebar_inset`);
  - project rail (40 px): `position` order without inactive projects, `projectLabels` initials, the four
    `projectCounts` corners (`*` past nine, a hairline when all are zero), current/active/quiet label colours; a
    click selects the project or toggles the sidebar on the current one; usage, add and settings icons at the foot;
  - sessions sidebar (272 px, current project): New session, Search ⌘K, rows with status slot (◆ / spinner / chat
    icon), `⌥ branch` from `/api/project/{id}/worktrees`, relative time and child count, Show archived;
  - tab strip per group (status, title, ×), `+`, `⋯` (split/move/close); ⌘W, ⌥], ⌥[;
  - timeline: NSH's grouping and footer; user bands with `steer · #n · 09:40` meta; reading column capped at
    946 px; rows memoised one by one, live deltas rebuild only live rows;
  - composer: NSH's placeholders, agent (agent colour) · model and provider · effort, context use, mic, send or a
    stop square, the mono location line (`~/repos/nexus ⌥ branch`, `Working · 1m 10s`); approvals and questions
    docked above; pending inputs, slash list and pickers stacked over it;
  - right sidebar (Session info) and the Settings page in the centre column.
- `NEXUS_RUNE_SESSION=<id>` (native) opens a given session first, for headless snapshots.

## Still to port (gap list)

- **Step 7 remainder:** the recorder (plan 54). Dictation on the web build (`getUserMedia`).
- **Step 8:** phone and iOS layouts, the PWA/iOS hosts, then flipping `nexus web|macos|build` to Rune and retiring
  the NSH launch paths (the NSH code stays in the tree as the reference).
- Smaller gaps recorded where they were found:
  - step 2: the switch-cost confirmation (`…/switch-cost`, K9), the new-session preview of the context before the
    first send, toggling skills/MCP/tools there;
  - step 3: client preferences not persisted (theme/sidebar/detail reset per launch), provider sign-in, MCP server
    editing, agent model pools, notifications.sound, the scroll bar and message rail rows;
  - step 4: the pending row's keyboard flow (↑ from an empty draft), prompt history (Ctrl+R), @ mentions, image
    previews in the timeline, dropping files on the web build;
  - step 5: the sticky user header, `session.notified`/directory-change diagnostics from stored events;
  - step 6: dragging tabs, nested splits, editing and saving files, terminal and browser tabs, the Manager call
    itself (dropdown, voice, cards; only its settings and indicator exist), Git commit/branch actions;
  - onboarding, the inspector, provider login flows, voice output (`session.speak`) and the mobile surfaces.

## Verified

- `cargo test`: 19 unit tests (reducer, rows grouping/folding/footer, rail labels and counts, formats, WAV header,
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

## Reference numbers

The wasm is about 14.2 MB (5.1 MB gzip) with Mermaid included; a headless frame took about 2.6 ms CPU at p50 on a
~1000-node timeline before the NSH layout.

## Next step

Step 8's design pass: Rune's phone layout against the mobile scope in plan 05, and the iOS host. The recorder
(step 7's remainder) can land independently; both need the user's steer on scope.
