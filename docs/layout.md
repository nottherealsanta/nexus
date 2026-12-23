# Layout: tabs, groups and splits

Plan: 45 (archived in git history). Status: the manifest, this page and the TUI (2026-11-13) are in; NSH lands
alongside (see each client's section for its differences). terminals.md keeps its migration note until both clients
have been verified together.

The clients are separate repositories composed by Prime ([components.md](components.md)); the `Code:` paths below are
their submodule paths, so a layout change is committed in `nexus-tui` and `nexus-rune` and then pinned in Prime.

Desktop and web only: the TUI, NSH on desktop and web, and the iPad (it runs the desktop client). The phone client
keeps its three tabs and ignores all of this. The model sees none of it: tabs, splits and open files are UI state, not
context, so the timeline rule is unchanged.

## The model

The centre, between the two sidebars, is one **layout tree**. A *split* node has a direction (row or column), children
and ratios. A leaf is a *group*: an id, ordered tabs and an active tab. Exactly one group is focused. The tree
replaces the header session strip, the file/diff modal and the terminal dock. Splits nest freely.

A **tab** has a kind and a resource id; the pair is its identity, so the same file or session can be open in two
groups and shares one buffer or one live state. A file's identity is its project, workspace root (the checkout or
worktree) and path, so the same relative path in two worktrees is two files.
While a session's history is loading and no content is available yet, its timeline says **Loading session…**.
Tabs have square corners in both clients.
Clicking outside a dismissible modal closes it using its normal cancel or close action, without activating the
underlying surface. Blocking errors and confirmations already processing a request remain open.
The viewed session keeps its full timeline and composer when focus moves to a terminal, file or diff group;
its contents and colors do not change just because another group has focus.
When the composer itself is unfocused, its fill is a darker gray in dark mode and a subtle light gray in light mode.
The desktop composer's draft, agent label and folder line share the same left edge in Rune and the TUI.
When the draft fills the composer, inserting a newline keeps the caret and the new empty line visible.
The context readout stays on the controls' row with less emphasis than the selectors: smaller type in Rune,
muted text in the TUI's fixed-size cells.
With a draft while the session is busy, the composer actions appear in the order Interrupt, Queue, Steer.
Pending steer and queue cards take up space above the composer instead of covering the timeline. When following
the latest output, the timeline ends above the dock; reading further up keeps its scroll position.
The workspace header does not repeat the active session's name; session names remain in the group tabs. Open session
tabs update when a session's title changes, including changes from another client or automatic naming.
When a parent has finished its own turn but a subagent is still running, its sidebar and tab keep the running
spinner and its composer keeps the working row and animated activity bar. TUI uses four-row braille for running marks: a clockwise snake for ordinary activity, a back-and-forth snake for shell, and a separate sequence for session sidebar and tabs. NSH uses a small ring. Subagents retain the four-row session-mark sequence in both. Reduced motion holds the running mark still. Waiting for user input takes precedence;
reduced motion keeps the indicators still.
Within each project and archive section, the Sessions sidebar places working and waiting sessions above finished
sessions. Within each group it sorts by the time of the latest user message, newest first; before the first user
message it uses the session's creation time. Agent replies, structured notices, and metadata updates do not change
that timestamp ordering.
New session and Search sessions stay above the list; Show archived sits at the top right of the session list (on the
first date header, or its own top row above the empty message), so it never moves between empty and non-empty lists.
Rune keeps only those two controls at the top: it has no inline title/message filter and no Project/All projects
chips, and its scope stays reachable through the `sessions.scope_toggle` command and the `appearance.session_scope`
setting (Rune-only difference, approved by the user 2026-12-07). The TUI keeps its scope control and inline filter.
On Rune desktop the left sidebar has a fourth **Search** view beside Sessions, Files and Git, opened by ⌘⇧F or
**Find in Files** in the palette; it has no icon (user, 2026-12-23).
It runs a content search over the same project or session worktree as Files, groups results by collapsible
file, highlights each match on its trimmed line, and clicking a row (or entering it with the arrow keys) opens the
file tab at that line and column while the panel stays open. The query has case, whole-word and regex toggles plus
collapsed include/exclude globs; typed queries debounce 200 ms and stale replies are dropped. An editor selection
seeds the query. The query and results persist while switching sidebar tabs, and Esc returns focus to the editor.
The TUI and the phone keep their existing sidebar.

