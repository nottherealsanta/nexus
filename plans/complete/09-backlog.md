# 9. Backlog carried over from the previous plan

Open work that has no plan file of its own. Trimmed 2026-12-05: completed items were removed (their history is in git),
verbose notes shortened to the remaining work, and the terminal/browser design sections removed once implemented or
superseded. Section numbers keep the old plan's names. Verify current behavior against the code before starting an item.

## 9.1 Real-world verification (old section 2)

- [ ] **Workspace tools:** verify new real sessions receive directory and worktree controls directly; old snapshots
  retain their on-demand entry point to preserve the request prefix.
- [ ] **Directory reads:** after removing the standalone `ls` tool, verify a real session uses `read` on directories;
  older frozen snapshots keep their tool definition and receive a retired-tool error if they call `ls`.
- [ ] **Real daemon with both clients:** no-default-model draft asks for one; a remembered model whose provider is
  signed out shows, not replaced; sign-in from each Providers pane, one device-flow and one browser-flow provider;
  steer/queue ordering and interrupt returning pending steer/queue oldest first; project-tab isolation; a `wait: false`
  child with a real provider.
- [ ] **OSC 7501 program status** in a supporting terminal: reconnect, suspension and several sessions at once.
- [ ] **Audio and dictation:** completion and input-needed cues through a real device in TUI and browser; dictation
  start/stop cues, keyboard stop-and-keep, Enter/Send during recording; STT microphone capture, a real Parakeet
  download and transcription, and the opt-in `nexus/voice/benchmark.py`.
- [ ] **Static-only UI changes need a runtime pass:** sticky header isolation, square NSH surfaces and 48 px rail,
  shared tab widths, collapsed-paste preview, NSH Ctrl+X leader; screenshots at 80×24 / 160×48 and 390 / 1024 / 1440 px,
  dark and light.
- [ ] **Drawing modal:** a hand-drawn stroke with a real mouse in Ghostty.
- [ ] **iOS:** a real simulator runtime and signed device build; a smaller first message page if slow over a cellular
  tailnet.

## 9.2 File explorer, editor and Git page (old 4.1)

Desktop and web only. The editor stays small (highlighting, undo/redo; no language servers or Vim mode); Git scope is
worktrees, changes and branches with actions (no merge, stash, rebase, conflict UI or hunk staging); both are silent to
the model.

- [~] TUI editor parity: vendored `CodeBuffer`, pointer/paste, Find/Replace and PTY/screenshot verification.
- [ ] Measure the TUI binary after adding each language beyond the starting 13 (Rust, Python, JavaScript, TypeScript,
  Go, C, HTML, CSS, YAML, JSON, TOML, Shell, Markdown); anything else opens as plain text.
- [ ] Tests: TUI vendored-editor and key-mapping units, PTY screenshots, `--bench` typing on a 1 MiB file; NSH save and
  stale-file paths in the browser harness.
- [~] New file/folder/rename/delete: Core and both clients done; broader rename/folder interaction coverage remains.
- [~] Disk watcher: Core tests pass; final cross-client scenario checks pending.
- [~] Git safety flows: Core safe defaults and tests done; the second `-D` warning, in-progress banner and
  "branch checked out elsewhere" UI remain.
- [ ] Confirmation: every action except stage, unstage and refresh opens a popup naming the action and target (focus
  on Cancel); commit asks after the message. It lists working and idle sessions from a fresh `git/live` read.

## 9.3 Turn summaries (old 5)

- [ ] **Real-daemon check:** a real `nexus chat` session shows usage and model on every `turn_request` row, and `curl`
  returns the documented `/turn` shape; confirm the step 1 migration/backfill ran at daemon start.

## 9.4 TUI performance and launch time (old 6)

- [ ] **Paint-time animation overlay:** re-style the spinner/shimmer/flash cells on a cache hit if a profile shows the
  full timeline rebuild in a viewed running turn matters.
- [ ] **Viewport-only assembly (phase 4):** indexed heights, visible blocks plus a margin, preserving total height,
  jump-to-block, sticky headers, folds, anchors and selection. Trigger: a reported 2,000+ message workload.
