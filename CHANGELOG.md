# Changelog

## Unreleased

- Add named agents under General, first on the project rail: Nex runs your coding work (the Manager until now), Annie helps with everyday things and Knuth looks after WhatsApp. Each has its own character, conversation and memory, and they can ask each other. Your Manager's memory and character move to Nex (Rune).
- Ask an agent to watch for something, such as rain in the evening, and it tells you only when it applies or when it could not check.
- Add a Board of tickets for work that outlives a session, per project and across projects, on desktop, web and phone. An agent keeps its ticket up to date, asks for your decision there, and only you move a ticket to Done. Answering continues the work, in a new session if the old one was archived. Tickets are Markdown files in `~/.nexus/tickets/`.
- Let the Manager do small jobs itself: run commands, read and edit files, clone a repository and open it as a project. It starts a session for real coding or long work. New Manager conversations work from your home folder; open ones keep their old tools.
- Ask for a spoken yes before the Manager does something it recognises as risky, such as pushing commits. It recognises risk by patterns, not with a sandbox, so it can miss one, for example inside a script. The Manager no longer opens permission prompts; a `deny` rule still denies.
- Let the Manager continue on a second model when the first fails before answering. The default is `codex/gpt-6-luna`, used only if you are signed in and accepted its Manager privacy notice; set `[manager] fallback_model = ""` to turn it off.
- Give the Manager a soul file and a lasting memory, and show what the voice assistant is told in the context view.
- Pass your exact words from the voice assistant to the Manager, let it ask you the Manager's questions, accept short spoken answers, and stop it from hearing its own voice as yours.
- Keep an orchestrator's sub agents running when you interrupt the orchestrator.
- Fix attaching to your own Chrome through its WebSocket address.
- Stop commands, terminals, external workers and the `code` tool from inheriting files and connections that Core has open.
- A new look on desktop, phone and in the terminal, with subtle corners. Sessions that need you and that work come first, rows show only a branch or worktree that is not main and how many subagents work (`2/12`), and session tabs share the top bar. The phone's dark theme is black.
- Make long session lists faster, and keep unsent drafts across reloads in the phone web app (Rune).
- Mark sessions that have background commands running (Rune).
- Show the context percentage above the send button, and move sync and publish into Source Control (Rune).
- Quieten the notification badge in both clients; in Rune, a middle-click marks everything read.
- Take test, lint and build results out of the line under each reply. Its details only say `Code changed since checks ran` when that applies (Rune and TUI).
- Return to the sent message when you scroll back down, and mark worktrees of submodules, in both clients.

### Not verified

These were not checked before the release:

- The Manager's new tools and spoken confirmation in a live voice call.
- The new phone design on a physical iPhone.

## [0.27.0](https://github.com/nottherealsanta/nexus/compare/v0.26.0...v0.27.0) (2027-01-02)