| Kind | Shows |
| --- | --- |
| `session` | The timeline and its composer |
| `file` | The editor with Markdown / Mermaid rendering. Rune's source footer shows line/column (⌃G), selection and caret counts, language, indentation, encoding and line endings, with clickable language and indentation pickers; find/replace has case, regex and whole-word options. In a project or worktree source tab, the gutter marks the current buffer's added (green), modified (amber) and deleted (red wedge) lines against `HEAD`; clicking a marker opens an anchored peek with that change's old/new lines, `N of M`, previous/next, close (Esc) and **Revert this change** (one undo step, not saved), and `F7`/`⇧F7` step between changes. Untracked files, non-Git folders, local picker files and files whose `HEAD` text is loading or unavailable show no markers. The TUI keeps its current file view and keys. Native macOS Rune can also open picker-selected local files (⌘O) outside a workspace without granting Core filesystem access. |
| `diff` | A Git change |
| `tool diff` | Rune's tool-edit or changed-files diff (`Tab::DiffDoc`, kept in `s.diff.docs` for the session; restored layouts drop it as unavailable) |
| `terminal` | A user terminal ([terminals.md](terminals.md)) |
| `browser` | Core browser tab pane in Rune (`browser_pane.rs`; Rune-only, user-approved), live where available and screenshot otherwise; placeholder in NSH |

Rune Markdown tabs offer **Source**, **Live** (click a rendered block to edit its source) and **Rich**
(edit rendered paragraphs and `#` headings directly, the initial default). Hover over the toolbar icons for
their names. A Live block's gutter numbers the current buffer's physical source lines (matching Source and
⌃G), and its height follows the wrapped text at the available width; prose uses reading typography while code
and tables stay monospace. **Settings › Editor → Default Markdown view** (also in the editor's gear strip)
remembers Live or Rich as the default on this client. Use Live or Source for structures that Rich displays read-only, including lists,
tables and fenced code. ⌘F and ⌥⌘F search and replace in source. Local macOS tabs require a fresh picker
selection after restarting Rune. If a save conflicts with a disk change, copy your edits before closing
the tab and reopening the file.

Rune's source editor adds multi-cursor (Alt-click, ⌘D next occurrence, ⌥⌘↑/↓, Esc collapse), line
move/duplicate (⌥↑/↓, ⇧⌥↑/↓), per-language comment toggle (⌘/, scoped to the focused editor),
Tab / ⇧Tab (VS Code semantics: Tab inserts to the next tab stop at each caret when the caret or
selection is on one line, replacing a same-line selection, and only a multi-line selection indents
lines; ⇧Tab outdents each caret's line; the palette's Indent selection / Outdent selection commands
stay line-based), auto-indent and bracket auto-close/matching, current-line highlight, a
word-wrap toggle (⌥Z), a whitespace background toggle (⇧⌥Z), leading-whitespace indentation guides
(on by default, **Settings › Editor → Indentation guides**), and **Settings › Editor** rows for
trim-trailing-whitespace / final-newline on save (both off by default) and the default Markdown view.
These settings are saved per Rune client; the editor's gear strip is a shortcut to the same values and
stays in sync with Settings. Language detection covers the
toolkit's top languages plus common shell dotfiles; indentation is detected from content and can be
overridden from the footer. Files over Core's 1 MiB text cap stay on the info card, which now says
they open in the system editor. Sticky scroll is not drawn; the whitespace toggle uses subtle
background marks rather than glyph substitution.

The Rune browser pane has one toolbar strip above the page in both modes. It never wraps, scrolls or clips: refresh,
title / URL (the URL ellipsizes first) with loading, error and agent-driving status, a Live / Screenshot chip, icon
buttons for open in browser and a browser-wide "pages prefer dark" toggle (not the OS theme), comment on/off, pause /
resume animations, Send all and a pins dropdown (list and Clear all), then Show/Hide, Bring to front and Close tab.
When the pane is narrow, Pause, Send all and Pins move into a ⋯ overflow menu, then the browser-window actions and the
chip follow; Close tab always stays. Refresh, the dark preference and commenting need the live viewer and show
disabled in the screenshot fallback. The live page is shown full-bleed directly under the strip, unscaled and anchored
top-left; Rune sends the display refresh rate to the engine (`SetFrameRate`) on connect and when it changes.

The inspector stays its own web page.

## Operations

- **Open** goes to the focused group; an existing tab there is activated. **Open to the side** (Ctrl/Cmd+click, or the
  action) opens in the group to the right, creating it if needed.
- Opening a subagent or returning to its root stays within that group's root session tab; it does not add tabs to
  the other groups.
- **Split right / down** shows the active file, diff or session again in a new group beside or below (same buffer). A
  terminal tab creates a **new terminal** in the new group, because one PTY's control and size cannot serve two views.
- **Join right / down** moves the focused group's tabs into its neighbour that way (appended; the moved active tab
  stays active) and closes the split. Unavailable, and absent from the menu, when there is no neighbour.