- [ ] **Per-dependency invalidation:** replace the single `timeline_revision` if profiling shows unrelated sessions'
  events cost meaningful rebuild time.
- [ ] Keep a scratch-Core PTY run for end-to-end terminal behavior and input latency; `--bench --replay` measures
  scheduling, layout and paint only.

## 9.5 Agent loop, tools and context (old 7)

- Token efficiency (code mode measurement and the rest) moved to [89](89-token-efficiency.md).
- [ ] **NSH after a long streamed turn** keeps its main thread busy 5–7 s; remaining cost is the live Markdown row and
  browser layout.
- [ ] **A lighter context endpoint** (budget only) if `GET …/context` cost shows up again; Core rebuilds the whole
  request body per call and must not cache stale context.
- [ ] NSH browser coverage for opening the original session from a handoff.
- [ ] Decide whether to persist session grants; expose grant listing and clearing in the clients.
- [ ] A Settings section for provider limits; verify `/api/usage` with a real account.

## 9.6 Interface polish and iOS (old 8.0)

Phone items apply only to the three mobile tabs.

- [ ] Long TUI confirmation dialogs need a scrollable body under the same 70% height cap.
- [ ] Footer audit across every modal: helper, ordering, close/back/cancel wording, provider and nested-page hints.
- [ ] Review provider detail with pending sign-in links/codes and the full tool grid at small and large sizes in both
  clients; exercise the remaining keyboard-only paths.
- [ ] Real PTY/terminal modal screenshots, and NSH verification with the supported native toolchain.
- [ ] Implement the same timeline scroll/follow/anchor model in the TUI (`sticky.rs`, `layout.rs`, jump pill).
- [ ] Tests in both clients: stream while scrolled up; stop short of the end; send a message; a reply growing past the
  viewport; session switch and back; late-measured rows above the viewport.
- [ ] Investigate remaining NSH scroll jumps end to end with a scratch Core. Stable keyed list slots fixed the
  reproduced 1,008 px span-replacement case; native positioning, packaged hosts and a live Core remain unverified, and
  a user saw further upward movement on 2026-11-13 (follow vs history reading unclear).
- [ ] Spinner generator (`interface/scripts/spinners.py` or `scripts/gen.py`) plus `[glyphs.spinner_tab]` and
  `[glyphs.spinner_agent]` (unicode, ascii) in `interface/theme.toml`, with per-session randomized variants; TUI tab
  snake and subagent juggler; NSH `Spinner kind` and regenerated theme; preview for user approval.
- [ ] Group fold animation: TUI fold state per group key, cache key, reduced motion and mid-fold open; NSH row-by-row
  80 ms fold then the 600 ms flash; shared scenario plus TUI frame and NSH fake-clock tests.
- [ ] Side-by-side review of both clients against `interface/scenarios/` in dark and light at 80×24 / 120×40 / 160×48
  and 390 / 1024 / 1440 px; fix every misalignment, spacing, wording or state in pairs.
- [ ] Empty, loading, error and offline states on every surface (sessions, files, settings panes, pickers,
  new-session view).
- [ ] Keyboard-only paths and focus visibility in both; decide the focus-ring colour.
- [~] Motion: shared durations exist for flash and scrollbar; fold, spinner and modal-open durations wait for those
  features.
- [ ] Copy pass: sentence case, one verb per meaning (close/back/cancel), no developer notes in the UI.
- [~] Keyboard avoidance: phone shell pads with `keyboardFrame()`; the composer dock and rename/new-session/palette/
  search modals still need it on desktop/touch.
- [ ] Desktop affordances in modals: on touch, a 44 px close button, no key hints and bottom sheets; modals currently
  keep desktop padding, centred placement and a 70% cap.
- [ ] Touch targets under 44 px (composer selectors, working row, location strip, chips, attachment remove,
  new-session toggles, project MCP, Settings rows and pills, `Seg`, sidebar chips, header tabs); one `hitMin()` helper
  keyed on touch, not narrowness.
- [ ] Native microphone capture and `NSMicrophoneUsageDescription`; Manager orb offset should use the real tab bar
  height instead of a hard-coded 84 px.