* release notes for 0.27.0 ([cdd0171](https://github.com/nottherealsanta/nexus/commit/cdd01713c2755ec64f582300b52c3b5ced4d26a4))


### Features

* **routines:** Annie takes everyday reminders and weather; whole WhatsApp path ([65bf70c](https://github.com/nottherealsanta/nexus/commit/65bf70cea7338a0eb78cb49a754ea3c1814ba416))
* **routines:** asked routine changes need user-word overlap; keep the user's door through asks ([1682f52](https://github.com/nottherealsanta/nexus/commit/1682f5258effdf0ba0e77f22116d573f63586d10))
* **routines:** explicit look-only allow list for runs; refuse browser without authority ([00e1687](https://github.com/nottherealsanta/nexus/commit/00e1687616316ef567837d2337b1dc84c036e763))
* **routines:** General-agent routines, routine tool, outbox and telling ([a5a9924](https://github.com/nottherealsanta/nexus/commit/a5a9924468def919ce2b89eb457562e4c539091f))
* **routines:** taint routine run sessions and the conversations they tell ([87eecb9](https://github.com/nottherealsanta/nexus/commit/87eecb96c7390608332850a725628fe3fea1cc10))
* **routines:** tell the user when a routine cannot start or runs late, once a day ([da67ab9](https://github.com/nottherealsanta/nexus/commit/da67ab97da4b9a3c14e0435d832662d13c1adbb7))
* **weather:** exact Open-Meteo forecast tool for Annie's location toolbox ([a3a91d5](https://github.com/nottherealsanta/nexus/commit/a3a91d5e395f6b245db93079ed725634d15e2dfa))


### Bug fixes

* allow platform-dependent mode_t casts in nx-files Stat on Linux ([5d549b3](https://github.com/nottherealsanta/nexus/commit/5d549b367c1324f901ada9d7e78364f868cca4d6))
* **automations:** recompute stale due times and reset routines on write or delete ([a6526d0](https://github.com/nottherealsanta/nexus/commit/a6526d0b882974d14dd13261b29ad3e2f37d5fc5))
* avoid Linux-only clippy unnecessary casts in nx-files Stat ([0b88a29](https://github.com/nottherealsanta/nexus/commit/0b88a2948c453fb6a1e4b6e671cecb12cd35dc5e))
* **outbox:** check and append routine messages under the service admission lock ([8a6cba7](https://github.com/nottherealsanta/nexus/commit/8a6cba760243777f7616def9c1b44d4afd7984d2))
* **perf:** do not log waiting requests as slow below wait plus one second ([4f81cee](https://github.com/nottherealsanta/nexus/commit/4f81cee663f38fa486ff6236389de72de9a13224))
* **routines:** a broken agent file blocks routine starts even when a built-in falls back ([d8b2600](https://github.com/nottherealsanta/nexus/commit/d8b2600273f6c01fadc9ca337128e2780c832bcd))
* **routines:** ignore checking and time words in the routine overlap check ([50c8806](https://github.com/nottherealsanta/nexus/commit/50c8806ec8bc10fe70379340eb5539e2b5467e92))

## [0.26.0](https://github.com/nottherealsanta/nexus/compare/v0.25.0...v0.26.0) (2026-12-27)

- Rewrite Core in Rust: one `nexus` binary with the same commands, API and database. It opens your sessions, settings and sign-ins unchanged. Python remains only in a small companion for the `code` tool, your own tools and the voice models. Lists and sessions open faster with several clients connected, and long sessions use less memory.
- `nexus update` moves an installed 0.25 to the new Core. In a checkout, `NEXUS_CORE=python nexus restart` goes back to the Python Core on the same data.
- Send less tool output to the model: Bash results are clipped at 8,000 characters (the full output stays retrievable), `grep` can show the lines around each match, and a finished job's notice leaves out output the agent already read.
- Delete worktrees that contain submodules, and refuse when a submodule has commits that exist nowhere else.
- Store a recording's transcription state only when it changes.
- Add an Android tablet client, built with `nexus android`: the desktop layout, as a client of a Core on your own network. Not yet tried on a physical tablet (Rune).

### Not verified

These were not checked before the release:

- Codex with images, interrupts, sub agents or models other than GPT-6.1 Terra, and a new sign-in with any provider.
- Speaking aloud, a live microphone and Manager voice calls on the new Core.
- Days of continuous running, and database clean-up on a database of several GB.
- The complete test suite on x86-64 Linux; it passed on arm64 Linux and macOS.

## [0.25.0](https://github.com/nottherealsanta/nexus/compare/v0.24.0...v0.25.0) (2026-12-25)

- Fix sub agents being launched twice when an agent started several in the same message as another tool call.
- Show Claude's usage-limit resets in provider usage again: Claude hides them from the old CLI version Nexus reported.
- Use several accounts per provider, each with its own sign-in, models and usage: add, rename and remove them in Rune or with `nexus login <provider> --new`; the TUI shows their labels (Rune and TUI).
- Add a Source Control panel: stage files, hunks or lines, commit, sync, branches, stashes, history, blame and conflicts (Rune).
- Open and edit files outside the workspace on the machine Core runs on, and open file links as tabs and outside folders in the system file manager (Rune).
- Add Quick Open on `⌘P` for recent files, fuzzy workspace search and absolute paths; the command palette moves to `⌘⇧P` and Markdown preview to `⌘⇧V` (Rune).
- Show Git, unsaved, tool-edit and compare changes in one diff viewer, inline or side by side, with word highlights (Rune).
- Expand the editor with Find in Files, multiple cursors, line editing, Live and Rich Markdown modes and editor settings (Rune).
- Create, rename, duplicate, move and trash files and folders in the Explorer (Rune).
- Open images, video, audio and PDFs from any folder, with image zoom and pan (Rune).
- Interrupt with a message you already sent as a steer: queued messages have **Steer**, steers have **Interrupt**, and `i` does it in the TUI (Rune and TUI).
- Draw Mermaid diagrams that an agent wrote in a code block without the `mermaid` tag (Rune and TUI).
- Add a **Continue** button in place of the context meter after an interrupted or failed turn (Rune).
- Move the Manager's dots to the right of the header: hovering twinkles blue to start a call and turns red to end one (Rune).
- Show a worktree icon before the path under the message box, and nothing in an empty session list (Rune and TUI).
- Fix Mermaid diagrams and code highlighting in the web app: the build left out the files that draw them (Rune web).
- Fix starting a Manager call crashing the web app (Rune web).
- Fix the header sometimes offering **Start Manager call** again although the call had started (Rune).
- Fix a sent message that could stay on screen twice, once as "sending…" (Rune and TUI).
- Fix Rust lookups that could stay empty when a project file changed while the language server was loading.
- Warn when the disk is nearly full, start no new turns below 2 GB, and end a turn stopped by a full disk so it can be continued. A banner names the free space and can list the largest build folders (Rune and TUI).
- Add **Needs me**: one list across projects of sessions that wait for you, failed, finished or are ready for review, with **Mark seen**. Results you have not seen stay marked on every device and are not archived; on the phone they are listed as New results (Rune).
- Show under each reply which tests, linters and builds really ran, whether they passed and whether the code changed since (Rune and TUI).
- Make worktree and model lists answer at once instead of after a second or more.
- Shorten Core pauses: background clean-up no longer holds the database for up to seconds.
- Refresh the desktop design, including the composer, waiting notice and code blocks (Rune).
- Redesign the phone app: open pages without boxes, large titles, a live dot pattern beside running sessions and the Manager's field at full width (Rune phone).
- Make the phone app feel native: pages slide and follow your finger back, menus are sheets you can drag closed, and the conversation keeps its place when you leave it or the keyboard opens (Rune phone).
- Open the phone app in about a quarter of a second after the first visit, download it once with real progress and **Try again**, and fetch updates in the background until you press **Reload** (Rune phone).
- Scroll and stream smoothly in long conversations on the phone (Rune phone).
- Show provider usage on the phone, under Settings (Rune phone).
- Quote selected timeline text into the composer with a button or `⌘⇧.` (Rune).
- Keep drafts and answers with their own session, stop dictation when leaving the composer, and say when a send or a decision fails (Rune).
- Keep your place when changing timeline detail or loading older history, and remember the detail level (Rune).
- Stop a compaction you started with Esc or Stop, and remove its stopped entry (Rune and TUI).
- Let agents look up definitions and references through language servers from the `code` tool. Off by default; switch, status and install commands are in Settings › Tools and `nexus doctor` (Rune and TUI).
- Show whether ripgrep was found, and how to install it, in Settings › Tools (Rune and TUI).
- Remove the Manager's controls, calls, cards and wake word from the TUI. Manager settings and dictation stay (TUI).
- Redraw less when other sessions stream or change (TUI).
- Make file-name search fuzzy and ranked in every client.
- Show how long the current sub agent run has taken, not the time since the last steer (Rune and TUI).
- Send late shell notices and queued messages to the session that continues after a handoff.
- Fix a session staying busy when interrupted a second time while its turn was ending.

### Not verified

These were not checked before the release:

- The native iPhone app on a real device.
- Dragging the macOS window by its header, and the macOS AutoFill banner.
- Two real accounts of the same provider.
- A real Manager voice call in the web app.
- How much shorter Core's pauses are in daily use.

## [0.24.0](https://github.com/nottherealsanta/nexus/compare/v0.22.1...v0.24.0) (2026-12-21)

- Improve TUI rendering performance with coalesced updates, cached Markdown/layout, and shared timeline rows; render streaming Markdown and bound live thought previews.
- Add paged, multi-question `ask` interactions, clearer activity counts, session status, and completion/needs-input notification sounds in both clients.
- Replace Bark speech recognition with pinned Parakeet Redux in an offline worker, with verified caching, cancellation, timeout handling, and updated voice documentation.
- Use Cohere Transcribe 2 Nano (MLX via pinned `mlx-audio`) for dictation on Apple silicon, keeping Parakeet Redux as the explicit fallback and Linux default.
- Add expirable, content-addressed wire payload storage while preserving durable event envelopes; introduce bounded retention maintenance, protected-session handling, and expired-payload visibility in exports and the inspector.
- Make project MCP entries start automatically for new sessions unless explicitly disabled; document the trust implications.
- Improve NSH project navigation, activity indicators, session restoration, layout, typography, and composer context display.
- Refine TUI and NSH settings, dictation, image handling, and timeline presentation.
- Add a project-based TUI sidebar rail with activity counts, project navigation, and per-project session restoration.
- Add a session/time index for efficient turn-request lookups.
- Archive idle session trees automatically after a configurable inactivity period, while skipping sessions with active turns or pending user input.
- Let users provide custom free-text answers to every `ask` question in the Core API, TUI, and NSH.
- Running `nexus` or `nexus tui` opens the terminal client directly, passing through command-line flags.
- Remove the unused `lfm-voice` folder and Core's `lfm` Manager mode; a config that still sets it falls back to the default mode with a warning.
- Move timeline turn dots beside the scrollbar, show the line scrollbar only on hover, and drop the failed tool-group badge (Rune and TUI).
- Show sub agents as a location-line chip like tabs and shells, widen resource popovers for readability, and drop the root-agent row from the sidebar Subagents list (Rune and TUI).
- Click a kernel to see its details, including its wall-clock last-used time (Rune and TUI).
- Revamp the phone UI to match desktop Rune, including the Manager dot-field animation (Rune phone, PWA and iOS).
- Update `nexus-rune` to the latest Rune framework build.
- Open New session tabs immediately and keep them until closed, preserving their model and picks; add a Show archived toggle at the top of the empty session list (Rune and TUI).
- Make the pasted-image Mark up preview fit the whole image instead of cropping odd aspect ratios (Rune and TUI).
- Add a `mode` to `message_session` (steer, queue or interrupt) so the root agent can interrupt a sub agent mid-tool or queue a message for it.
- Say root agent, sub agent and sub-sub agent in model-facing prompts and tool text instead of parent and child.
- Replace the "Requesting microphone access…" composer overlay with a spinner on the mic after one second (Rune and TUI).
- Give the selected project tile and session rows a distinct sidebar selection colour (darker in dark mode, lighter in light mode), separate from borders (Rune and TUI).
- Wrap long inline code inside the reply column instead of running off the edge (Rune).
- Count a sub agent card's duration up live while it is working (Rune and TUI).
- Drag the left and right sidebars in Rune to resize them, with the widths remembered.
- Tell the model to keep `/btw` side answers short, and redesign the `/btw` window: full question on top, a status chip with spinner, elapsed time and call count, the answer as the main body with Copy answer, tool rows folded once finished, and context folds shown as timeline rows instead of JSON (Rune, TUI and phone).
- Link file paths written as inline code in replies when the file exists, backed by a batch path-existence endpoint (Rune and TUI).
- New GitHub README with screenshots and GIFs of the desktop, terminal and phone apps.

## [0.22.1](https://github.com/nottherealsanta/nexus/compare/v0.22.0...v0.22.1) (2026-12-04)


### Bug fixes

* restore NSH release type checking ([92bef34](https://github.com/nottherealsanta/nexus/commit/92bef34c58f2b476601590910939ee653e5e8c7c))

## [0.22.0](https://github.com/nottherealsanta/nexus/compare/v0.21.0...v0.22.0) (2026-12-04)


### Features

* **core:** automations — scheduled, condition-gated agent runs (plan 56) ([3687d51](https://github.com/nottherealsanta/nexus/commit/3687d51c5c87416b025166f2e198b1585edeb943))
* **nsh:** theme, type scale and composer polish ([7e41eae](https://github.com/nottherealsanta/nexus/commit/7e41eaefff749bff744822f05d750a9c3fb47028))
* **prompts:** file edits must use the editing tools, not the shell (plan 60.1); plan 60 line-range edits ([cf308ff](https://github.com/nottherealsanta/nexus/commit/cf308fff141fad860195b28c1de453a7493c244d))
* **ui:** one list modal for Tools, Skills, MCP and Kernels and shells ([6c088dd](https://github.com/nottherealsanta/nexus/commit/6c088dd5c22f7151cdaa9a7c6ce0fc925996d101))


### Bug fixes

* **nsh:** capitalize unmapped tool names in activity rows (Skill) ([e1a5ecd](https://github.com/nottherealsanta/nexus/commit/e1a5ecdff22012ca46f04bab5819a5926666e816))


### Performance

* **core:** keep turn bookkeeping, context bodies and wire compression off the loop; fit Claude Direct images ([5023a6c](https://github.com/nottherealsanta/nexus/commit/5023a6cc1626eee040737423c3c067d86416ec3d))
* **core:** loop-side reads no longer wait for the store's write lock ([6d9b216](https://github.com/nottherealsanta/nexus/commit/6d9b2160fa3b85f7fa9fec3ed60f1c379dedf4a7))
* **core:** store tool output once; cache search-service status probes ([d01fde6](https://github.com/nottherealsanta/nexus/commit/d01fde6d86404059b0b6a6b5b922c0f43c63ea71))
* store user images once, by reference (API 1.7) ([69f907e](https://github.com/nottherealsanta/nexus/commit/69f907e216fcfafeb9ebf18dd6452ca6ad27436b))

## [0.21.0](https://github.com/nottherealsanta/nexus/compare/v0.20.0...v0.21.0) (2026-11-28)


### Bug fixes

* keys no longer dropped after a timed-out terminal probe; new-user polish ([354937b](https://github.com/nottherealsanta/nexus/commit/354937bb728cfec30e9ace181332cb4ca82de99c))

## [0.20.0](https://github.com/nottherealsanta/nexus/compare/v0.17.0...v0.20.0) (2026-11-28)


### Features

* add experimental native Claude subscription provider ([f01c568](https://github.com/nottherealsanta/nexus/commit/f01c56860c8a36a681da8ab7bbdda19659195aaa))
* claude-direct fixes, header and timeline polish, green CI for 0.20 ([e44c6a0](https://github.com/nottherealsanta/nexus/commit/e44c6a0ac690d80f88ad17d9b3cf4bf2716e0818))
* improve agent settings and session interactions ([ac11c46](https://github.com/nottherealsanta/nexus/commit/ac11c4641ac2850c8272e2e6419a2e10efbea89b))
* improve question choice interactions ([9e7261c](https://github.com/nottherealsanta/nexus/commit/9e7261cca6ff491dce16647150ee9d850ef95b7f))
* **tui:** message rail at the timeline's right edge (NSH partial) ([2e0067e](https://github.com/nottherealsanta/nexus/commit/2e0067eddb76e7c18b76f1bcb939afcaf9cc52f5))
* **ui:** TUI and NSH design polish ([06e5cc4](https://github.com/nottherealsanta/nexus/commit/06e5cc4a1d7a71a0283406d69883f769eb0fd162))
* update search services and client experiences ([b70abcb](https://github.com/nottherealsanta/nexus/commit/b70abcb2bb31eb3547fda1ead0e16094b398058c))


### Bug fixes

* **tui:** screenshot seed marks homes onboarded ([ded9ac7](https://github.com/nottherealsanta/nexus/commit/ded9ac7b0085851d7da2885ec04f01f8040290b2))

## [0.17.0](https://github.com/nottherealsanta/nexus/compare/v0.16.0...v0.17.0) (2026-11-24)


### Features

* **core:** update Nexus from a release or a checkout ([ed7c96c](https://github.com/nottherealsanta/nexus/commit/ed7c96c70cdadc31f5d17ec7f16dfc6fb381bbc2))

## [0.16.0](https://github.com/nottherealsanta/nexus/compare/v0.15.0...v0.16.0) (2026-11-23)


### Features

* **nsh:** phone tool summaries and persistent tabs ([d59643b](https://github.com/nottherealsanta/nexus/commit/d59643be27eef5589b7e5f2d1c249e065b70c683))
* **workers:** Antigravity ACP children default to Auto ([d5ff3cc](https://github.com/nottherealsanta/nexus/commit/d5ff3ccd91e859eccaf9ab2c17cdd04d8224d765))


### Bug fixes

* **mcp:** report signed_in only after the server reconnects ([cf0b1bb](https://github.com/nottherealsanta/nexus/commit/cf0b1bbe38dfb124adef7d25d368675ed68d0242))
* **tui:** sessions in two worktrees no longer alternate ([8b8e52b](https://github.com/nottherealsanta/nexus/commit/8b8e52b211c53fd97b9635ececc1053811b13ebd))
* **workers:** resumed Antigravity children follow the Auto default ([200582a](https://github.com/nottherealsanta/nexus/commit/200582acdd093ecf4179a57eae303322bf1b002b))

## [0.15.0](https://github.com/nottherealsanta/nexus/compare/v0.14.0...v0.15.0) (2026-11-23)


### Features

* add onboarding, remote MCP, and external worker improvements ([dbc87f8](https://github.com/nottherealsanta/nexus/commit/dbc87f8decdd6e76ab84be6f38f1004ad3ac9232))


### Bug fixes

* **core:** unblock v0.15 release validation ([#106](https://github.com/nottherealsanta/nexus/issues/106)) ([de2d746](https://github.com/nottherealsanta/nexus/commit/de2d74637a939914be7da415fa144f2c12b088e1))
* **tui,nsh:** New session from a worktree session stays on the draft ([077af1d](https://github.com/nottherealsanta/nexus/commit/077af1da863ac22e573634fc36212b71e8c9bbd8))

## [0.14.0](https://github.com/nottherealsanta/nexus/compare/v0.13.0...v0.14.0) (2026-11-18)


### Features

* **api:** GET /api/session/{id}/open bundle, turns with older message pages, context summary ([1c9b94e](https://github.com/nottherealsanta/nexus/commit/1c9b94e3e56ce596883853eff72c1752a11011f3))
* **bench:** fixture generator and nexus bench ([13cbdba](https://github.com/nottherealsanta/nexus/commit/13cbdbaa155092f1e270ac1e5df2296f71562960))
* **core:** start sessions from a worktree notice ([0e661cb](https://github.com/nottherealsanta/nexus/commit/0e661cbc5e76991b66a5ed9f242a444b687dcd0b))
* **nsh:** open sessions with one /open request; older pages bring their turns; context summary ([bd6b53b](https://github.com/nottherealsanta/nexus/commit/bd6b53b41fd96e960842a3aca7ddfb717a10dd88))
* **perf:** request timings, event-loop stall watch, nexus perf; plan 50 ([e3e4149](https://github.com/nottherealsanta/nexus/commit/e3e4149efc91a6d940c6b1076c1fa8cf314bcdba))
* **store:** writer thread, read-only reader pool and async facade; hot read routes and retention off the loop (plan 50 1a) ([011b941](https://github.com/nottherealsanta/nexus/commit/011b9413729746f50213a5558aae4154f64709c2))
* **tui,nsh:** draft then fixed context header, worktree switch and Markdown links ([ed82428](https://github.com/nottherealsanta/nexus/commit/ed82428f030d849328c4301deee88a713730b15f))
* **tui:** open sessions with one /open request; older pages bring their turns ([c4978b9](https://github.com/nottherealsanta/nexus/commit/c4978b9e08e3fde3c5521a51201e6931c810b222))


### Bug fixes

* **claude:** send user and tool images as Agent SDK image blocks ([ebc7dce](https://github.com/nottherealsanta/nexus/commit/ebc7dceac97a3c2fe92b14b2b97b24ee1d397ca8))
* **store:** read_transaction ends cleanly when sqlite already rolled back; test read-route write fallback ([40b7ba1](https://github.com/nottherealsanta/nexus/commit/40b7ba12222b460c97f8f3cae12f8236881e2a62))
* **tui,nsh:** use triangular activity group markers ([25e166f](https://github.com/nottherealsanta/nexus/commit/25e166faa1eee992c914f407851cbbd2bdb0c1b8))


### Performance

* **core:** file search, directory listing and file reads off the loop; loop-stall test watchdog; deterministic waits ([e16db20](https://github.com/nottherealsanta/nexus/commit/e16db20a5693ee006b21a92dc1c7afb4f8d5d9e9))
* **core:** models.dev catalog parse and MCP SDK import off the loop; stall marks after merging A-E ([d0d74ab](https://github.com/nottherealsanta/nexus/commit/d0d74abfba53b013226870894d6025d42f27c6d2))
* **core:** orjson for API responses and SSE frames; large bodies encode off the loop ([fcd0b9c](https://github.com/nottherealsanta/nexus/commit/fcd0b9c242be9b72997db09d86192f13756e351c))
* **files:** per-root in-memory index for @ file search; benchmark script; plan 50 phase 3 decision ([0ee7941](https://github.com/nottherealsanta/nexus/commit/0ee79416b9eecdcc4e9dad76514910c8c1f406be))

## [0.13.0](https://github.com/nottherealsanta/nexus/compare/v0.12.0...v0.13.0) (2026-11-16)


### Features

* **bash:** pipeline exit status for background jobs (plan 44) ([7ad8c66](https://github.com/nottherealsanta/nexus/commit/7ad8c661550120e9eb337c28fe192a48b35982ba))
* **composer:** questions in the composer slot (plan 47), NSH/TUI look and docs ([2579f65](https://github.com/nottherealsanta/nexus/commit/2579f6557e1fba18f1f7267f60a7f1d13e6a92ab))
* **core:** wait for the network instead of exhausting or falling back; fallbacks last one turn (plan 34) ([b1a434c](https://github.com/nottherealsanta/nexus/commit/b1a434c61e2aec29baf440a0b4b89ed869fcfa9d))
* **nsh:** list-slots timeline rebuild and scroll fixture ([da302ff](https://github.com/nottherealsanta/nexus/commit/da302ffa2674bcff9fccc60b7558498a5671a5cc))
* **nsh:** pending working row for /continue and sends, queued while Core is down, Retry after 10 s (plan 37) ([03dcdb4](https://github.com/nottherealsanta/nexus/commit/03dcdb44c7138abc7e18d2e00877bf22528eebb9))
* **sidebar:** worktree header only for two or more sessions, in both clients (plan 39) ([8cddc70](https://github.com/nottherealsanta/nexus/commit/8cddc70624a578636439948af62beecd5574d0f0))
* **theme:** distinct selection and neutral focus tokens, with captures ([f2fabbb](https://github.com/nottherealsanta/nexus/commit/f2fabbb98002a39e73032f2fc0b9809c01508927))
* **tui:** pending working row for /continue and sends, queued while Core is down, Retry after 10 s (plan 37); Core: existence check ([7508815](https://github.com/nottherealsanta/nexus/commit/7508815def6272e2cfd63644ffd041b1fc17bd2e))
* **zmx:** pre-trust a Nexus project folder in Claude Code's config ([0496ef5](https://github.com/nottherealsanta/nexus/commit/0496ef562262b3a69653618e631eb0d81a433daa))


### Bug fixes

* **layout:** dropped tabs restore quietly; drop the unused restore string (plan 45) ([0f3a5c9](https://github.com/nottherealsanta/nexus/commit/0f3a5c9ab57d88868de3b9efe6d55e3eada33c0b))
* **nsh:** correct pending turn types for release check ([8ca7eba](https://github.com/nottherealsanta/nexus/commit/8ca7eba6e6e7a8a60937b0d7aff020a043b2d53c))
* **nsh:** Manager indicator scrim hole in window space; four-state captures (plan 28) ([2ce3f36](https://github.com/nottherealsanta/nexus/commit/2ce3f36e8182a2fef47c354b9be07b7f24511c6d))
* **nsh:** mount the project MCP panel in the new-session view; drop the debug test ([abbdb84](https://github.com/nottherealsanta/nexus/commit/abbdb84e5be3308b67f9837d0d30f7a925171cfa))
* **tabs:** remove superseded navigation.panel, toast dropped tabs on restore, headless input tests (plan 45) ([f026a8a](https://github.com/nottherealsanta/nexus/commit/f026a8a10038163d6f929dfe697aef452527ac86))
* **tabs:** square tab corners (plan 45) ([90a59fd](https://github.com/nottherealsanta/nexus/commit/90a59fd99699bbed1342956e6f278024ab850728))
* **tui:** effort and footer model agree with NSH for ZMX children; sync ZMX M0 boxes, confirm D5 (plan 06) ([cbfd356](https://github.com/nottherealsanta/nexus/commit/cbfd35678e713a10206c59017f5886e744b296c5))
* **tui:** tolerate null strings in messages, report a failed message load, dump-frame waits for the opened session (plan 10); NSH inherited rail ([3ef0d21](https://github.com/nottherealsanta/nexus/commit/3ef0d219fa999d13510c90fe668736c4a3658220))
* **ui:** pending row repaints on queue/cancel, plain text in NSH; plan 37 status and captures ([7888ede](https://github.com/nottherealsanta/nexus/commit/7888edeffacf1f3d028778c00303d0456e45635c))
* **workers:** probe reads its default timeout at call time ([5fb8628](https://github.com/nottherealsanta/nexus/commit/5fb8628efcbc176083be779bcb0c1c6fb2854093))

## [0.12.0](https://github.com/nottherealsanta/nexus/compare/v0.11.0...v0.12.0) (2026-11-09)


### Features

* **nsh:** add terminal launcher and align shared UI with Rust TUI ([c38bc3c](https://github.com/nottherealsanta/nexus/commit/c38bc3cb2a13d44f3030f4d9fc3ec7d4a5266347))
* **ui:** polish shared terminal layouts and Mermaid rendering ([4f17eb9](https://github.com/nottherealsanta/nexus/commit/4f17eb953a75a7970651fe8422689bcb0345bf63))
* **ui:** sidebar selection takes the project rail's active block and bar (PLAN 15.5) ([1987c42](https://github.com/nottherealsanta/nexus/commit/1987c42c13c91d544964f11571c1755a6537e31a))


### Bug fixes

* clear error when no agent loads; restart the daemon on update ([e617f04](https://github.com/nottherealsanta/nexus/commit/e617f048b426d4cee481a3a6cb012c5714e6cb86))
* harden terminal resources and finish editor regression coverage ([3805fe9](https://github.com/nottherealsanta/nexus/commit/3805fe97028f54dc28aef888e93775f23c3a59fd))
* **install:** retry transient release downloads ([485bdde](https://github.com/nottherealsanta/nexus/commit/485bddee6c5bf973d74c6ff4bc5c5e002e6236db))

## [0.11.0](https://github.com/nottherealsanta/nexus/compare/v0.10.0...v0.11.0) (2026-11-05)


### Features

* add audio map and storyboard for promotional track; remove unused image assets ([99f7f97](https://github.com/nottherealsanta/nexus/commit/99f7f974cd303e79d45331a40b7828613299ff70))
* add idle archiving and free-text ask answers ([2f84c9a](https://github.com/nottherealsanta/nexus/commit/2f84c9a08fbc904885ca98d7a25637bcbef6f5ec))
* add provider usage snapshots ([76693c6](https://github.com/nottherealsanta/nexus/commit/76693c61fc3cc2d9b0f7806f5e9e1f151938adb1))
* **core:** retain wire payloads with bounded expiry ([26704a2](https://github.com/nottherealsanta/nexus/commit/26704a263c4a5ab2f7f728daf656545f2c0a068b))
* **editor:** add the file panel and vendored code editor ([39dd1e7](https://github.com/nottherealsanta/nexus/commit/39dd1e7bda47573b6542bed1f2f6919f6d8bd849))
* improve context handling and align TUI and NSH ([151c94c](https://github.com/nottherealsanta/nexus/commit/151c94c9e502b0f2cbf36b817036f49443743bb1))
* **nsh:** add macOS and iOS targets and connect to Core directly ([77431d2](https://github.com/nottherealsanta/nexus/commit/77431d268b89736e4231ed911072dba11f92df6e))
* **nsh:** Add the Void palette overlay ([2f30aa7](https://github.com/nottherealsanta/nexus/commit/2f30aa7ed37f799f1a3bb05a73ba94f27ab9d060))
* **nsh:** Adopt the Void chrome and layout ([51a9c47](https://github.com/nottherealsanta/nexus/commit/51a9c47a58eec10dbdd4b71fb773a1a04798640e))
* **nsh:** Apply the Void design's second pass ([2de1037](https://github.com/nottherealsanta/nexus/commit/2de1037bf78c295f801be9f6f5b569b9b9502846))
* **nsh:** Bring the timeline closer to the TUI ([c1d816a](https://github.com/nottherealsanta/nexus/commit/c1d816a9246faf212e0caf451ed54135559481c1))
* **nsh:** Discover the local Core token on macOS ([5d74e03](https://github.com/nottherealsanta/nexus/commit/5d74e03cae32a1981257341d39520447bc64fe5d))
* **nsh:** Drop the macOS Connect screen and Core button ([f9f0a88](https://github.com/nottherealsanta/nexus/commit/f9f0a886af0298474f001c556500375bbee1794a))
* **nsh:** Give the composer dock a top edge ([c57d095](https://github.com/nottherealsanta/nexus/commit/c57d09527992fbcd522a9ebbdf2020f4a5513a01))
* **nsh:** improve project navigation and session activity ([a437b45](https://github.com/nottherealsanta/nexus/commit/a437b455e22c704d2f46ad3a126a0533b016e745))
* **nsh:** Keep the reading column on the left ([46daa18](https://github.com/nottherealsanta/nexus/commit/46daa180c2bb1bd53b8e0c5c476a6017a9d1bc8b))
* **nsh:** Polish the timeline, composer and chrome ([d6b1f2c](https://github.com/nottherealsanta/nexus/commit/d6b1f2c35a40489656d45a06b1408d87c4a0efeb))
* **nsh:** Use Geist for interface text and Monaspace Argon for code ([31326df](https://github.com/nottherealsanta/nexus/commit/31326df1782d66bbf709152e0b82d82e4d89b9a7))
* plain nexus and nexus tui open the terminal client ([8622de5](https://github.com/nottherealsanta/nexus/commit/8622de5a4a2666987d3f63cd498cb23a6608717a))
* project MCP opt-out and web timeline parity ([be9c568](https://github.com/nottherealsanta/nexus/commit/be9c568a26b0ce3b9d77a2022cbdb0e86c2f1f8d))
* promo ([06167c1](https://github.com/nottherealsanta/nexus/commit/06167c12eb0a20c857befc959e752666eddd003e))
* rebuild Settings as one two-pane dialog in TUI and NSH ([66b4564](https://github.com/nottherealsanta/nexus/commit/66b4564e25ebf55ad56749542bcbb5c578aaf572))
* Reclaim queued input on interrupt ([101f62b](https://github.com/nottherealsanta/nexus/commit/101f62b267107f9649723d6eb3fea94e601e8a4c))
* **tui:** Confirm before removing a pending input ([d49f812](https://github.com/nottherealsanta/nexus/commit/d49f812d8f83ebee022ee8c9fb251eb25727ff68))
* **tui:** navigate projects from sidebar rail ([a701ead](https://github.com/nottherealsanta/nexus/commit/a701ead08a51b1e8931fae4afc08cb795223373f))
* **ui:** improve native phone navigation and rails ([95798aa](https://github.com/nottherealsanta/nexus/commit/95798aa6ec2f9113407a892b615d29e6e4ac55dd))
* **voice:** use offline Parakeet speech recognition ([90e853d](https://github.com/nottherealsanta/nexus/commit/90e853dadac28aba497e155093963d0be22e322e))


### Bug fixes

* Keep the user band's full-message control inside the band ([bf2b5e3](https://github.com/nottherealsanta/nexus/commit/bf2b5e380528872cc30e1e1f5c44a9d4d1058498))
* **nsh:** Draw a chrome rule beside both sidebars and under the band ([8531f86](https://github.com/nottherealsanta/nexus/commit/8531f865fe90d53de3663255ff10eb0bd7c86be3))
* **nsh:** Drop literal backticks from the Connect copy ([aa8ec81](https://github.com/nottherealsanta/nexus/commit/aa8ec8163072d3fd540e5454f97e8cbb44a424cd))
* **nsh:** Let the editor panel take the right slot ([b5241a3](https://github.com/nottherealsanta/nexus/commit/b5241a3b11cbd8715e7068dd0659b133b204161b))
* **nsh:** let the native client reach Core over plain HTTP on a tailnet ([762cd9d](https://github.com/nottherealsanta/nexus/commit/762cd9daff8bb16724e0024ac60d782f41bc9126))
* **nsh:** Treat localhost and loopback as the same Core ([5a9ce8d](https://github.com/nottherealsanta/nexus/commit/5a9ce8d2e4496e351fad00ed36b60b79f435cc15))
* **nsh:** use NSAllowsArbitraryLoads alone for native Core access ([4c5fc91](https://github.com/nottherealsanta/nexus/commit/4c5fc91bbca7bcab4bf86908f90cac4b4d4c61d7))
* preserve Manager Live failures and render the TUI orb ([dc28cb0](https://github.com/nottherealsanta/nexus/commit/dc28cb0d18b3f24dfc32109320dd450beaa6c0ae))
* **tui:** Borrow the focus style before editing the row ([70d57b4](https://github.com/nottherealsanta/nexus/commit/70d57b4de6fb43de3e68dd02bad03d01eed1e8f9))
* **voice:** default to Parakeet Redux ([45ba0f3](https://github.com/nottherealsanta/nexus/commit/45ba0f3393bcdc856e4b477f5802ace609113838))


### Performance

* **core:** index turn requests by session time ([1ed244d](https://github.com/nottherealsanta/nexus/commit/1ed244d8dc9b10c1025b9593ab90fd5efb99fa82))
* **tui:** coalesce frames and cache timeline layout ([948468a](https://github.com/nottherealsanta/nexus/commit/948468aa76cb88be0186b66edee8c55ef4452b65))
* **tui:** optimize timeline rendering and interactions ([ccec95d](https://github.com/nottherealsanta/nexus/commit/ccec95d68c4e7c26266cf2fbaab108723e66b6a4))
* **tui:** reuse the timeline for chrome-only frames ([7849b38](https://github.com/nottherealsanta/nexus/commit/7849b38ad3d35db8bc41774fc46eff229d602358))
* **tui:** share cached timeline lines as Rc ([0d7979f](https://github.com/nottherealsanta/nexus/commit/0d7979f47acbdd1848251b9e13413aafbaefe0f8))

## [0.10.0](https://github.com/nottherealsanta/nexus/compare/v0.7.2...v0.10.0) (2026-10-30)

Nexus 0.10 is a rebuild around a shared Core and an ordered, visible context timeline.

- A terminal client, session trees, subagents, context controls, and approvals.
- Provider integrations, model selection, workspace tools, skills, MCP servers, and hooks.
- Session search, file editing, worktrees, voice features, and migration from old Nexus.
- Release installation with checksum verification for macOS and Linux. The web client requires a checkout.

The detailed changes included in this release follow.

### Features

* agent hot reload events and quarantined user tools (E) ([ba5621d](https://github.com/nottherealsanta/nexus/commit/ba5621d04a31f32e244d6e8bab6922256e206c88))
* API 1.4 (info.code); clients pin 1.4 ([65c7ff1](https://github.com/nottherealsanta/nexus/commit/65c7ff15971ed3a60eb31bba492c9aa38616e9be))
* API-key sign-ins and OpenAI-compatible providers (openai, groq, nvidia, ollama) ([9f6de87](https://github.com/nottherealsanta/nexus/commit/9f6de87f2eb6f38caf974e9f4ef7476e546c43d3))
* built-in editor in both clients (K10): edit, save with revision, reload, files.changed ([44a2f59](https://github.com/nottherealsanta/nexus/commit/44a2f5942a70eac34e13261128579d2eb2af4517))
* **claude:** add the Claude provider through the Agent SDK ([6c3f79a](https://github.com/nottherealsanta/nexus/commit/6c3f79af66152e0c445f0cb1103129ef8a176527))
* clients load older messages, confirm cache-losing switches, show plan limits and tool images (K6, K9, K11, K8) ([a00c6be](https://github.com/nottherealsanta/nexus/commit/a00c6bea41792545b1336528412b557ad7e1e0b4))
* clients offer allow-for-session and deny-with-a-note (K7) ([a27b67b](https://github.com/nottherealsanta/nexus/commit/a27b67bead58d2e7269262c84dbb82a34b294b87))
* clients search sessions through Core, with the matching message (K5) ([762456f](https://github.com/nottherealsanta/nexus/commit/762456f6e2c3b140fb34d243df7fada7d129e29b))
* **clients:** TUI markdown, mermaid, editor, files tab; NSH and core updates ([13651aa](https://github.com/nottherealsanta/nexus/commit/13651aa74fecb295e653006fb4910cb2bdd454eb))
* command hooks (H) ([ad34efa](https://github.com/nottherealsanta/nexus/commit/ad34efa52e8507982161534e61a79dce406607f5))
* complete config, mock provider and context budget foundations ([eb7168f](https://github.com/nottherealsanta/nexus/commit/eb7168fbbec43dfa2a132806cbb9229669ae2f23))
* complete section D tools (grep, glob, ls, multiedit, web, permissions, escalate) ([af5f527](https://github.com/nottherealsanta/nexus/commit/af5f52793fc74a85ff34cb748d343b0a5ea7c185))
* **core:** add durable event cursors and reconnect replay ([419fc81](https://github.com/nottherealsanta/nexus/commit/419fc81fb5ec25a740738a30a5df865961d2f730))
* **core:** add interactive ask tool and question lifecycle ([c7e8e31](https://github.com/nottherealsanta/nexus/commit/c7e8e3136b932d1594d179fd57d35caafea7f3ab))
* **core:** add manual session continuation ([69cc68b](https://github.com/nottherealsanta/nexus/commit/69cc68b528cb459a06cf47837953172651107b52))
* **core:** add on-demand workspace and worktree controls ([cda0907](https://github.com/nottherealsanta/nexus/commit/cda0907821fa7317232b7d17729bfbe187b92ae1))
* **core:** add shared kernels, tool switches, and bash jobs ([c384e1a](https://github.com/nottherealsanta/nexus/commit/c384e1a60eeccd4ad678575079adb0a6b9f80ccf))
* **core:** archive and unarchive session trees ([75be0ce](https://github.com/nottherealsanta/nexus/commit/75be0ce1684ffb77a7da950b4ded6e42f426151c))
* **core:** complete mutation replay, retries and retention ([d7c95e3](https://github.com/nottherealsanta/nexus/commit/d7c95e30c3d9c9d10ac3cd784fb4ffe837b9ff38))
* **core:** enforce file read freshness without edit approvals ([364c5cf](https://github.com/nottherealsanta/nexus/commit/364c5cfc911b2655ea46af3cd35b2084e305bfc7))
* **core:** export session context as Markdown and JSON ([369806b](https://github.com/nottherealsanta/nexus/commit/369806b0e86922373e6ab0212938283578baa0c2))
* **core:** persist session snapshots and instruction files ([0b9423e](https://github.com/nottherealsanta/nexus/commit/0b9423e8487ce7b902d94c38f3b17c6ecee5eb64))
* **core:** recover interrupted turns on daemon startup ([656e71c](https://github.com/nottherealsanta/nexus/commit/656e71c6161e361ca6166b324fbd97d33229f011))
* **core:** report api_version in /api/info ([8339ad8](https://github.com/nottherealsanta/nexus/commit/8339ad8b556e5a48d659b4c2dde5661581c59b7d))
* expand settings and context controls ([0888d6d](https://github.com/nottherealsanta/nexus/commit/0888d6db5a017c4abe1678feecb26ed71e1ff5b7))
* **files:** add workspace file search for @ completion ([9c41ca3](https://github.com/nottherealsanta/nexus/commit/9c41ca369e1501b738bf95ad43cfc7ddf407fe56))
* handoff, auto titles and /btw (K1-K3) with link back and title-model settings ([5124d09](https://github.com/nottherealsanta/nexus/commit/5124d093485d3d817634b461c701020e6f6e4594))
* image context and interface improvements ([fdb1860](https://github.com/nottherealsanta/nexus/commit/fdb186026570a8722ffcf9d07dceaa9c2d82b8e7))
* improve agent configuration and session interfaces ([764a854](https://github.com/nottherealsanta/nexus/commit/764a8540808c9e16d945d7e096e70abca3893307))
* improve iOS gateway session experience ([01fec6a](https://github.com/nottherealsanta/nexus/commit/01fec6a83452cb68eb3bebbc224c1617890a43ec))
* improve native navigation and worktree lifecycle ([4883a23](https://github.com/nottherealsanta/nexus/commit/4883a23a60038407cccf39139bc020f0c91d178a))
* improve timeline and client parity ([da32113](https://github.com/nottherealsanta/nexus/commit/da3211351b5a01f1363077af20f489296a447eff))
* install.sh installs from a GitHub release ([175b7ba](https://github.com/nottherealsanta/nexus/commit/175b7ba2176dd2c1213a619e45ac989a8f7ee03e))
* installer warns when libasound is missing; record the release dry run ([4083f02](https://github.com/nottherealsanta/nexus/commit/4083f0277b4ffbb9f2adf528a15187077742a414))
* **interface:** add NSH session tabs and timeline detail levels ([0624c37](https://github.com/nottherealsanta/nexus/commit/0624c370c269f5789f4a47353bd7496ade360af1))
* **interface:** add the shared interface map and design language ([3e43425](https://github.com/nottherealsanta/nexus/commit/3e4342567849327b67f4d2f02f9bb436e6f59113))
* merge NSH web replacement ([cebce3d](https://github.com/nottherealsanta/nexus/commit/cebce3d92c472f017e82571fe5e995066a1f1282))
* merge project explorer sidebar improvements ([f7c92f7](https://github.com/nottherealsanta/nexus/commit/f7c92f74eb725cbe66b452ff54b24d984aecec28))
* migrate to ~/.nexus and prepare the 0.10.0 release plan ([dc6a392](https://github.com/nottherealsanta/nexus/commit/dc6a3921a34e7178e4727f84c41a3e7c93f93b56))
* nexus 0.10 core: providers, daemon, agents, session trees, inspector ([b4ded72](https://github.com/nottherealsanta/nexus/commit/b4ded72e6fc8368f8603796e68884bf0c79ee94f))
* **nsh:** add the NSH web client and hardened host proxy ([78935b8](https://github.com/nottherealsanta/nexus/commit/78935b80318e4b505c50340ccf41fd7a24c0dac9))
* **nsh:** one modal recipe (DESIGN_PLAN I7) ([ef9a9a0](https://github.com/nottherealsanta/nexus/commit/ef9a9a099d504f8be6df8a4ee4181f83d2a44afe))
* **nsh:** parity with the TUI: composer, context section, footer cost, output caps, session totals, row menus, project remove, settings ([b6efec1](https://github.com/nottherealsanta/nexus/commit/b6efec15deb1604d82ed705f4339f642b834a2f8))
* **nsh:** sessions and right sidebars (DESIGN_PLAN I6) ([5f2d183](https://github.com/nottherealsanta/nexus/commit/5f2d18388dddc7d4c54037577ead93054d807149))
* **nsh:** waiting card and alerts (DESIGN_PLAN I8) ([b2e899f](https://github.com/nottherealsanta/nexus/commit/b2e899f0e8f0d2b87e44566e34e9bcc6d37e8646))
* operations (N1-N3): nexus doctor with daemon code fingerprint, install.sh, nexus update ([b7f3562](https://github.com/nottherealsanta/nexus/commit/b7f3562b9c5f9e7b0aa08955f97a45028628754e))
* prompt history from Core with TUI and NSH recall ([4cdaf06](https://github.com/nottherealsanta/nexus/commit/4cdaf06f17dbd3d23f73c4879ff37e71e4aada73))
* Refactor agent orchestration and improve UI for subagent interactions ([ed3e4ce](https://github.com/nottherealsanta/nexus/commit/ed3e4ce6f132c48a91ecff6acf71e3220ac44fe7))
* remember the last selected model instead of a default model ([dc12063](https://github.com/nottherealsanta/nexus/commit/dc12063d280fe17121abfc1cd166a2811166b9e4))
* replace web and GPUI desktop clients with the NSH client ([8c4da14](https://github.com/nottherealsanta/nexus/commit/8c4da1487475dcde234ab43232d742930a175136))
* report terminal program status ([81b81e5](https://github.com/nottherealsanta/nexus/commit/81b81e57768dcbe328d0074af1a44f52a60e1827))
* search, paging, session approvals, artifacts, file writes, usage (K5-K11) and tool-result media ([3a03a00](https://github.com/nottherealsanta/nexus/commit/3a03a007ea37769b9d943a9aec17239145327648))
* session drafts (K4): Core builds the real starting context for a new session ([5fb6ef0](https://github.com/nottherealsanta/nexus/commit/5fb6ef0a323816c099f2163c4dec4abde48faba3))
* show a starting card while a ratatui turn begins ([56b2cd3](https://github.com/nottherealsanta/nexus/commit/56b2cd31025e0c8c83d9aef7568d3f51e3aad1d3))
* skills and MCP redesign (F, G) ([8b73101](https://github.com/nottherealsanta/nexus/commit/8b731016307809a8d654ae5188c51ba65e9eeae6))
* skills, /learn and MCP (F, G) ([78478a8](https://github.com/nottherealsanta/nexus/commit/78478a80be246a130ae9acaf9f1cb49f0614c1fc))
* steer and queue pending inputs across Core, TUI and NSH ([2ba1eac](https://github.com/nottherealsanta/nexus/commit/2ba1eac0be1c1dd9564f0a3c10670b583590b7c3))
* TUI and NSH skills and MCP UI ([71bf443](https://github.com/nottherealsanta/nexus/commit/71bf443c5fe96bddf2e950419f566de857eaf340))
* TUI design pass, snapshot and runtime updates, docs ([3fae937](https://github.com/nottherealsanta/nexus/commit/3fae93744ce16bbed76d1744fb8af7e526b175c7))
* **tui:** add the Ratatui client with the full session timeline ([11ccdf7](https://github.com/nottherealsanta/nexus/commit/11ccdf708d425c3cbcad745e6ff14270113355ce))
* **tui:** agent-coloured Working shimmer, all tool verbs, bash exit codes ([d336d29](https://github.com/nottherealsanta/nexus/commit/d336d29c254f5a1527ff9ae6071c1b933903c721))
* **tui:** answer ask questions from the waiting card ([fe363bc](https://github.com/nottherealsanta/nexus/commit/fe363bc45bb49bb57b15c05dc77f777f175b61f6))
* **tui:** as-you-type composer completion for / commands and @ files ([0a771ba](https://github.com/nottherealsanta/nexus/commit/0a771bacff918b3f84e3040a030604eca361640d))
* **tui:** composer location strip and half-row panel edge, richer context section, priced turn footer, K counts ([43586c2](https://github.com/nottherealsanta/nexus/commit/43586c27e91783e9326d09dd1bedb358ce2d0a5d))
* **tui:** files, narrow layouts and states (DESIGN_PLAN I10) ([79ccecd](https://github.com/nottherealsanta/nexus/commit/79ccecd2fd36a5fe4bd40cd617c0142ab635aadf))
* **tui:** header tabs, resizable sidebar with rail, settings modal, tighter diagnostics ([b46f58f](https://github.com/nottherealsanta/nexus/commit/b46f58f4eefe4b9361c57210f4c74bc9fa8c235e))
* **tui:** interface: TUI composer and project strip (DESIGN_PLAN I5) ([2f4c710](https://github.com/nottherealsanta/nexus/commit/2f4c71027a53f39f3a348e9102065a2c677cac83))
* **tui:** new-session view and starting context (DESIGN_PLAN I9) ([8907ae6](https://github.com/nottherealsanta/nexus/commit/8907ae66a21b2996532753681394588d4ea33baf))
* **tui:** old-Nexus context chips and right-aligned turn footer ([d431e34](https://github.com/nottherealsanta/nexus/commit/d431e347cc95c50484825c457314614315cdf998))
* **tui:** one modal recipe (DESIGN_PLAN I7) ([bd2e721](https://github.com/nottherealsanta/nexus/commit/bd2e72118c0736511ab6a4a91d08b96718f0c1d9))
* **tui:** palette group headings (DESIGN_PLAN D13) ([b461763](https://github.com/nottherealsanta/nexus/commit/b461763467b5371f32203fcffad6085027dac2fd))
* **tui:** search the file view with / ([2aac954](https://github.com/nottherealsanta/nexus/commit/2aac95430187885cd930981ce6e394e461393acc))
* **tui:** session info on/off tools, failed children; follow/anchor/jump test at 80x24 and 160x48 ([27ba5f8](https://github.com/nottherealsanta/nexus/commit/27ba5f822eff78f0cdc490ac1c30812c22c1a555))
* **tui:** session row time and child count; persist client preferences in tui.json ([e321a42](https://github.com/nottherealsanta/nexus/commit/e321a4249803b93db95e5264fab2b1f9d5028dd2))
* **tui:** session tabs, composer rail and status band, detail levels, drafts for new sessions, sidebar edge drag ([5409281](https://github.com/nottherealsanta/nexus/commit/54092811bc6af8b1a8da393621c6e164a10b363a))
* **tui:** sessions and right sidebars (DESIGN_PLAN I6) ([1cdead9](https://github.com/nottherealsanta/nexus/commit/1cdead97669943be5ae23f348769e66b5fa21223))
* **tui:** sidebar tab icons with hover labels, real model names, new-session context preview, plain diagnostics ([ed35ebb](https://github.com/nottherealsanta/nexus/commit/ed35ebbc75a9e9867e361af746d7de096dd3d8aa))
* **tui:** split Git status into groups and open file diffs ([a1f0db8](https://github.com/nottherealsanta/nexus/commit/a1f0db8ecfd6dddfbcbb1392e6af9e84cf78431e))
* **tui:** terminal notifications for sessions that need the user ([3cb085e](https://github.com/nottherealsanta/nexus/commit/3cb085ef0466f72b74e73d07f4f1fea8c6849890))
* **tui:** tool output head+tail with show all, session info totals, row menu, project add/remove, settings from Core ([dd25583](https://github.com/nottherealsanta/nexus/commit/dd25583e08d9ddd99d859048da2e8ae36ab2c0e9))
* **tui:** waiting card and alerts (DESIGN_PLAN I8) ([96aa2ff](https://github.com/nottherealsanta/nexus/commit/96aa2ff926d4f69e0ad65cdc9d271bd4f4c382b2))
* turn summaries instead of loading event history ([3155d66](https://github.com/nottherealsanta/nexus/commit/3155d66141be5849f7caeb3d2b8749b30d4fd0f6))
* update client UI and voice behavior ([f2f23df](https://github.com/nottherealsanta/nexus/commit/f2f23df44ac3dd77c2530fa48ee4553578c3c65a))
* update TODO items with implementation status and add new subagent design plans ([409e640](https://github.com/nottherealsanta/nexus/commit/409e6404f51f8d63aecf40f7837bacf5433c8135))
* voice (I1-I6): HF cache status, TTS speak, offline Bark STT, nexus voice init, TUI and NSH playback, dictation and Settings ([47c9702](https://github.com/nottherealsanta/nexus/commit/47c970232876192ae1f64c8123edfbc5077866c5))


### Bug fixes

* align animated status row ([8a983e3](https://github.com/nottherealsanta/nexus/commit/8a983e39ebbfe5a97274f3fc7a79c932fd3e20a6))
* align reasoning rows in activity groups ([59c0742](https://github.com/nottherealsanta/nexus/commit/59c07428d848761800293eaa262ad2ffb2014e80))
* align web sidebar and use descriptive session titles ([bb68921](https://github.com/nottherealsanta/nexus/commit/bb68921aabe0a5a29c7ed366bd8112da95bc1019))
* **ci:** pin the release publish job to Python 3.13 ([388b42b](https://github.com/nottherealsanta/nexus/commit/388b42b15bd31de59e6eb6f41b48263e2bbb350a))
* **ci:** pin the release publish job to Python 3.13 ([#96](https://github.com/nottherealsanta/nexus/issues/96)) ([90b4894](https://github.com/nottherealsanta/nexus/commit/90b48943195b4db39cb91a93f0477cf80aded5c6))
* **ci:** skip musllinux x86_64 wheels so releases can publish ([4dcd1be](https://github.com/nottherealsanta/nexus/commit/4dcd1be76a93705ca61c960ff11bd6ba30a1066c))
* **ci:** skip musllinux x86_64 wheels so releases can publish ([#94](https://github.com/nottherealsanta/nexus/issues/94)) ([16be999](https://github.com/nottherealsanta/nexus/commit/16be999e3673b7c385105de053c32027f5f748da))
* **interface:** OS notifications row is NSH-only; the TUI has terminal notifications ([4c4b9a0](https://github.com/nottherealsanta/nexus/commit/4c4b9a0d3b3135790e8a19dce0f49cd58747889f))
* merge animated status dots ([8b20292](https://github.com/nottherealsanta/nexus/commit/8b20292e719d9cd7e7f02c8c91be4cee08d95d4f))
* **nsh:** one Thought row per reasoning part ([422654d](https://github.com/nottherealsanta/nexus/commit/422654d56c598c9c6f43a2f285b4cb7e59fc431e))
* **nsh:** verify I1–I5 on nsh 0.3 (check, tests, shots) ([b76a120](https://github.com/nottherealsanta/nexus/commit/b76a1202c9bdbe7cd6ab6c18acb8e26c2738c990))
* **nsh:** waiting card keys and edit diff text ([a0f9948](https://github.com/nottherealsanta/nexus/commit/a0f99481372c7a5321647a4b492e52427abf5450))
* repair the Claude and TUI tests CI found; record CI findings in the plan ([54c0c0b](https://github.com/nottherealsanta/nexus/commit/54c0c0b2fa2806d469b18de3a91db44f3302526f))
* route Copilot GPT models to /responses, 404 for missing files, MCP default override, TUI session skills/MCP rows ([97ddfea](https://github.com/nottherealsanta/nexus/commit/97ddfeaa4d43e69edd3f065f6d5796e02370183f))
* **tui:** context preview shows only what the model receives ([087c3e2](https://github.com/nottherealsanta/nexus/commit/087c3e24d372281775b8633bbdb860bdc2c16c7d))
* **tui:** Files and Projects tabs expand the rail; screenshots start from default prefs ([91ff519](https://github.com/nottherealsanta/nexus/commit/91ff5191e1a2d24073e503848caddb56ffd1ed5f))
* **tui:** portable shots.sh with port overrides ([c01db6a](https://github.com/nottherealsanta/nexus/commit/c01db6adbf9f40ac62a0070276d29fc3ef4669d0))
* version_parsing test input; cargo fmt ([21323a2](https://github.com/nottherealsanta/nexus/commit/21323a220cd8be4e171fb2ad3189be4c831eb10e))