- **Move tab to group** left, right, up or down moves the active tab; the target is focused and an emptied group is removed.
- **Drag:** inside a strip reorders; onto another strip moves (Alt/Option copies); onto a group body shows five drop
  zones (left, right, top, bottom split; centre moves into the group). Dividers resize. Esc cancels. The TUI uses the
  mouse in Ghostty as well as the keyboard actions.
- **Close** closes the active tab. The last tab of a group removes the group and its space goes to the sibling.
  In both clients, middle-click closes the pointed tab (the × or the tab itself), using the same confirmations; on
  the New session tab it closes the tab and keeps its draft, as its × does.
- **Limits:** a split that would leave a pane below the minimum (TUI about 20 × 5 cells) is refused with a toast saying why.

## Terminals and unsaved files

Terminal tabs keep the [terminals](terminals.md) contract (control, read-only banner, detach versus terminate). There
is no hiding: closing a terminal tab terminates it, asking first while it runs. A file tab with unsaved changes shows a
dot; closing it, or a group holding it, asks Save, Discard or Cancel. One buffer serves every tab of the file.

**Rune desktop tabs (Rune only; TUI unchanged):** a single click on a Files-tree file or a Git/search row opens an
italic **preview** tab that the next single click in the same group replaces (one preview per group). Editing,
saving, or double-clicking the file or its tab pins it; a dirty tab is never replaced. Session, terminal, browser and
other non-file tabs are unchanged, and timeline links open pinned tabs. The dirty dot is a separate mark that the
hover close × replaces. Right-clicking a tab (or the palette) offers **Close others** and **Close to the right**,
which guard dirty files once for the batch with their list and close nothing until confirmed. **⌘⇧T** reopens the
most recently closed file, diff or session tab at its old group and position (up to 20, repeated presses walk back;
restored pinned). **⌃Tab / ⌃⇧Tab** walks the focused group's most-recently-used tabs; Rune reports no Tab key-up, so
each press activates immediately over a frozen order and the MRU history commits when the walk settles. **⌥⌘S** saves
every dirty file through the revisioned save, leaving stale conflicts unsaved and reported. The Editor setting
**Auto-save** is off (default), after delay (1 s after the last edit) or on focus change (tab, group or window blur);
a file without a path is never auto-saved, and a stale-save conflict stops auto-save for that file until resolved. The
preview flag is not persisted: a restored layout pins its preview.