- [ ] Leaks from desktop: hover states without pressed states, shortcut text in palettes/pickers/switcher, effort
  hidden on narrow with no phone alternative.
- [ ] Layout: landscape safe-area insets, safe area inside drawers and modals, Dynamic Type/text scaling.
- [ ] iPad: `touch` is true but `phone` is false, so it gets the desktop layout with hover affordances; decide its
  design.
- [~] Docs: NSH Connect text still omits the Local Network permission.
- [ ] Playwright tests at a 390 px viewport with `platform.idiom` stubbed to phone once NSH is back in CI; then review
  on a real device with screenshots.

## 9.7 Both clients (old 8.1)

- [ ] **Audit navigation, pickers and panel interactions** across both clients.
- [~] **Ctrl+R prompt history search:** implemented and tested in both; not verified: recall after restarting both
  clients, multiline drafts and images end to end.
- [~] **Subagent parent card:** model/effort, elapsed time and a `Background` tag are shown; open are the completed
  token count (needs per-child usage) and distinguishing background completion from the start result.
- [ ] Review both clients side by side in light and dark; set large-session performance budgets; test keyboard-only
  paths; decide the focus-ring colour.
  - [~] **Large-session event cost (NSH):** stage A/B fixes cut idle CPU and long tasks; remaining: the list/rail
    rebuild per list event, the 30 Hz animation floor, `wire_request` payloads, and iOS/macOS are unmeasured.
- [ ] Agent cards show the file path but cannot open it (global and built-in agents live outside the project editor).

## 9.8 NSH (old 8.2)

- [ ] **Design parity:** new-session view and narrow-layout states compared frame by frame, sidebar search and live
  shimmer, Monaspace Argon prose natively; then the macOS bundle and remaining files/Git/worktree UI.
- [ ] Make NSH tool-result images zoomable.
- [ ] Native mic: in-app capture stays web/TUI until the NSH runtime gains audio input; the mic points to iOS keyboard
  dictation meanwhile.

## 9.9 Settings (old 8.3)

- [~] Saved choice visibly distinct from the keyboard draft: implemented in both; NSH Web visual verification open.
- [ ] Sign in to a real device-flow and a real browser-flow provider from each client's Providers pane.
- [ ] Complete NSH suite coverage after the mock-stream/toolchain fixes, real PTY screenshots, and provider
  sign-in/detail and tool-grid verification.
- [~] MCP has its Settings page in both clients; real Settings panes for skills and hooks remain absent.

## 9.10 NSH Void design leftovers (old 8.4)

- [ ] **Fold the starting context once a session has messages?** Default: leave it open; alternative: fold to
  `Context · 5 items · ~5.4K tokens` in place. See [decisions.md](../decisions.md).
- [ ] **Accent equals primary text,** so links look like plain text; default: underline links in prose.

## 9.11 TUI (old 8.5)

- [ ] `path:line` and OSC 8 link hit regions in the timeline (NSH already opens prose links); choose a
  syntax-highlighting library for the file view or reuse the vendored editor's Tree-sitter.
- [~] Split-diff continuation alignment is covered by tests and CJK wrap; line numbers for `edit`/`patch` diffs whose
  input lacks them remain open (`Diff::from_replace` carries no position and Core does not send one).
- [~] PTY tests at 80×24 and 160×48 for anchor/follow/jump-to-latest and a fixed-fixture review gallery; frame-level
  coverage exists, a real PTY run and gallery do not.
- [ ] Timeline mouse selection: selection across scrolling, copying unwrapped text, OSC 52 in real terminals.
- [ ] Session info: failed child count, enabled/disabled tools and kernels.
- [ ] OSC 777 notifications in kitty (possibly OSC 99) and focus tracking; debounce completion requests if large
  workspaces make search slow.
- [ ] Verify Cmd+arrow composer shortcuts in a terminal that forwards Super-modified keys.
- [ ] Compare with old Nexus in a real terminal and review screenshots.

## 9.12 Project rail order (old 8.6)

- [~] Both clients' drag, click-vs-drag, cancel, boundaries and Move up/down tests pass. Not verified: touch, a
  scrolling/overflowing rail, and resize/deletion/incoming reorder during a drag; a drag-in-progress capture is still
  missing.

## 9.13 Extensions, skills, MCP and hooks (old 9)

- [~] Agent and user-tool errors: Core returns `problems`; client display remains. Changed-file notice, project-only
  `[tools] disabled` names and the reload stress test are done; process memory limits (`RLIMIT_AS`, Linux only) and a
  real-model user tool remain.
- [ ] Default-on settings for skills; exercise skills with a real model; decide whether and how `allowed-tools` is
  enforced without changing a cached prompt or granting permissions.
- [~] MCP resources/prompts: read-only bounded Core routes exist; no model tool or client UI, and editing an existing
  server's address or filters is still remove-and-add.
- [~] Hooks: `SessionEnd` on archive, compound `bash(...)` matching and `PostToolUse` after denial are tested; Settings
  editing, timeline rows and a real-model blocking hook remain.

## 9.14 Providers (old 10)

- [ ] **Real OpenAI and Ollama calls** (also in 9.1).
- [ ] **J5 Gemini:** a dialect that preserves replayable reasoning.
- [ ] Every provider needs wire fixtures, provider/auth docs and a verified real call; group OpenAI-compatible ones.
- [ ] Cross-provider conversion beyond text and tool calls (foreign reasoning is dropped); Copilot Responses encrypted
  reasoning replay.
- [ ] Revisit Responses `instructions` if the Codex backend changes (it accepts it, though the Codex CLI sends a
  developer message).

## 9.15 Worktrees (old 11)

- [~] Review/integrate: Core review and keyed integrate (ff or `--no-ff`, pinned head, optional remove and
  `branch -d`) with tests are done; client commands/dialogs and agent exposure remain (the `worktree` control tool is
  ungated, so an integrate action needs an approval design first).
- [~] Decide cleanup on archive/delete (archive must never implicitly delete a worktree) and how to leave one.

## 9.16 Reliability and safety (old 12)

- [ ] **Network recovery:** retry immediately on a connectivity change instead of waiting out the current backoff.
- [ ] Monty: an OS-level sandbox if wanted; checkpoint recovery; forced worker crashes; cold-start latency; the Linux
  `/usr/bin/env` path.
- [~] Background bash jobs: startup recovery probes unfinished jobs read-only by pid/group/start and never signals;
  re-adopting a surviving job so Nexus can stop it needs a durable output spool.
- [ ] Durable pending directory moves and worktree-in-use checks for external processes; archive transitions appear
  only in the root log today.
- [ ] Archive: bulk/project operations or timestamps, if needed.
- [~] Export: the JSON event log is clipped at 256 MiB or 300 s with `events_clipped`; general artifacts and export
  clipping are not done.
- [ ] Whether read-only agents need sandboxing or restricted commands beyond the file tools, including races with
  external writers.
- [ ] Retention: deferred partial indexes still cost one initial table scan each; space reclamation and event
  compaction are in 9.17.
- [ ] `Runtime.reply_question` closes and publishes before resolving the waiting future; a publish failure can strand
  the wait (state-machine audit F1; reproduce with injected failure before reordering).
- [ ] NSH `reloadFile`/`saveFile` re-apply a buffer captured before the await; re-check id/project/revision after it so
  an A→B→A selection or concurrent typing cannot be clobbered (state-machine audit F6).
- [ ] **A resend after a lost response can run twice** (25/19): Rune sends prompts without an `Idempotency-Key`; it only
  warns that the message may have been sent. Reusing a key needs stored retry state per draft.
- [ ] **Shared Rust build folder can run another worktree's binary** (seen 2026-12-24): two worktrees of `nexus-rune` built the
  same crate in the shared `CARGO_BUILD_BUILD_DIR` and one ran tests without its own changes. Reproduce, then share
  dependencies without sharing the workspace's own crates. Until then set a private build dir when worktrees build at once.
- [ ] Not reproduced, from reading `runtime.py` (25/22.11): a second interrupt inside a failing automatic handoff might lose
  a deferred sub agent report; a session leaves `turns` before cache-warmer cleanup and report delivery, so a prompt
  could start in that gap.