## Restore and narrow widths

The layout is **client-local** (TUI prefs, NSH `Storage`), keyed by project and worktree, and is not shared through
Core. On start a client rebuilds the saved layout. Tabs whose resource is gone (closed session, deleted file,
terminated terminal) are dropped quietly and empty groups collapse. A fresh worktree gets one group with its sessions.
Switching project keeps each project's layout, terminal tabs included: the new project's saved terminal tabs stay until
its own terminal list arrives (the previous project's list never prunes them; both clients), and the previous project's
viewed session is not added to the layout being restored. A tab closed by the user stays closed after a restart.
A new-session draft has no worktree of its own, so it stays in the layout it was opened from; it never loads the main
checkout's layout, whose focused session would otherwise replace the draft at once (both clients).
**New session** (**+**, a shortcut, the `session.new` command, or a project with no sessions) creates the **New
session** tab at once, focused and first on the left in an empty project, whether or not anything is typed. It is one
per project and worktree, kept like any other tab when switching tabs, groups, projects or notifications, or when the
composer becomes empty; a later New session action focuses it. It keeps its composer text, attached images/pastes and
its model, effort, agent/mode and worktree choices, restored on return, and it is saved with the layout like any tab,
draft text and picks included, so it survives a restart (images stay in memory and the tab says how many were lost if
any). Close it with **×** or the usual close-tab command: closing an empty one asks nothing, closing one with text
keeps that text for the next New session (its picks reset); when a session is created from the draft, its session tab
takes over in place (both clients, 2026-12-20; supersedes the in-memory-only draft tab of 2026-12-12).
The viewed session chose the worktree, so a restored layout brings that session's tab forward rather than opening
its own saved focused tab: a session of another worktree would swap the layout back, and the two would alternate
(both clients).

Below the width that fits the layout's minimums, the client shows only the focused group, with a marker in its strip
that others are hidden. The saved layout is kept, not rewritten.

## Controls

Defined once in `interface/manifest.toml` (ids `layout.*`), shown in the palette and the group menu (the glyph at the
strip's right end). Leader keys follow Ctrl+X.

| Action | Id | Leader | Menu |
| --- | --- | --- | --- |
| Split right | `layout.split_right` | `\` | yes |
| Split down | `layout.split_down` | `-` | yes |
| Join right | `layout.join_right` | `shift+right` | when possible |
| Join down | `layout.join_down` | `shift+down` | when possible |
| Focus group left / right / up / down | `layout.focus_left` ... | `left` `right` `up` `down` | no |
| Focus group 1 / 2 / 3 / 4 (Rune) | `layout.focus_group_1` ... | none (Ctrl+1..4) | no |
| Move tab to group left / right / up / down | `layout.move_left` ... | `alt+left` ... | no |
| Close tab | `layout.tab_close` | `w` (TUI also Ctrl+W) | yes |
| Open to the side | `layout.open_to_side` | none (Ctrl/Cmd+click) | row menus |
| Group menu | `layout.group_menu` | `.` | is the menu |
| Zen mode (Rune) | `layout.zen` | `z` | no |

Alt+X (`/close`), Alt+[ and Alt+] keep their ids (`session.tab_close`, `session.tab_prev`, `session.tab_next`) and act
on the focused group's tabs. Ctrl+\` is `terminal.open`: it focuses the most recent terminal tab or opens one in a
split below the focused group.

## NSH (desktop and web)

Code: `nexus-nsh/src/layout.ts` (the pure tree and every operation, tested in `layout.test.ts`), `src/layout-state.ts`
(signals, persistence, reconciliation, actions) and `src/ui/groups.tsx` (strips, bodies, dividers, drop zones).

- **Minimum pane:** 200 x 120 px (the TUI's 20 x 5 cells at NSH's 9.6 x 24 px text cell, rounded up). A split or a
  drop that would leave either half smaller is refused with the `layout.too_small` toast (`{cols} x {rows}` filled with
  20 x 5), a divider stops at the minimums of everything it separates, and below the width or height that fits every
  group at the minimum the client draws only the focused group, with the `layout.hidden_groups.*` marker in its strip.
- **Persistence:** `Storage` key `nexus.layout.<project id>.<worktree path or "main">`, a JSON tree
  (`{ v: 1, root, focus, seq }`). Session tabs always mirror the project's open sessions (a session opened or closed
  anywhere gains or loses its tab); file, diff and terminal tabs belong to the layout. Switching worktree swaps the
  layout; a file tab with unsaved text is carried over rather than lost. Restore drops a session that is gone or
  archived, a terminal that is closed and a file that no longer reads, without a message.
- **Several sessions side by side:** every drawn session group shows its session's own live timeline and its own
  composer (that session's draft, agent, model and effort; drafts are kept per session). The focused group's session
  is the viewed one and its composer is the live editor; pressing another group's composer (or anywhere in that group,
  or the leader's arrows) focuses that group, makes its session the viewed one and puts the caret in its composer.
  Opening a session (sidebar, search, notification) focuses the group already showing it, so the tab highlight follows;
  the focused group is preferred when it holds the tab, else the first group that does; only a session shown nowhere
  opens in the focused group. NSH: `PeerTimeline` (`src/ui/timeline.tsx`, rows built inside `Model.withView`, the
  TUI's `swap_in`), `PeerComposer` (`src/ui/composer.tsx`), views kept by `Model.pin` and loaded by `Sync.watch` (again
  after each resync), driven by `backgroundSessions()` in `src/layout-state.ts`. TUI: `peer_split` /
  `draw_peer_composer` in `render/groups_ui.rs`, `Target::PeerComposer`.
- **Terminals:** one controller per terminal (`src/terminal-panel.ts`); a terminal that is the active tab of a drawn
  group is attached and live, so two visible terminals both stream. Terminal screens are one flat layer keyed by
  terminal id and positioned from the layout rectangles, so a terminal tab dragged or moved to another group keeps its
  mounted WebView (no remount, no reattach, no replay).
- **Drag:** a tab drags after 6 px of travel. Over a strip it reorders or moves (insertion marker); over a body it
  shows the five zones (an outlined rectangle over the half or the whole body). Alt/Option copies (never a terminal),
  Esc cancels with the `layout.drop.cancelled` toast. The pointer's modifiers are read from the last mouse move over the
  area, because a press carries none.
- **Esc** no longer closes a file: a file is a tab. Close it with the tab's close button, Alt+X or Ctrl+X W.

## Rune

Code: `nexus-rune/src/layout.rs` (the pure row/column tree, every operation and its unit tests) and `src/ui.rs`
(strips, bodies, drop zones and dividers).

- **Tree and minimums:** a split has children and ratios; normalize merges a split of its parent's direction and
  collapses one-child splits, so rows and columns nest freely. A pane keeps NSH's 200 x 120 minimum; dividers are
  `rune-kit` `SplitPane` handles that drag, clamp and step with the keyboard.
- **Keys:** the manifest's `layout.split_*`, `layout.join_*`, `layout.focus_*`, `layout.move_*`, `layout.tab_close`
  and `layout.group_close` ids are implemented, and the group menu mirrors the split, join and close rows.
- **Group focus by number (Rune):** `layout.focus_group_1` to `layout.focus_group_4` on Ctrl+1 to Ctrl+4 focus
  groups in reading order (left to right, then top to bottom, from the layout tree) and are unavailable when that
  group does not exist. Cmd+1 and Cmd+2 stay with the sidebar tabs; a focused terminal keeps Ctrl+1 to Ctrl+4 for
  itself, as it received them before group focus existed.
- **Zen (Rune):** `layout.zen` (Ctrl+X `z`) hides the project rail, both sidebars and the top bar and shows only
  the focused group; running it again or pressing Esc when nothing else handles Esc restores exactly the previous
  shell state. It is never persisted, so a restart opens normally. Palette session and file opens work inside zen.
  A hidden approval or question stays as a small waiting indicator; clicking it leaves zen and opens that session.
  Asking for something zen hides (Settings, a sidebar or the right panel) ends it and shows that. On macOS a bare strip
  above the tabs keeps the window buttons clear and moves the window.
- **Breadcrumbs (Rune):** `src/breadcrumbs.rs` replaces the path text in source and media headers with folder
  segments from the workspace or worktree root to the file, or from `~` or `/` for host files. Each segment opens
  an anchored dropdown of the entries beside it, folders first with the current entry marked; choosing a folder
  shows its contents in the same dropdown, and choosing a file opens it through `open_path` as a preview tab in the
  same group. Arrows, Enter and Esc drive the dropdown; a narrow header collapses middle segments into `…` while
  the file name stays visible. Listings are requested only when a dropdown opens and stale replies are dropped.
  Diff tabs keep their present header.
- **Group menu:** the `⋯` at the strip's right end opens an anchored popover below its trigger (0.96 scale from the
  trigger, the kit's overlay spring, elevated), so opening it never pushes the timeline down; an outside press closes
  it, and the menu includes **New terminal** (`layout.terminal.split`). The divider is a visible `border_strong` line
  with a 10 px hit target and a keyboard Tab stop; session, tab and project switches replace the timeline's rows in
  one frame rather than fading them.
- **Tabs & overflow:** pressing the active session tab opens session rename; tab close buttons keep the tab title in
  their accessibility labels; Cmd/Ctrl-clicking a session row opens it to the side (not headless-tested). Below every
  group's minimum, only the focused group is drawn and the strip shows the `layout.hidden_groups.*` count
  (`layout::collapsed`). The `browser` tab kind renders a live pane (`src/browser_pane.rs`, Rune-only, user-approved)
  with Core's 2 s screenshot refresh and Show/Hide, Bring to front, Take control/Hand back and Close tab controls.
- **Drag:** dropping on a body's middle moves the tab in; any outer quarter splits that way, without the old
  single-direction restriction. Strips reorder and move as before.
- **Session groups:** a focused session owns the live composer; another group's session shows its own timeline and
  NSH's `PeerComposer`: that session's saved draft, agent · model · effort row (provider at 560 px), folder line,
  muted send arrow, busy hint and working bar. Pressing it focuses the group and restores that session's draft in
  the live composer.
- **Timeline rail and scroll bar:** both clients draw a message rail once a session has two user-side inputs: a
  centred column of evenly spaced dots just left of the scroll bar gutter (one cell left in the TUI), one per turn
  (typed messages, steers, `via Manager` and delivered queued messages), never grouped or numbered. The turn in view
  is the largest, full-contrast dot (white in dark themes, near-black in light); the neighbouring turns are one step
  larger and the rest are small and muted. A long column compresses its spacing, then windows around the current
  turn and fades the ends. Hovering a dot grows it (eased ~120 ms) and shows the message excerpt only; clicking
  jumps to that turn, and `[`/`]` (TUI) or `cmd+[`/`cmd+]` (Rune) with `alt+up`/`alt+down` step between turns.
  The scroll bar is a thin rounded line with a heavier thumb in the gutter, with no markers on it, visible only
  while the pointer is over its gutter or while dragging (fades in and out over ~150 ms). Dragging the thumb
  scrolls 1:1 with the pointer; a gutter click pages in Rune and jumps to the clicked point in the TUI. Rune's line
  uses a fully rounded 2 pt thumb that widens to 5 pt on hover, dims at rest and strengthens while dragging;
  movement eases over 120 ms. Reduced motion lands every change at once. Settings › Appearance › Message rail and
  Scroll bar switch the rail and bar. Rune's other `rune-kit` scroll views (sidebar, Settings, file editor, usage)
  keep their fully rounded 6 pt thumb widening to 10 pt over 120 ms and a hover-only track (2026-12-20 for both
  clients' rail and scroll bar; Rune-only scroll-view polish from 2026-12-06; [porting-ledger](porting-ledger.md)).
- **Diff tabs (Rune):** Git changes, file-buffer diffs and tool-edit/changed-files tabs share one component
  (`src/diff.rs` pure model and `src/diff_view.rs` view). Side-by-side and inline toggle, remembered client-locally
  (`rune-diff-style.json` / `nexus.rune.diff`); below 1100 px the view is inline and the toggle says why.
  Changed line pairs get word-level highlights, with a similarity cut-off; the current change keeps its red/green
  lines and carries a thin accent bar at the left edge instead of recolouring them. Full-text diffs use a bounded
  Myers diff (common prefix/suffix trimmed), collapse unchanged regions ("Expand N lines", plus ±20 steps for
  larger regions), and fall back to a stated region block when texts differ too much (a Git diff falls back to its
  stored hunks); patch-only tool hunks never collapse and say so. Git diff loads are generation-tagged, keep the
  previous document while reloading and drop stale replies; buffer diffs are cached on load/edit, not computed per
  frame. Header shows path, `+N −M`, the change position ("3 of 12") and previous/next buttons; `F7`/`⇧F7` navigate
  changes (`diff.next_change` / `diff.prev_change`, clients nsh only; the same commands also step gutter changes in
  a Source editor tab, while the TUI keeps F7 for `@path`). Draws at most 2,000 visible rows after collapsing and
  states how many rows are hidden. A timeline edit/write/patch row has
  **Open diff** (its stored hunks, or an honest synthesized write/old-new patch). Clicking a desktop activity row's
  `+N −M` counts opens its collapsible multi-file diff; repeated edits to one file
  keep `Edit 1`, `Edit 2` in order.
- **Persistence:** `src/layout_store.rs` saves desktop trees by project and worktree in `rune-layouts.json` under
  `NEXUS10_HOME` (browser: `nexus.rune.layouts` in localStorage). It restores the tree and focus, drops missing or
  archived sessions, re-reads files and drops failed reads, and checks terminal IDs against Core before pruning
  missing terminals. A file tab keeps the project and workspace root it was read from, and switching worktree
  carries unsaved file tabs into the newly selected layout (as NSH does) rather than leaving them behind; their
  buffers save through that original root. The phone does not use the tree.

## TUI

Code: `nexus-tui/src/groups.rs` (the pure tree, every operation and the tests; no drawing), `src/app/tabs.rs` (the
glue: restore, live state, commands, closing, drag), `src/render/groups_ui.rs` (strips, bodies, dividers, drop zones)
and `prefs.rs` (`layouts`).

- **Cells:** a split puts a one-cell gutter between its children (the divider a drag grabs); a group is its rect, row 0
  its strip. The minimum pane is 20 x 5 cells, strip included. Below the area that fits every group at the minimum
  the client draws only the focused group with the `layout.hidden_groups.*` marker at its strip's right end; the saved
  layout is not rewritten.
- **Persistence:** `tui.json` key `layouts`, one tree per `project + worktree`. The viewed session's worktree decides:
  viewing a session in another worktree swaps layouts as a project switch does (the old one is saved, the other
  restored or fresh); a worktree listing arriving late only names the layout already shown. Every open session has a
  tab in whichever layout is current. Restore drops a session that is gone or archived,
  a file that is not on disk and (once the terminal list is read) a terminal that is gone, without a message; an
  unreadable layout is skipped, not the file.
- **Live content:** the focused group's active tab has the keys (the viewed session with its timeline and composer,
  the open file or diff, the attached terminal). Terminals: every terminal tab that is the active tab of a drawn
  group streams into its own screen (one attachment and one stream task per terminal, `Parked` in
  `terminal_panel.rs`); the focused one is the attached terminal and alone takes control and input, the others are
  read-only, and the PTY resizes only for the controller. Focusing a group takes control on its existing attachment;
  a terminal whose tab is closed, covered, or in a group hidden by the narrow collapse is detached. Files: another
  group shows the last text seen (the shared buffer when it has unsaved changes). Sessions: every drawn session tab
  shows its own timeline, read-only and following the latest message, over its own composer (`draw_peer_composer`:
  the session's draft, agent, model and effort; a click is `Target::PeerComposer`, which focuses the group and its
  composer); only the focused group's session has the live editor, selection and input. The reducer keeps a view per session (`Model.cached`, with
  `Model.pinned` views that are never evicted); a drawn unfocused session is pinned and its history is watched
  (`SyncCommand::Watch`: loaded when it first shows and again after each resync), and events reach pinned views as they
  reach the selected one. The timeline of such a tab is built by swapping its view in as the selected one for the build
  (`Model::swap_in` / `swap_out`, `App::background_timeline`, cached by session and width), so `timeline::build` and
  its call sites are unchanged. A tab that is closed, covered, or hidden by the narrow collapse is unpinned and
  dropped from the watch (the same visibility rule as terminals). Not carried to those views: wire/tool scratch
  (live tool output) and the diagnostic events, which only the selected view records, so a background timeline
  shows stored messages, summaries and the streaming text but not in-flight tool detail.
- **Editor:** one buffer per file; a dirty buffer is kept aside when its tab is not in front and given back when
  the file is read again (`stale` when the file moved on). Closing a dirty file tab asks Save, Discard or Cancel
  (Save closes it when the write lands; the group prompt is not needed because only one tab closes at a time).
  Esc ends a find but does not close a file; `Ctrl+X` is the editor's cut while it has the keys, so the leader
  commands are reached from the palette, the group menu or `alt+x`, `alt+[`, `alt+]` there. Rune and NSH arm the
  Ctrl+X leader even while a file or the composer has the keys, so Ctrl+X never cuts there.
- **Pointer:** a press on a tab starts a drag (a release without movement is a click, a click on the viewed tab
  renames the session); over a strip it shows an insertion mark, over a body the zone (reverse video over the half or
  the whole body); Alt copies; Esc cancels (`layout.drop.cancelled` toast). A divider drags within the minimums.
  Ctrl+click on a session, file or changed-file row opens it in the group to the right, as does **Open to the side**
  in the row menu.
- **Terminals:** the PTY resizes with the pane, controller only; see Live content above.

## Right sidebar

In Rune desktop and the TUI, click the composer’s context meter to see occupancy, remaining tokens,
price tiers when known, and session token usage and cost. Hovering does not open a second readout.
The **More** button opens the right sidebar’s **Context** tab, which shows the estimated breakdown, session counts
and usage totals. **Cached input** is cache-read tokens divided by total session input tokens, not the
fraction of the current context window. Rune shows a window grid, cache bar, and breakdown bars; the
TUI shows the figures as text. The breakdown separates conversation and tool calls and results from the
tool definitions. The estimated breakdown and the measured window need not match.
Sidebar token figures have no `~` prefix: an estimated window is labeled **Estimated context**,
and the breakdown has a single estimate note for all its figures.
In Rune, the copy icon beside the session ID copies it to the clipboard.

**Subagents** and the other session resources (live kernels, background shells, agent browser tabs) open from
the location line's chips as anchored popovers above the chip, or from `/resources` / the palette as one
centred dialog. Clicking the same chip again or Esc closes it; another chip switches to its list. Choosing a
subagent row opens that session; opening a kernel (its row, or the kernel chip when there is one kernel) fetches
`GET /api/kernel/{id}` and shows its created and wall-clock last-used times, creator and user sessions,
variables and recent cells, with a confirmed Delete. Both clients show the same popovers.