- [ ] Rune phone: an edit to a queued message cannot be cancelled (Escape only), so text returned by a failed send stays
  held until the user saves or switches session. Two reclaimed images can both be labelled `[Image A]`.
- [ ] Rune notices get their level from their wording (`alerts.rs`), so some failures count as information and the phone does
  not show them ("Core is not connected…", "Pick a model first", raw Core errors). Give notices an explicit level.

## 9.17 Event storage (old 13)

- [ ] **13.0 Deploy what is committed.** Reinstall from the checkout and restart the daemon (first start runs the
  in-place migrations). Done when `nexus doctor` reports the same code and `/api/info` `retention_status` shows wire
  payloads expiring.
- [~] **13.4 Remaining history readers:** `has_event` for types without a state table (`session.status`,
  `turn.recovered`, `input.delivered`), `event_for_message` (recovery), and the one-time legacy lifecycle adoption. The
  done-test is not literally met; the recovery suites with terminal sessions' events emptied have not been re-run.

## 9.19 TUI flowchart edges drawn through boxes (found 2026-12-25)

- [ ] In a left-to-right flowchart, an edge that skips a column drops straight down from its source and passes through
  any box below it, so it reads as leaving that box (`route_back_lr`, called from `layout_canvas`, in
  `nexus-tui/src/mermaid.rs`). Route around boxes, or use the raster drawing when a lane would cross one. Older than
  0.25. Example: `P[Tailnet proxy] --> G[Gated apps]` passing through `C[Cloudflare]`.

## 9.20 Shared Rust build folder can run another worktree's program (reported 2026-12-25)

- [ ] Two sub agents working in separate Rune worktrees reported that tests which launch the app ran a different worktree's
  build through the shared `CARGO_BUILD_BUILD_DIR` (`nexus-core/nexus/cargo_env.py`), once giving a false full pass
  (1593 passed; a private folder then showed 7 failures). Reproduce it, then give each worktree its own launched binary.
  Until then, use a private build folder for any result that decides a merge.

## 9.21 A full disk fails every running agent at once (found 2026-12-25)

- [~] Core part done 2026-12-25 on `25/final`; clients open ([25/25](25-release/25-daily-use-improvements.md#2-full-disk)).
  On 2026-12-05 15:59, 12-10 09:23 and 12-19 15:35 a write to `event_body_child` failed with SQLite "unable to open
  database file" or "database or disk is full", and every running turn ended as an internal error (20 turns). A full disk
  is the likely cause (two of the three episodes say so; free space was not logged). Core gives no warning before or
  after. Wanted: check free space on the home's and the temporary folder's volume about once a minute; warn in the
  clients below 10 GB, naming the largest Nexus-made build folders; when a write fails for lack of space, pause turns
  with a plain message and let them continue, instead of failing them all as "internal".

## 9.18 Inspector hardening (old 14.1)

- [ ] Add a background `job` Timing lane; jobs record turn/tool ids but live only in daemon memory.
- [~] Shared navigation and readable views: clients have Questions, kept view state, tree selector, filters, summaries
  and on-demand records; links from Questions into the kernel/job modal remain.
- [~] Incremental live data: clients coalesce invalidation and ignore closed inspectors; the reconnect/overflow
  scenario gate remains.
- [ ] Stable bounded loading: Core paging/bounds and client cursor slicing are done; client memory and render-latency
  regression checks remain.
- [~] Cache accounting: clients show lifetime/page/coverage/per-model totals; cache writes stay unknown because the
  Claude dialect folds them into `input_tokens`, and storing them needs a versioned usage change.
- [~] Gantt v2: shared axis, grouping, zoom/pan and first-byte markers are done; collapsing lanes by group and nested
  `code` call timings remain.
- [ ] **Exit gate:** shared scenarios and Core/client tests for refresh races, pagination under writes,
  retention/resync, cache totals and truthful timing; matching screenshots and keyboard/mouse checks; an isolated
  scratch-Core smoke test; both READMEs and inspector/API docs.
