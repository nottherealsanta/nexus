# nexus-nsh

The shared NSH client for Nexus Core: web, macOS and iOS. It speaks only the Core
HTTP API. The web build goes through the host proxy (`scripts/serve.mjs` adds the
bearer token; the app itself never sees a credential). A native build talks to
Core directly: on macOS it finds a local Core in `~/.nexus/daemon.json` and reads
its token, so there is no token or pairing code to enter; iOS connects to a Core
on the network by address. Both remember an address once chosen. It
reads the same shared interface data as the TUI:
`../interface/manifest.toml` for commands, keys, `when` rules and settings order,
and `../interface/theme.toml` for colours, roles and glyphs. Both are converted
into typed modules by `scripts/gen.py`; no id, label, colour or key is copied by
hand.

The app itself is TSX (`App.tsx`, `src/`); `package.json` is tooling only.

Core's experimental `claude` Messages provider has unprefixed model names,
model-specific effort choices, regular/1-year browser sign-in, read-only signed-in CLI profiles and direct subscription usage. Connection notes preserve line
breaks, matching the TUI. Shared fixture: `../interface/scenarios/claude-direct.json`.
Direct's user-approved Claude Code compatibility instruction is included verbatim in System prompt details;
the frozen agent instructions follow unchanged, matching the TUI.

`/btw <question>` opens a live read-only side-question modal, including on mobile and while the parent is busy.
It shares the parent's settled cached prefix but never changes its context. Compact tool rows and a `N/10`
budget accompany streamed Markdown replies. `i`/Expand inherited context shows the copied request prefix;
`c`/Expand context shows the full ordered side-run context, including its marker, tool arguments/results and
notices. Esc/close cancels a running side question, not the parent. Child checkpoints recover missed stream
events after reconnect. Past-answer navigation is not yet offered. `/continuation` is removed;
`/continue` and `/origin` stay.

The timeline lets the NSH virtual list preserve the visible row when measurements
or splices change content above it; the app does not apply a second height
correction. Following the latest message and restoring a session's position remain
app-controlled. The latest control appears only when timeline content extends below the viewport, excluding the blank
streaming slack; scrolling down to the real end resumes following. Deferred follow commands are scoped to the session that queued them. Stable keyed list slots update
row content without making the installed NSH List discard measurements between distant changing rows.

Alt+Enter (Option+Enter on macOS) in the busy composer is `composer.interrupt_send`: it cancels the turn and sends the draft first. Allow for this session on an approval card moved from `alt+enter` to `cmd+shift+enter`. Mobile has no such control.

**Open inspector** stays inside NSH, using the same authenticated transport as the
session (Inspector API v2), and does the same as the Rust TUI with buttons, inputs and the
same keys. Six views: Timing (one shared-axis Gantt, lanes grouped by session, a fixed ruler,
zoom/pan/Fit, first-byte markers only where recorded, "end unknown" spans),
Conversation,
Steps, Requests, Raw and Questions. Rows show Core's `summary`; pressing one expands its exact
`detail` JSON, and "Load full record" fetches `/inspect/record` when it was clipped. Older/Newer
use cursors; the Sessions chips (or `[`/`]`) inspect another session of the tree; the search box,
Kind/Status buttons and event-type box are filters sent to Core. A state line shows Live, Paused
or Disconnected (offline data says "not current"); the modal coalesces session stream changes and checks `/inspect/head`
while open, refetching only on change, and Pause live/Refresh are always there. Selection,
expansion, scroll, zoom and filters are kept per session and view. The cache panel labels the
session lifetime and the displayed page separately, with coverage, the hit-rate denominator,
per-model rows and unknown writes; `omitted` and notes are listed. Keys are the `inspector.*`
commands in `interface/manifest.toml` (the same bare keys as the TUI). The Sessions tree is a wrapping one-line list like the TUI's, and `j`/`k` keep the selected row in view.
See [the inspector guide](../docs/inspector.md).

Open session tabs follow title changes as they arrive from Core, including automatic names and changes made in another client.

The Rust TUI is the visual reference for the shared NSH app. NSH uses Google Sans
for interface text and prose and a centred reading column (at most 946 px wide; the TUI caps at 120 cells) with a fixed 12 px
outer gutter, with a 16 px left inset for user messages and activity groups. Tool labels and arguments, and child-session labels and metadata, use 16 px text. Desktop and web controls use bundled,
theme-tinted SVGs, including icon-only desktop sidebar tabs in a compact segmented
control whose names and shortcuts appear on hover, and the Settings row alongside its label. The narrow drawer retains
tab labels. Open and closed sidebar indicators use distinct icons; timeline status
and animated running marks retain their shared TUI meanings. Rounded surfaces,
hover, focus and pressed states are screen-specific presentation, not different
placement or behavior. Manager consent uses a translucent solid surface without
backdrop blur so that GPUI can render it too. Icon-only buttons retain accessible
names and tooltips.
The desktop session-search button, `/search` and `/search <text>` open the session switcher with its
search field focused and the argument prefilled; on a phone `/search` opens the Sessions list with its
inline field focused and filled, and `/search` without text clears it. Phone segmented controls and tool
toggles use 44 px touch targets; mobile navigation remains unchanged.
The mobile Sessions list groups waiting sessions under Needs you, followed by Running and Recent;
waiting takes priority over running, and rows show an attention or running indicator and relative time.
In a phone conversation, a left-edge swipe or Back returns to the full Sessions tab (there is no drawer). The phone project
picker offers All projects as well as individual projects; an individual selection sets the new-session project.
Phone approval cards use a compact command preview and larger two-column choices while retaining allow once,
allow for the session, deny, and deny with a note. A `grantable: false` card hides Always allow; the browser
hand-back card says **Hand back** and **Keep control**, and the Sessions row's quick action and note follow it.
Phone Settings groups its mobile sections into drill-in pages and shows the saved Core address and current
connection state. The connection card opens manual setup, which includes LAN/Tailscale and trusted-network guidance;
QR pairing and latency monitoring are not yet available.
On phones the shell reserves space for the software keyboard, and the conversation header offers Back to
Sessions and, while the keyboard is visible, Dismiss keyboard. Returning to a conversation keeps its draft.
The phone composer inserts a newline on Return; Send submits, and long-pressing Send while busy offers queue or
interrupt and send. The selector row is three quiet pills, no chevrons: the agent's first three letters, the model (all the remaining
width, truncating in the middle) and a short effort (min, low, med, hi, xhi, max, off, def).
Narrow desktop/web headers show one flexible title instead of a fixed-width tab
strip and add button, matching the Rust TUI's narrow header. Session switching and
creation remain available through the sidebar and shortcuts.

**Ctrl+R** (`composer.history_search`, the same key and list as the TUI) opens a filterable list of this project's earlier prompts from Core, newest first and each once; Enter replaces the draft with the chosen prompt and focuses the composer (a pending question still locks it). Up and Down recall in the composer is unchanged. Reconnect to Core keeps its leader key and banner button. Reload window (`app.reload_window`, slash `/reload`, palette; `Cmd+Shift+R` in NSH, `Ctrl+Shift+R` in the TUI) throws away what the client learned from Core (model, caches, timelines, pending UI state), fetches `/api/info`, the snapshot, the selected and watched history again on a new event stream, and repaints. The root is unmounted and mounted again (no page reload: the app realm cannot reload itself), so component state resets too; preferences, layout, the selection, open tabs and files, and composer drafts survive.

When Core's `/api/info` says `stale` (its running code differs from the checkout), the desktop and web banner says **Core is running old code** with **Restart**. Restart asks before interrupting a running turn and then posts `/api/restart` with `force`; the client reconnects and resyncs. The phone omits this notice (cut-down client).

Question cards scroll to reveal all questions, choices and option previews. A one-question ask answers in
one step: choosing a single-choice option submits it at once and Enter in the free-text line submits that;
a multi-select still has one `Submit answers` button, and a two-or-more-question card keeps the current
flow. Context text stays with its question across session switches and is dropped when the question is
replied to or cancelled. While a question is current, no send, steer or queue leaves the composer and its draft
stays untouched (the phone's composer says `Answer the question above`); approvals keep their
normal deny-with-a-note composer. Accessible names on each choice and text field include the question, so
controls remain distinguishable when navigating a multi-question card. Narrow connection banners show up
to three lines of their recovery explanation; the complete message remains in the banner's accessible name.

Image previews include a visible Close button for touch and pointer users; long image
names are truncated in the title while the image retains its accessible name.
In the projects overview, accessible row names include project and session status,
and archive toggles announce their count and expanded state. Long project and session
names yield space to the visible status.

## Workspace terminals

**Attach selected output** freezes the rendered selection and previews the exact text
that **Add to draft** will insert. The scrollable preview includes terminal ID/name,
project/workspace, the acknowledged stream sequence at capture request, an untrusted-data
warning and exact included/omitted UTF-8 byte counts (16 KiB selection cap). Earlier
history may be unavailable; these counts describe selected text, not raw PTY history.
Actual source session/turn/tool/job IDs are retained when recorded, never guessed.
Confirmation appends without replacing selected draft text. Cancel changes nothing. Only normal composer send adds the draft to model context;
new output never updates an existing preview or draft. Switching drafts before
confirmation fails visibly rather than attaching to another session.

Closed resources are omitted from the restored layout.
Exit immediately disables input and updates the tab; a late control acknowledgment
cannot make an ended terminal writable again.

Desktop and web show Core-owned terminals as **tabs** in the layout's groups ([docs/layout.md](../docs/layout.md); the bottom dock is gone). The terminal shell indicator in the activity strip and ``Ctrl+` `` (``Ctrl+Shift+` `` / `Ctrl+~` are the same physical key) focus the most recent terminal tab, or open a new terminal in a split below the focused group when none exists; the separate **kernel** indicator has no count. The shortcut works while the terminal screen has focus and is never sent to the shell. A terminal tab shows a running or exited dot, its name and **×**; double-click the tab or use the pencil to rename. The pane toolbar offers rename, take/release control, attach selected output and copy output; hover an icon for its label. A new terminal comes from the group menu (**New terminal**) or the palette. The xterm.js screen is embedded in a WebView and is not part of the session or model context. There is no hiding: closing a terminal tab terminates it, with confirmation if running; splitting a terminal tab creates a new terminal in the new group. Every visible terminal pane is attached and live (one controller per terminal in `src/terminal-panel.ts`); a tab that is not its group's active one is detached and replays when shown again. Terminal screens live in one flat layer keyed by terminal id (`src/ui/groups.tsx`), so moving a terminal tab between groups, including by drag, moves the mounted WebView: no remount, no reattach, no replay (by construction; the web run was not measured). Opening a terminal attempts to take control; a read-only terminal offers **Take control**. A discarded-history notice means replay is lossy. Output cannot write the clipboard: select text and use **Copy output**.

NSH waits for Core to accept the terminal stream before requesting control, without waiting for shell output.

Keyboard routing assumes the focused WebView receives keys after NSH's keymap has been overridden with pass-through bindings. The web renderer uses a sandboxed iframe; the macOS host has a native key monitor that consumes matching shortcuts before dispatch, so simply ignoring shortcut callbacks is not sufficient. Ctrl+] moves focus to the group's tab strip; the WebView's key guard also intercepts the toggle spellings above and reports them to NSH instead of xterm, so they cannot reach the shell. Browser and OS reserved shortcuts remain platform-owned. A legacy terminal that collapses ``Ctrl+` `` into NUL looks like Ctrl+Space; NSH leaves that key to the shell rather than hijacking it. Native focus and input routing require a real macOS verification.

## Native hosts

The native crate and CLI use NSH 0.7.0 (revision `3f8ecd8b3c55ad6274c6babbf7ee55c4cd4ae359`). The experimental `nexus gpui` host loads
`capabilities.json` alongside `bundle.js`, including the filesystem grants needed
for local Core discovery. The AppKit `nexus macos` launcher remains separate.
Neither native launcher starts Core automatically.

The NSH terminal target is retired. Use `nexus tui` for the maintained Rust terminal
client. Its former launcher, rendering branches and captures are preserved in the
Git tag `archive/nsh-terminal-backend`.

A new session's first message appears immediately below its context preview in a
user-message band. The chosen settings stay visible until Core's message and history
arrive; there is no intermediate loading/default-header flash. This is local
submission state, not model context. Failures restore the draft in the new-session
view or, if creation succeeded, the created session. Prompt submission starts
without waiting for the session-history read.

Timeline text selection uses the platform's selection and manual-copy behavior.
Unlike the TUI, NSH does not automatically copy a selection on mouse release; this
client difference was approved for the TUI-first change in the porting ledger.

Final dictation adds the editable note `[Voice transcript — may contain errors.]`
at the top of the composer, once per message (including mixed typed/dictated
drafts), when the recording lasted at least 10 seconds. A shorter recording
inserts its words as plain text with no note; a later recording of 10 seconds or
more adds it then. The same note stays in the sent context and model input. Empty
or cancelled dictation does not mark a draft. A keypress in the composer stops
recording and keeps the transcript in the editable draft. Typed text still applies;
Esc stops without sending. Enter and the **Send** button finish transcription and
submits it; **Stop** finishes it without sending. Live previews wrap and preserve line breaks without
dropping the beginning of the recording. OS keyboard dictation cannot be identified automatically.
See [Voice](../docs/voice.md#transcript-provenance).

On iOS and native phones, Sessions, Manager and Settings are the three root tabs, in that order (`src/ui/mobile/`,
phone only; desktop and web are unchanged). A conversation is one page: it hides the tab bar and leads with an
icon-only back chevron whose accessible name is "Back to Sessions", as a messaging app does.

The conversation header has a **Files** button (user, 2026-12-03; `src/ui/mobile/files.tsx`, `files-logic.ts`): a read-only
browser of the session's own directory (`GET /api/project/{id}/files?path=&session=`, one level at a time, folders first),
with the current path as the title; a folder drills in, Back goes up a level and from the root to the session. A search field
uses `GET /api/project/{id}/files/search?q=&limit=&session=` and lists matching paths. Files the session changed (successful
`edit`, `write` and `patch` calls, from `files-logic.ts`) carry a small dot, as do the folders holding them. A tap opens the
read-only monospace viewer (`GET /api/project/{id}/file?path=&session=`, so a worktree session reads its own workspace);
binary, over-1 MiB, deleted or out-of-workspace files show a message. Large files draw 400 lines at a time (Show more).
**Share** writes the content to `${dataDir}/share/<name>` (`fs/promises`) and calls `Share.show({ files: [path] })`: the share
sheet gets the file itself, not text. nsh.json grants `share` and `fs` read/write on `${dataDir}/share`. No create, rename,
delete or edit; tool group rows stay non-expandable.

- **Sessions** is the project switcher as the title (name and a chevron: a sheet of projects and "All projects"; the choice
  both filters the list and is the project new sessions go to), a search field and sections *Needs you* (with a count),
  *Running* and *Recent*. A row has a project colour dot, the title, a relative time and either `Needs your input`,
  `Working` with a spinner, or the project. Long press opens the row menu (Rename, Archive or Unarchive); pull down to
  refresh. Pinned sessions, a catch-up digest and a "Used N tools" line do not exist on mobile (decided 2026-11-11).
- **A conversation** has a compact header (the back chevron, the title, the project and live status as a subtitle with
  its status mark, and an overflow menu with Rename and Archive). While running, the subtitle carries `Working` and the
  elapsed seconds (`Working · 11s`); the timer ticks in place, and waiting status keeps its own warning state. A tool
  group is one
  compact, always-collapsed summary row in timeline order: `1 thought, 2 commands` with a running, waiting or done
  status and its `+N −M`; it never expands, so a command, path, output or diff is not shown. A rightward drag on a
  20 px strip at the left edge goes **back to Sessions**, as iOS's back-swipe does (it claims only a mostly horizontal
  move, so scrolling and a code block's own horizontal scroll are untouched); there is no session drawer (user,
  2026-11-24). A **subagent** is a card in the parent's timeline (agent, task, live status, model and time) that opens
  the child session; there the subtitle reads `Subagent of <parent>`, and Back or the swipe return to the parent.
  A root's Sessions row counts its subagents (`2 subagents · 1 running`). Every row on the session page shares a
  28 px left gutter: text starts at its edge, and the status icons of tool groups, subagents and the pending turn sit
  inside it, with no card or border. The user's message is a filled bubble (`phone-user`) in medium-weight text. Back and the swipe keep the viewed session and its draft, where a tap reopens it and Manager and
  Settings are one tap away.
- **Composer:** one floating rounded card (26 px radius, `phone-card` surface) at the bottom: a full-width input (16/22)
  above a control row with the agent and model as neutral pills on the left and a plain mic and a round send on the
  right. Send fills with the text colour only when there is something to send; with an empty draft in a running turn it
  is Stop. Controls keep 44 px hit targets and draw 36 px circles; long selector names truncate. While an approval is
  in view the placeholder is "Or tell it what to do instead…": sending denies with that text as the note, and Deny
  takes any text there along. Pending messages, approvals, dictation, queue/steer and long-press send are
  unchanged. The phone has no bottom `Working` row or activity bar.
- **User messages:** a phone message shows only its text by default. A long press reveals its delivery tag, turn
  number, time, Copy and Fold controls; the message's accessible label carries its full text and that detail, with a
  hint for the gesture. Long messages keep their Show full control. The phone has no sticky user-message bar.
- **Reading:** assistant prose and the user's messages use the bundled Google Sans (16/23 and 16/22, tighter paragraph
  and bubble spacing). Fenced code, inline code, commands, tool arguments and output stay Monospace.
- **Approvals** show the command in a compact block (a Core `title` becomes the card heading and its `reason` the compact line, e.g. `Use your Chrome` with the reason), `Allow once` and `Always allow` (this session) as two big
  buttons, then "Tell it what to do instead" with `Deny` (the text goes to the model with the refusal). All targets are
  at least 44 px; the shell pads by `keyboardFrame()` so the keyboard never covers the card or composer, carries the
  home-indicator inset itself while the tab bar is hidden, and the bars pad by `safeArea()`. Questions keep the compact
  card with 44 px choices.
- **Settings** starts with a connection card (the Core's host and address, LAN / Tailscale / This device from the
  address, a live latency figure probed every 5 s and a small trace of the last 30 probes, failures in red, and
  Change), then a grouped list (Appearance, Notifications, Voice, Manager, Providers, About) whose rows push a page
  with the desktop's rows for that section.
- **Connect** (first run, and Settings > Change) is a numbered setup (start Nexus, run `nexus pair`, scan the QR code and
  paste the link), a pairing-link field with Paste, "Enter a server manually", recent Cores (kept in Storage) and, when
  a Core cannot be reached, an explanation (on a LAN address it names iOS Local Network permission) with Retry. `nexus
  pair` is a Core command ([daemon](../docs/daemon.md)); the app accepts its `nexus://pair?url=…` link or a plain
  address. Opening a `nexus://` link straight from the Camera app is not wired (no URL-scheme handler yet), and the
  app has no in-app QR scanner; the link is pasted.

The phone's look differs from desktop in rendering only: Google Sans for interface text and prose (`--font-ui`), rounded cards, composer and buttons, iOS-style large root titles, an accent-tinted selected tab and an icon-only back chevron in the conversation bar.

Desktop workspace surfaces are unavailable on phones. The Manager tab supports typed interaction; native voice
capture remains unverified. The search field is dismissed before opening a session.

Review the phone client in a browser (390x844, no Core needed beyond mocked routes): build with
`NEXUS_PHONE_PREVIEW=1 npm run build` (this makes the web build the phone client; `npm run gen` restores the normal
flag), serve `dist/Nexus`, and run `reports/mobile-2026-11-11/shots.mjs`. Headless tests for the phone idiom are
`phone-redesign.test.tsx`, `phone-session-controls.test.tsx` and `mobile.test.ts` (`nsh test <file>` without
`--target`). Simulator and signed device builds, and everything on a physical iPhone, are still unverified.

Idiom: only `platform.idiom === "phone"` is the cut-down client; an iPad shows the desktop/web layout (no iPad app, user 2026-11-12). On the phone, long-pressing Send while a turn runs offers Queue / Interrupt and send.

**Status (PLAN.md Step 12.5, in progress):** the shell, session list and filters,

**Sessions across worktrees:** within each project, root sessions form a flat list ordered by their latest user message, with creation time for a session without one, and active sessions before archived ones. There are no worktree headings: every row shows its checkout branch, or the linked worktree's folder when its branch is unavailable. The TUI follows the same rule. Test: `session-sidebar-order.test.tsx`, `sidebar-worktree-header.test.tsx`.

workspace session tabs, new-session view, timeline, waiting card, composer,
settings navigation, alerts, notifications and connection states are usable
against a real Core. Tabs show running, unread, failed and idle state; they
switch, rename and close without deleting sessions. Each project has its own open
tabs and last viewed session or new-session screen, held locally while the client runs.
Startup shows the launch splash (`src/ui/splash.tsx`): the `_/` logo in white, animated from the first
frame by a light sweep (no progress bar, percentage or step name; a quiet "Starting Nexus Core…" line after 5 s). It fades into the first live frame and is dismissed when a start fails.
The timeline has starting
context, Markdown (tables use a ruled grid with a distinct header and a Copy button for plain TSV, revealed by hover or focus as in the TUI; prose uses the 16/24 default in Google Sans; fenced code is a panel card with the language and
a Copy button and padded code; inline code is Monaspace at 12.5/20 on the panel), and three detail levels: finished activity groups collapse in low and medium,
while high expands their tools. Running groups show the latest five activities in medium (with earlier items announced), and waiting groups stay open. Each user
message is the turn's header: a full-width raised card (`#n · time` on the right,
with long messages previewed in six lines and expandable as sent,
Copy and Fold on hover) that folds to one line. Image previews and inline markers
remain visible without repeating generated attachment labels below the text; previews sit side by side in bordered squares and wrap as needed. A sticky copy of the current
user card sits under the header with `↑ #N` and can be clicked to return to the message.
It uses the list's first visible row rather than estimated accumulated heights, and hides
when a user message itself reaches the top. A subdued
`interactive.scrollbar` bar appears at the timeline's right edge while the reader
scrolls, then fades out after about a second; Settings → Appearance → Scroll bar turns
it off. The visible row and scroll geometry are scoped to the session, so a root's band cannot place the sticky
header over a child.

**Message rail.** Once a session has two of your messages, the timeline's right edge becomes a rail of the
whole conversation: every message is a mark where it falls (accent while it is on screen, muted otherwise),
the viewport is the band, and hovering a mark shows `#n · first line`. Clicking a mark jumps to its message
at the top of the timeline, and clicking or dragging the track scrolls there. It replaces the scroll bar
while it shows, takes no content space and is not drawn in a peer timeline. `[` / `]` in the TUI (and
`cmd+[` / `cmd+]` in NSH), with `alt+up` / `alt+down` as the alias in both, select the previous or next
message and scroll only as far as needed. Settings → Appearance → Message rail (default on) turns it off.
Desktop and web only: a phone never draws the rail or binds its keys, and its Settings omits the row.

Turn footers are a right-aligned meta row (`models · tools · 24.5Ki · 570o · 90r · 58%c · elapsed · finished`) with no
status word. Hover or focus reveals Copy (the last assistant message in raw Markdown) and Copy all (the complete turn,
in the [shared format](../docs/timeline-copy.md)), wrapping onto a row of their own above the stats when narrow; these controls are desktop/web only. Outcomes sit in a non-dismissible strip above the composer instead of timeline/footer rows: latest
error/interruption, retry or recovery, with an additional-diagnostic count. It restores on revisit, clears on busy,
offers `/continue` when applicable and Inspect on desktop. Full HTTP/body/history stays in the inspector; model-visible
notices/recovery messages and `via Manager` decisions stay in the timeline. A turn with no usage says `usage unknown`. A running turn has no footer; it appears only
once the turn is done, and the live thought stays inside the active activity
group. Settled history is rebuilt only on structural changes; text and reasoning
deltas update a coalesced live tail, and wire-only events do not redraw, so a long
session does not re-walk every message and tool detail per token. A new session stays at the top when its first message settles, keeping the context header in view without a first-message pin or spacer. Other sessions open at their latest message the first time and at their saved offset afterwards; they follow new content until the reader scrolls up (any upward scroll leaves follow at once, so streamed content never pulls the reader back), which shows the jump pill, and jumping or scrolling back to the end follows again. Height changes above the viewport keep the first visible row anchored. Durations read `0.4s`, `4.2s`, `1m 05s` and
`1h 02m`. The finish time is omitted when unavailable or while the turn is
running. Activity groups are 28 px rows with the TUI's content: counts in first-seen
order (edits count the files they touch), `+N −M` beside the summary from
edits that were neither failed nor denied, and `· N denied`; a failed member keeps its `✕`, first error line and a muted `failed`,
and the folded heading never counts failures. A live group reads `Working` with a shimmer, and a group that has just finished
flashes its marker the accent, unless animations are off. Group markers are `⏷` open and `⏵` closed. Group headers, thoughts, tools, child cards and notices
share one left icon column and label edge, without a member tree or extra indentation. Tool and thought icons
are optically sized to match the chevrons (9–14 px SVG canvases; shell 12 px and code 14 px).
Members use verb icons (the status glyph replaces the icon while running, failed, denied or waiting) and read
`Shell  make  exit 2 · 1.2s`: the argument comes from the same field per tool as in the TUI, a failed
call adds its first error line, and read, edit, write, code and ask carry their summary. An open
member's detail stays indented with `raw` on its row: `$ command` rows, then the last 8 output rows
behind `↑ N earlier lines · enter show all` (a press, Enter or `o` restores them), while a diff or the raw view keeps a head and
a tail, 100 lines each or 30 and 20 at high detail. Code instead shows its cell source and marks its output hidden; raw reveals the result. Thoughts show `◇ Thought · preview`, with the body behind a rail, and no time;
the one-line preview strips raw Markdown emphasis. A thought still arriving stays open and keeps its last 10 lines; a thought with no tool beside it is a single row, never a group, and shows the diamond where a group would show its chevron.
Clipping is announced and the control restores the whole output. In the context card, the system prompt and instruction file open as rendered Markdown; Tools, Skills and MCP open a list of entries with their descriptions, and opening an entry shows a tool's schema, a skill's full text or a server's facts. The user message, assistant reply and activity chevrons share a left text edge; child sessions use the same inset. A child session is one row, `Scout <prompt>` with `Background` for background launches, then its model and time, and a failure or a wait below; pressing it opens the child. Named subagents launch in the background by default in new sessions. Their cards update as the child's details arrive and keep spinning after the launch acknowledgement while the child works. A notice is one row, `context · … · show details`, whose text opens in a dialog. A finished background subagent is instead `⣿ Agent · title`, with `failed` or `interrupted` in the error colour; pressing it opens a modal with the agent, title, model, duration and the exact notice text the model received, plus an **Open session** button for the child.

The app sets a 16 px default with 24 px leading; the shared kit's title, body and
code roles use that size, and hierarchy comes from weight and colour rather than
size (some timeline chrome still sets a smaller size explicitly). Google Sans carries
interface text and prose; Monaspace Argon carries inline code, fenced code, paths and tool arguments.
NSH imports the bundled faces so the packaged
app registers them before rendering. Child cards label background calls,
distinguish failed and running status, and allow the full tool result to be
expanded without navigating away from the parent session.

A parent's `fork` call (PLAN.md section 10, F6) is a minor task run like a tool
call, so it is a tool row, not a child card: `Fork ‹title›` in its activity group,
counted as `N forks`; opened, it shows the task (as a command's rows) and then the
report the parent received, and ends with an `open fork ↗` link
(`tool-open-fork-<call id>`) to the fork's session once it is known. As in the TUI.

A fork child (session JSON `fork: {parent_id, inherited}`) reads `Fork` instead of
its inherited agent name on its strip tab. Its timeline folds the first `inherited` messages (copied from the parent)
into one row at the top, `Forked from ‹parent title› · N messages` (the parent's id
while its title is unknown), collapsed by default and opened or closed by its chevron
row like an activity group; open, the copied messages follow as ordinary timeline
rows, indented under the chevron as a group's members are. The `[Nexus fork]` task message after it is an ordinary user message. A phone
keeps the folded row with the same wording.

An external worker child (session JSON `worker`, [docs/external-workers.md](../docs/external-workers.md)) is labelled
with its agent name on the parent's child card, with `PTY · Claude Code`, `ACP · Antigravity` or `CLI · Antigravity` for a legacy history in the metadata below and in its heading. Its timeline
opens with the worker card instead of the starting context: `context incomplete`, then `Needs attention`, then
`Denied through Nexus` for an ACP denial or `Denied by the CLI` for Claude/legacy, `Run`, `Settings` and `Not applied`
rows as the worker reports them (shared `interface/scenarios/zmx-*.json`). The `Needs attention` detail wraps
under its title, so a long error is never clipped to one line. Claude Code's
own subagents show read-only inside the calling tool's card. As in the TUI.
Claude Code PTY workers are retired; their existing histories remain readable, but cannot be continued.
New Antigravity children use Auto by default and decline any remaining permission requests without a card. Use the
Ask permission policy for a new child to review requests.

A parent remains working in the sidebar, tab and composer activity bar while any subagent runs, even after its own turn ends.

Selecting a session loads, after the bounded snapshot view, one bundle
(`GET /api/session/{id}/open`): the session row, the frozen starting context, the
newest 200 messages, exactly the turn summaries covering them and the session's spend
ledger. "Load older" reads the page before the oldest with its turns
(`message?before=&turns=1`). It never reads the event log; with `debug.timing` on, each load logs its time. Footers
(models, duration, tokens and cache share), tool timings, retry notices and error rows,
the dock's activity bar and the Working row's output count read the
summaries; a user turn's footer covers every Core turn that starts in its message
range, so continuations and notice turns join the turn they follow. A row marks
`floor.seq`: turns above it have no details (pruned, or older than turn records),
and a failed open (or over 500 turns in the loaded range) is announced. Unknown
usage reads `tokens unknown` (or `+ unknown` beside a partial total) and is never
counted as zero. Live events of the selected session since the last
`turn.summary` are kept as the running turn's scratch (deltas fold into the
streaming text and are never kept; a `wire_request` keeps only its model). The
scratch fills in the running turn, joining a summary loaded mid-turn by step, and
`turn.summary` replaces that turn's summary and drops the scratch. Diagnostics
that exist only as live events (directory moves, child notices, cancelled waits)
show while the session stays open; their messages carry them after a reload.
Provider retry diagnostics appear as one status row inside the composer, not in the
context timeline. It shows an active retry or an unresolved exhausted retry, and
disappears when the provider responds successfully or a later turn succeeds. The row
opens the available retry history in a detail modal; live events give way to saved
attempt summaries when a turn closes. The inspector and Core retain their diagnostic
records independently.

Session views are cached. The views of the last 8 sessions left behind stay in
`Model.cached` and keep taking their sessions' events, so switching back shows the
timeline at once while its history reloads and merges in (held messages and older
pages stay; a held turn still running gives way to a fetched closed one). A resync
keeps cached views of sessions that still exist and drops their scratch. Context
reads (`GET …/context`) run one at a time per session; requests made meanwhile
coalesce into one more read.

The waiting card (D14) is docked above the composer in the timeline's reading column: a 2 px accent
edge whose border stops before the card's corners curve (purple for a multi-select question), `◆ Allow bash?` (`Nexus asks` for a question; a Core `title` such as the Chrome call's `Use your Chrome` replaces it), `waiting on you · 0:42` counted from
when the client first saw the request, an approval's Core `reason` as the summary line above its arguments (left out of the table), the parameter table (at most six rows; each value wraps
to at most three rows, then ends in `…`), for edit, write and patch the unified diff
capped at 12 rows with `N more rows`, and a key-chip choice list: allow once, allow
for session (`scope: "session"`), deny, and deny with a note. A card with `grantable: false` omits allow for
session; the browser hand-back card names the ends **Hand back** and **Keep control** (and **Keep control with a note**).
On desktop and web a newly shown approval gets keyboard focus, unless a dialog is open: `y`, `a`, `n`, and `d`
choose its actions, and Up/Down and Enter choose a row. The composer's draft is retained and can still be edited.
The note is the composer's text; empty, it says so. Single-choice questions show a bare `•` for the selected option, without square brackets; multi-select questions keep checkboxes. On desktop and web a question takes the composer's slot (plan 47): the card and
the composer's input are one dock under one rail, and the input is the answer's `Add context…` line (`Type your
answer…` for a question without options). Options have the keys first: Up/Down move, a single choice follows the
highlight, and Space or Enter goes on (`space/enter send`, `next` or `review`); a multi-select ticks with Space and
stays, Enter goes on and sends on the last page, and Enter with nothing ticked ticks the highlight and stays. On a
lone question Left/Right also move the options. A multi-select draws checkboxes and `Select all that apply`. A click
or number key chooses a single
option and goes on at once (on a multi-select it ticks). Typing, or Down from the last option, moves into the line,
where Space types normally; Up from its first line or Esc returns to the options, with the text kept. The review
sends with Enter, and Space does nothing there. A question
without options starts in the line. The composer draft is left alone and returns when the question is answered. A
multi-select still has the one `Submit answers` button (`⌘↵`). The phone keeps its compact card and its own field. Alerts (D15): toasts are 360 px, top-right under the header (and the banner),
oldest first, three at most and then `+N more`, with no lifetime hairline. A toast keeps its
full text on the record; clicking it, or pressing Enter on it, or clicking an entry of the
notifications drawer opens it in the modal dialog (`c` copies, Esc closes). The banner is a
one-line strip on the reading column (it stacks when narrow), where only the glyph carries the level's colour, and the jump-to-latest pill (`↓ 3 new · ⌘↓`) sits above the composer, right-aligned
with its card. Settings › Notifications › Notification sounds (on by default) plays a rising
Web Audio cue when a root session and all its subagents have finished, and a higher cue when any session needs
input; `NEXUS_COMPLETION_SOUNDS=off` silences both.

Light-theme cards, muted fills, tool output and table headers use shared neutral gray `#efefef`, not the former yellowish `#efefec`; phone controls and diagram panel fills follow it too.

The chrome follows D02. The 44 px header band and both sidebars sit on `bg-sidebar`
(the chrome surface); a `border.default` hairline runs under the band and between each
sidebar (or its rail) and the page. The centre is `bg-background` (the canvas). The
header is three slots that match the sidebars (the resizable left sidebar, the centre, 300 px when the right
sidebar is open). Below the band the 44 px right rail (Session) opens the panel on demand and pushes the page; the panel starts closed. Controls, cards,
the current-project selection, session rows, search fields, prose tables and modals are all
square, like the TUI's cell grid; only circular status dots, spinners, image remove controls
and meters keep their shape. A box rule runs a hairline along a box's straight
sides; a filled box needs no border. Drag the right edge of the docked left sidebar to resize it between 180 and 480 px (initially 264 px). Drag a divider between groups to resize them (each pane keeps at least 200 × 120 px). The reading column fills the available centre width up to 946 px and is centred beyond that. The new-session starting-context card uses the same reading column, insets and card as the timeline's starting context, so the layout does not move when the session starts; the timeline shows its starting-context sections directly without a summary header.

Running marks, including session tabs and sidebar rows, use a small ring on desktop, web and phone; the TUI uses four-row braille sequences for running marks, with a distinct Shell sequence. Subagents retain the same four-row braille spinner in both clients. Reduced motion holds the running mark still.
In a Git checkout, the draft's medium-weight **Worktree** label aligns with the other context headings above **total**. Its graphical track-and-thumb switch replaces the Unicode circle; the details button still opens the worktree notice. Totals read `total ~13,425 · 1.3%`, without `tok` or `of the window`, in both draft and fixed headers.
Over the docked left sidebar its left slot holds the 32 px toggle and
the Sessions and Files icons (they follow the sidebar's open state; narrow, they
are in the drawer with labels). Every group's tab strip (session, file, diff and terminal tabs) uses one fixed tab box
(208 × 28 px, 176 × 40 narrow), so a root and New session keep the same width
and a long title ellipsises inside its tab.
Hovering a title too wide for its tab scrolls it to its end inside a fixed title
region and resets when the pointer leaves, so the status mark and the separate
`×` slot never move or get overwritten; reduced motion leaves it still, with the
full title in a tooltip and its accessible name. Once the viewed session has used a browser, the header's centre-right
shows a browser chip from `GET /api/session/{id}/browser` (kept live by `browser.session`). A session that has used the
Nexus browser gets `Nexus browser` in the muted colour with **Show browser** — `POST /api/browser/show` with its most
recent Nexus tab from `GET /api/browser/tabs` — and **Hide** while the window is `normal` (`POST /api/browser/hide`).
Show is disabled with a tooltip when the window is `headless` ("The browser runs headless on Core's machine") or
`stopped` ("The Nexus browser is not running"), and Core's 409/503 is shown as a toast. The window state is live from
`browser.window` and refreshed with `GET /api/browser`. A session that used or was granted your Chrome gets `Your Chrome`
in the warning colour with **Bring to front** for its Chrome tab (`POST /api/browser/tabs/{id}/front`) and `Revoke`
Core reconciles stale tabs before Show/Bring to front and publishes `browser.tabs`, so a tab that closed (or was lost
when browser-use restarted) falls back to another live tab for Show and shows a clear "tab … is closed" toast for
Bring to front, never a CDP error or an internal-server-error toast.
(`DELETE /api/session/{id}/browser/chrome`) while the grant is held; a session may show both browser groups. When Core is
on another machine (the native app's Core address or the web page's origin is not loopback) the tooltip says the window
opens there. Below 1100 px the names and actions shorten to `Nexus` / `Chrome`, `Show` / `Front` so the header's other
controls keep their place. The chip is desktop and web only; phone and TUI have none (plan 62, user-approved difference).
For a Nexus tab, **Take control** (`POST /api/browser/tabs/{id}/control {action: "take"}`) first restores and activates
the tab with Show browser; while the user holds it the chip says **You have control** and offers **Hand back**
(`{action: "release"}`). Both are live from `browser.control` (the tab list is reloaded), and Take control is disabled
with the same headless/stopped explanation. The phone only answers the hand-back card. Below the tabs the page keeps exactly one heading row: a root
session leaves it blank (the full title is already its tab), while a viewed
subagent shows its title on the left and right-aligned `agent · model · provider
· effort` metadata, shifted right by a full-height muted-grey back strip at the
centre's far left, beside the sidebar. The strip is four text cells wide, runs
from the heading through the composer, centres its arrow both vertically and
horizontally, and the whole strip is clickable; it and Left outside text fields,
the composer, the editor and overlays return straight to the root. Esc still
returns to the immediate parent, and a root session has no strip.
**New session** appears as a tab only when opened with **+** or another New session action. Its **×** closes the tab
without discarding the draft. An empty workspace can show the composer without a tab.
The viewed tab has the square selection fill with primary text, the others are muted
with a hover fill. Their × shows on hover (and on the viewed tab). Tabs are root
sessions only: opening a subagent keeps its root's tab in view, and there is no
second subagent-tab row; child cards remain the navigation path to a subagent. The run status sits at the
centre's right edge; the bell and right toggle are at the far right. The context timeline
uses the full available centre width with a fixed 12 px compact outer gutter at
every viewport. Every card shares the column's left edge, and assistant prose
plus activity and thought rows start at the cards' 8 px text inset.
The waiting card sits in the timeline's reading column, and the docked composer's content
uses the same 16 px inset, so a draft's first character lines up with the first character of
the user message above it.
Glyphs and status
tones come from `interface/theme.toml` (`glyphs.status`, `glyphs.attention`). The
`border.strong` token is emitted as `border-strong` (`--border-strong`) for the decorative
split rules and tool boxes.

The composer is a dock at the foot of the centre column, edge to edge on the chrome
surface, with a subtly outlined, compact input surface and the controls and location strip in the timeline's reading column.
The agent (in its colour at regular weight), model with its muted provider at the model's size and baseline, and effort are compact selectors;
the input starts on the user band's 16 px text edge, and the mic and send buttons sit
beside it on the input's bottom edge, with the dock padded tighter; an enabled send button uses the neutral foreground surface rather than the accent colour. The selector row
ends with context usage. The location strip is its own row under the controls at every width: the
muted home-shortened path and branch on the left, centered gray indicators for a live
kernel, running background shells and terminal shells when present. The kernel and
background-shell indicators (the agent's running bash jobs) open separate detail lists;
terminal shells (the user's terminals) focus the last terminal tab.
In the Shells modal (the shared list modal, `src/ui/entry-list.tsx`), ↑/↓ select, Enter opens details and `s` (or its `[stop]` / **Stop** action) stops a running one (`DELETE /api/bash/{id}`). A linked
worktree adds a bundled fork icon (muted, primary on hover) with the tooltip `Worktree session`; clicking it
opens the small **Worktree** modal with the copyable worktree path, branch and main-checkout path, and a
`Copied` toast. The context reading (`82k · 41%`) stays on the right. The location strip sits below the controls, followed by the activity line on the dock's bottom edge, matching the TUI. While a turn runs it is a
soft pulse in the agent's colour, a fifth of the width, gliding back and forth. At rest it fills to the
current context occupancy in the agent's colour. Draft context is marked as an estimate.
While a session runs, a Working row right-aligned below the composer, on the path line, shimmers the

**Starting a turn (plan 37):** the same pending row, phases, queueing, refusal strip and Retry as the TUI (`pending-turn` row in the timeline; strip in `session-status.tsx`; state in `store.ts`, `pendingTurns`). Mobile shows the row too. Debug timing: set the `debug.timing` pref to `true` and read the `[nexus timing]` console lines (`timingLog` signal). Tests: `pending-turn.test.tsx`.
word and shows the elapsed time (`Working · 12s`), as in the TUI; with an empty draft the send button
becomes Stop. Typing `/` opens a completion layer floating over the timeline on the composer's top
edge (commands, with their key hints; 8 rows, then it scrolls); `@` at the caret completes project
paths from Core's recursive file search, retaining prefix results while it searches and padding short
lists from the same empty-query pool as the TUI. Tab or Enter accepts a file or directory without
sending; a directory keeps completion open. Enter runs a slash command, and Esc closes. Ctrl+X arms the
manifest's leader aliases for three seconds: then M, N, O/B, G, S, L, T, R, V,
Shift+N or ? runs model, new session, sessions, agent, settings, sidebar, effort,
reconnect, dictation, notifications or shortcuts. Before a session exists, the agent/model/effort lists and slash commands
set draft creation fields. Once the session is created, its explicit model choice is remembered for future
sessions with that agent, across projects. Timeline detail is a saved NSH preference. The agent, model and
effort selectors open an inline list in the composer's completion overlay (the same layer as `/` and `@`):
a chip or palette command opens it on the current draft, where typing filters without changing that draft
(the query shows in the header and Backspace edits it), and `/model <filter>`, `/agent <filter>` and
`/effort <filter>` show the same list filtered by the argument. ↑/↓ move, Tab or Enter chooses, and Esc
closes with the draft untouched; accepting an argument command removes that command text. Filtering is
fuzzy, as in the TUI, and the model list keeps Ctrl+F to toggle a favourite. It shows favorite stars in a
dedicated column to the left of aligned model names, puts each provider and `current` at the row's end,
and shows the selected row's ref, context and efforts as compact secondary text beneath the list.
Pending steer and queued messages sit above the input. Queued rows reveal `pencil`, `arrow-up`,
`arrow-down` and `x` at their right edge on hover or keyboard focus (a tap reveals them on touch, and
narrow windows keep them below the line); the order is edit, move up, move down, remove. Up is disabled on
the first queued row and down on the last, counting only queued rows, and each icon runs the same move as
the keyboard. Steer rows keep their keyboard behaviour and carry no row-action icons or Steer text button.
An input Core reports with an `origin` (a browser extension comment) starts with its `via Browser` label.
Removing asks first; edit restores the message into an empty draft.
The unheld card has no heading. While a turn is busy, the empty composer explains Enter to steer and Tab to queue.
Up from an empty composer selects the last pending row: Up/Down select, Enter edits, Backspace asks to remove,
Shift+↑/↓ moves and `s` steers a queued input. Held rows carry `held`; `n` or the shared **Send next** control
releases the next input. A pending question disables these actions.
The focused `session-controls.test.tsx` browser scenarios cover the queue and desktop session controls;
`phone-session-controls.test.tsx` exercises the cut-down phone routes headlessly, not on a physical device.

The starting-context section lists the prompt, tools, instructions, skills and MCP
servers with estimates and the catalog window share. Its text uses a consistent
16 px size and compact section counts. **Tools** shows only its counts and token estimate.
Open **Tools** in the draft header or type `/tools` for individual switches and schema details in the modal.
The system prompt row omits the agent name, and the instruction file
has no inline preview (its detail remains available by clicking its title). In a draft, skills and
servers switch from the header, and a `Worktree` switch (`context-worktree`, Git checkouts
only) follows `total`. From the first send the header is fixed (plan 48): `context-sections-fixed`
has no `bg-card`, markers are state, header dialogs are read-only, and `/tools`, `/skills` and `/mcp` open live
switches for the session (or the draft). Test: `context-modes.test.tsx`. Skills remain inline at 12 or fewer; above 12 only the clickable
`Skills [N]` heading remains. At any count the heading opens the Skills list. Tools, Skills, MCP and Kernels and shells share one list modal: each entry is a switch (where the list has switches), a fold chevron, its name and facts, and one description line cut off with an ellipsis. ↑/↓ move, Enter or a click opens the entry's details under it (schema, `SKILL.md`, server facts, or a kernel's variables / a shell's full command, session, directory, output and timeout) and closes them again, Space flips the switch, and Esc closes the list.

The `/resources` command ("Kernels, shells and browser tabs") also lists **Browser tabs** the agent opened in the viewed session tree (`GET /api/browser/tabs`, filtered like kernels and shells; the `browser.tabs` event reloads the list). The location strip shows `N tabs` after the shell count (absent at zero) and a click opens the modal filtered to them. Each entry shows its title and URL; Enter or a click expands the URL, session and browser plus a screenshot preview (`GET /api/browser/tabs/{id}/screenshot`, an image under the details), refreshed about every 2 s only while it is expanded and the modal is open. `x` closes the selected tab and `f` brings it to the front; Core refuses the front call while its own browser is hidden and its message ("turn on Show browser window") is shown as is.

Settings > Browser shows **Nexus Chromium** (Not installed / Downloading 45% · 90 of 200 MB / Installed <version> / Broken: <error>) with a Download Nexus Chromium row that asks first (about 200 MB, `POST /api/browser/install`, live progress from the `browser.install` event), the Browser tools status, **Always allow your Chrome** (`browser.always_allow_chrome`), Show browser window (restore the window at launch) and **Clear browser data** (confirms, then `POST /api/browser/clear`; a 409 while a browser call runs is shown). Desktop only: the phone Settings has none of these rows.
The shared list is `src/ui/entry-list.tsx`. For a skill the details are the full description,
complete `SKILL.md` and other file/folder names; an inline skill name opens the list with that
skill open. Entries not available at session start are dimmed and say
“new session”. Before a session exists, NSH loads the project skills and enabled
MCP servers into the draft and sends its `disabled_tools` with session creation.
`/learn` previews a source, installs an unambiguous requested skill directly,
and otherwise offers a keyboard-operable checklist with overwrite counts. The
session `/learn` ran from gets one `context · Nexus notice: skills added` row and
can load the new skills at once; other sessions see them in their next session. MCP
Settings edits the global full-definitions mode and listed-tools limit through
Core config. Turn footers
include catalog-priced cost when prices are available. The right sidebar takes
turns and tool usage from the messages, calls, token totals and catalog-priced
cost from Core's spend ledger (per model, plus live usage it has not counted
yet; it is re-read after each `turn.summary`), and the context bar from the
newest request with known usage. A ledger that began counting well after the
first message is labelled `Totals since …`, and requests that reported no usage
are counted as unknown. It also counts descendant sessions. Right-click, Shift+F10 or a row's ⋯
control opens the manifest-driven session/project row menu at the pointer or beside that control, including confirmed project removal,
and Projects, opened by its command, has a trailing `+ Add project` row; an added project is selected and opens on its new-session screen. A 40 px project rail (NSH only; the TUI keeps its five cells) stays beside the sidebar whether it is open or
closed, except on phones and below 500 px, which keep the project picker in the Sessions tab. A border separates it from the sidebar, and the sidebar's project-session and Files tabs keep their icons. It shows projects in Core's saved order (drag a tile to reorder, or Alt+Up / Alt+Down and the row menu's Move project up/down; Esc or dropping outside the rail cancels; a press without travel still selects), without inactive projects, with stable uppercase initials in creation order (moving a project never changes a label)
(collisions use the next available consonant, then a numeric suffix; the first character stays centred). Projects with running sessions or session activity
within the last hour are lighter gray; passive projects are dimmed further and idle ones are darker. The row menu sets a project's status (current, passive, inactive; the names are the user's, 2026-11-06). An inactive project leaves the rail and is restored by pressing it in the Projects tab. Remove project asks first, only unregisters the project (its sessions are kept and return if the folder is added again; files are never touched) and is refused while a session runs. The selected project, and the selected session row in the sidebar, share one active
treatment: the gray selected fill (`interactive.row_selected`, no left bar)
drawn over the row, so nothing shifts. The selected session's title is `text.highlight`
(white in dark mode) and never bold. Each project has a counter in each corner: attention (violet) and unread
(info) on top, running (success) and idle (primary) below, with any count past
nine shown as `*`. A project with
no counts shows a muted rule below its initials instead. Hover or
focus spells out all four counts with the project name;
clicking restores the project's last selected session in this client, or its newest
unarchived root session, or the new-session view when empty; pressing the project already open toggles its Sessions sidebar. The switcher (`⌘K`) leads each session row with its state glyph (running spinner, attention/error/unread dot or idle dot), then the title, with the age or message match at the right. A `+` under the projects adds one, and `+` and Settings are pinned together at the rail's foot below the projects, each 39 px square inside the rail's 1 px border, with no gap between them or below Settings. The sidebar lists the current project's sessions only, with `New session` and `Search sessions` pinned above the list and `Show archived` pinned at the bottom, even when the list is empty. On phone, New session remains available from the phone session controls and the archive filter stays with the scope chips. Show archived lists archived sessions after the active ones, with a rule between the two.
You can type and send in an archived session: **Resume archived session** warns
that a large uncached context may be slower and cost more, and that code kernels
restart fresh. Cancel keeps the draft; Resume unarchives the whole tree before
sending. Explicit Unarchive shows the same warning without sending a message.
Projects also shows the selected
project's `.mcp.json` and `.agents/mcp.json` servers. Enabled, valid entries start
automatically with a new session, and the panel warns that their commands run then
without asking; reading or refreshing it never starts a server. Each row shows its
current status and the non-secret facts Core reports: transport, command name,
argument count, working directory, environment or HTTP header names, and a
credential-free URL. Disabled and invalid entries say so, with the reason. A name
defined in both files shows the duplicate warning, naming the winning `.mcp.json`
definition.
Modals share three width classes with the TUI: small 500 px, medium 600 px and large
740 px, clamped to the window gutters. Settings has its own wider class (960 px) and a
taller cap (90% of the window, with a scrolling body); every other modal is capped at
70% of window height. They are centred in both directions, and scrollable bodies
reserve space for their title, controls and footer, including in short windows. Titles
have no duplicate Esc chip; dismissal hints live in `ModalFooter`. See
`interface/design-language.md` for the shared rules.
Settings is the same square modal as the TUI's, with a grouped section rail on the left
and the actual selected page on the right. The right pane opens with the section title
and its manifest note, then room before the rows. Each row is a block: its label and
control on one line, the row's manifest note beneath in muted text, generous vertical
padding and a subtle divider. The whole block takes the selection highlight. Press `/`
for search by setting name, description or available value.
Enter jumps to a result without editing; Esc or **Clear** returns to the prior browse position.
Enter or Right on the rail focuses its settings; Left, Esc or Tab returns to the sections; Enter or Space on a row
flips a switch or starts editing an enum in place (←/→ move the draft underline, Enter sets, Esc cancels).
The saved option stays filled while editing. MCP is a page too (`src/ui/mcp-settings.tsx`, the TUI's `app/mcp.rs`):
*Add a remote server* takes an address only, each server opens a detail modal with Sign in (the link Core sends is opened in the browser),
Add a header (`Name: value`, masked), Switch off/on, Restart and Remove (confirmed); it is desktop and web only. Providers and Agents are
rendered in the right pane: each provider row opens a detail modal with one
button per sign-in method (browser or device), a clickable link, a copyable
code, key entry, connect/disconnect and catalog refresh; the default agent and effort,
a warning while `orchestrate`'s delegates have no model (`src/delegates.ts`; the agent picker's hint says the same),
and a line per subagent that opens its model and fallback lists (Esc returns
from that detail); model rows offer an effort picker and stepper writing `agents.efforts`. The picker offers catalog-listed
levels and the effective agent or model default; a model without listed levels has no control unless an override can be cleared.
After the subagents, `Built-in agents` lists every agent Core ships, primary-only ones such as `orchestrate` included:
each row shows `built-in` with a `Customize` button, or `customized` with the copy's `~`-shortened path (or
`customized · built-in updated since your copy`) and a `Reset to built-in` button. A click calls Core's customize or reset
endpoint, shows `Copied to <path>` or `Moved your copy to <backup>` as a toast, and reloads the catalog. Tools keeps one permission choice, labelled with the tools it
governs, and one clickable tool grid (including `firecrawl`, the local Firecrawl; a call shows as `Firecrawl <action> <url>`, as in the TUI). Desktop session rows place the status mark before the title with a gap; idle rows use the same session icon rather than a child arrow. The activity time and subagent count appear on the second line, with an inline subagent icon after the count. Hovering a row shows an archive box at the upper right and an actions menu below it; archived sessions show only the menu. Session rows show the checkout branch (or linked worktree name) under the title in either project or all-projects scope; an unknown main-checkout branch is left blank. Worktree data is loaded for branch/location display (and read again when the
session view's `directory` differs from the one it was read for, as after a move), while directory
and worktree actions remain disabled with a reason. Kernel state is the remaining
session-info item not reported by Core.

**Keyboard flow from an empty composer (PLAN 15.4).** Only while the composer is focused and empty: Left opens the
session sidebar and gives it the keys (the composer is blurred; Up/Down move a session cursor, Enter opens the session); Left again focuses the **project rail** (the Projects sidebar tab is gone): the focused tile gets the accent left bar and its tooltip opens with the full name and the four counts; Up/Down move between projects, Enter opens one and returns to its session list. Esc or Right steps back out. The **projects overview** is reached only by the palette command "Projects overview". With text in the
composer Left moves the cursor as usual. On a viewed subagent's page, Left outside text fields, the composer, the editor and overlays returns to the root; the full-height back strip at the centre's left does the same. The overview (`src/ui/projects-overview.tsx`, rows from `overviewRows`) lists
the projects in their saved order with a `├`/`└` tree of each project's active root sessions and their state (`running`, `needs input`, `failed`, `finished`, `idle`), a per-project
`N archived` toggle (`a` or Enter; collapsed), passive projects dimmed, and inactive projects last under `Inactive`,
restored with `r` (`1`/`2`/`3` set current, passive, inactive). `Shift+Tab` cycles the composer's eligible agents (primary agents, or subagents in a child) and wraps; an existing session uses the same next-call switch and cache warning as the agent picker. New-session draft selections of agent, model and effort update silently, without a toast. The project picker (`project.switch`, `cmd+shift+k`) lists
every project, inactive ones marked, and choosing an inactive one restores it, as in the TUI. Tests: `keyboard-flow.test.tsx`.

The Files tab is the TUI's expanding tree: one Core listing per directory read, folders expand and collapse in place
with the shared fold glyphs and two cells of indent per depth, `.git` is never listed, and a file's Git letter sits at
the row's end. Expanded folders keep their state across tab switches and reset when the project changes; the pane's
header names the project and the checkout branch. Files open as tabs in the focused group (Ctrl/Cmd+click, the row menu or **Open to the side** puts one in the group to the right), with long lines wrapped, using `Editor` and `DiffView` from `nsh/base`; one buffer serves every tab of a file, a dot marks unsaved changes and closing asks Save / Discard / Cancel. Markdown files (`.md`, `.markdown`) open as rendered prose (Mermaid fences drawn as in the timeline), and the header's
Source control shows the numbered source, returning to the preview on a second press. `cmd+f`
opens a find bar (plain text, a case toggle, previous/next and the match count) after returning to the source;
Esc closes the bar; it never closes the file tab. Assistant prose links open HTTP(S) targets in
the browser and workspace file targets in a file tab. Line fragments and `:line` suffixes do
not navigate to that line. On phones, file tabs remain unavailable. Links in Markdown previews,
new-session prose and context details open in the browser. A file row's context menu and the palette offer Open with system app (the OS default application on Core's machine); opening a file Core refuses as non-text (415 `not_text`) closes its tab and does the same. Every Files row menu also has Open location (shows the file or folder in the system file manager on Core's machine, loopback only), and right-clicking the empty area under the rows opens a menu with Open location (the workspace root), New file and New folder (created at the root).

The left Git tab (plan 40) shows the active worktree only (the open session's, else the main checkout): a
`folder · branch` line, then `N files changed · +A −D` and `S staged · U unstaged · T untracked`, then the changes
grouped by top-level folder (`src/  2`, `./` for root files), collapsed by default; A click expands a folder
to its file rows, which keep stage/unstage/discard and open the diff. With nothing changed it reads `No changes`.
There is no branch list (switch from the worktree picker). Line counts come from Core's per-change `added`/`removed`.

Still missing (shown disabled with their reason, never as a control that appears
to work): the file actions and live watcher, the Git workflow, worktree controls,
steering/queueing, handoff and one-turn sessions, inspector wire controls,
additional settings beyond the wired defaults and MCP context options,
sign-in over the API and dictation. Those need Core increments (PLAN.md Steps
11a/12a) or the remaining 12.4 client work.

## Build, run, test

If the repo launcher is installed (`docs/development.md`, “Shortcuts”), run
`nexus web` from anywhere to build, serve and open the app. Otherwise:

```sh
npm ci                 # playwright, for the browser e2e harness
npm run gen            # interface/*.toml -> gen/theme.json, src/gen/*.ts
npm run check          # gen + nsh type check
npm run build          # packaged web app in dist/Nexus

npm run serve          # the web app on 127.0.0.1:4820, proxying /api to Core (127.0.0.1:4747)
NEXUS10_HOME=/tmp/nx npm run serve -- --port 4821   # another home and port
```

The web build, tests and `nexus dev web` use `scripts/nsh-web.mjs` to locate
the WebAssembly-capable `llvm-ar` needed by zstd. It respects explicit archiver
settings, then uses `llvm-ar` on PATH or in the active Rust toolchain. If none is
installed, run `rustup component add llvm-tools`, or set
`AR_wasm32_unknown_unknown` to its absolute path. Apple's system `ar` is unsuitable.

For web development, `nexus dev web` starts the hot-reloading host and API proxy
and opens the app. Ctrl-C stops both web servers, leaving Core running. Without
the launcher, run `node scripts/nsh-web.mjs dev App.tsx --target web --port 8790` and, in a
second terminal, `npm run serve -- --upstream http://127.0.0.1:8790`. Open the
proxy at `http://127.0.0.1:4820` so API requests still get daemon authentication.
The NSH development host reloads source changes; the packaged `npm run serve`
alone serves a static build.

### Phone PWA (experimental)

`nexus pwa` (or, by hand, `NEXUS_PWA=1 npm run build:pwa`) packages the same app into `dist-pwa/Nexus` with the phone
shell forced on the web target, then serves it on `127.0.0.1:4830` through `scripts/serve.mjs --pwa` and configures
Tailscale HTTPS on 8443. Open the printed `https://<node>.ts.net:8443` in iPhone Safari and add it to the Home Screen.
`nexus-nsh/scripts/pwa-assets.mjs` writes the manifest, 192/512/maskable icons and `sw.js` after the package step.

`src/gen/pwa.ts` records the build flag; `src/store.ts` makes `phone` true for the web PWA, `src/pwa.ts` registers the
service worker and handles `?session=` and the service worker's `nexus.open-session` message, and the phone Settings
gets a push control (`Enable notifications`, `Send test notification`, `Turn off notifications`) that only exists in
this build. Local `os-notify` notifications are suppressed in PWA mode so Core's pushes are the only ones.

The service worker is at scope `/` and deliberately leaves `/api/*` and `/inspector` alone (the event stream must not be
cached). Push subscriptions come from Core: `GET /api/push/vapid`, `POST/DELETE /api/push/subscriptions` and
`POST /api/push/test`.

Degrades versus the native iOS app: Web Push works only from the Home Screen and replaces local notifications; a
notification while the app is closed starts it at `/?session=<id>`; Files shares the file's text rather than the file
itself; no native haptics, background execution, app badge beyond the Badging API, or native audio-session handling
for voice. The rest of the phone UI (Sessions, Manager, Settings, approvals, questions, composer, Files browsing) is
the same code as the native phone client. `nexus web` on 4820 and the native app are unchanged. **Trust:** anyone on
the tailnet who reaches the URL gets full Core API access, the same model as the device workflow; `nexus pwa stop`
removes the serve configuration.

Tests are headless interaction tests against a fake network (`App.test.tsx`).
They open the real app in a browser target (the headless engine cannot resolve
the app's relative `/api/...` URLs):

```sh
nsh test --target web                                # uses an installed Chrome/Chromium
nsh test --target web --browser "/path/to/Chromium"  # explicit browser
npm run test:host                                    # host proxy hardening (node --test)
```

`nsh test scroll-anchor-native.test.tsx --target macos` (or `--target gpui` / `web`)
checks the platform List's visible-marker anchoring for row growth and prepends.
The default headless engine does not match these hosts for row growth: after an
initial offset of 150 it reports no offset correction and an 80-pixel marker shift.
These fixture tests do not exercise Core history loading or the packaged app.

The full-app browser coordinate regression uses a fake Core and a separate web
development host (no daemon):

```sh
NEXUS10_HOME=/tmp/nexus-scroll-home node scripts/nsh-web.mjs dev App.tsx --target web --port 18791
node e2e/timeline-anchor.mjs --url http://127.0.0.1:18791
node e2e/timeline-anchor.mjs --url http://127.0.0.1:18791 --more
node e2e/timeline-anchor.mjs --url http://127.0.0.1:18791 --move
```

It measures a message before and after the older page arrives, including when
the reader moves while it is pending. Add `--browser /path/to/Chrome` if needed.

Visual/interaction harness (a real `nexus daemon start` and a scripted Core,
then Playwright at 390x844, 1024x768 and 1440x900 in dark and light). The scripted
seed covers all scenarios: a multi-step turn with thoughts, tools, a patch, a failed
read, a child session and an image; a live `think` turn; approval and question waits;
a failed tool; and five projects for the rail's colliding initials and counters. The
same seeded home can open in the TUI with `NEXUS10_HOME=<home> --dump-frame ...`:

```sh
e2e/run.sh /tmp/nsh-e2e /tmp/nsh-shots                 # up, shots, down
e2e/up.sh /tmp/nsh-e2e                                 # leave the hosts running
node e2e/shots.mjs --out DIR --scripted http://127.0.0.1:4820 \
  --real http://127.0.0.1:4821 --ids /tmp/nsh-e2e/ids.json --only 1440x900-dark
e2e/down.sh /tmp/nsh-e2e
```

## Layout

| Path | Role |
| --- | --- |
| `App.tsx` | Composition and startup (prefs, sync, keyboard bindings). |
| `src/core/transport.ts` | HTTP (`Idempotency-Key`, `If-Match`), errors, keyed transport retries, SSE reader. On the web `apiBase()` is `document.baseURI`'s origin (the app realm has no real `location`), so every request and the host/start fetches are absolute; natively it is set from the Core address. |
| `src/core/api.ts` | Wire types (including the `/turn` page: `TurnSummary`, `RequestSummary`, `AttemptSummary`, `ToolSummary`, `UsageLedger`) and `/api/info` compatibility (accepts `"1.0"` or `{major, minor}`; the client is written against 1.2). |
| `src/core/reduce.ts` | Pure client model: snapshot, events, dedup by durable id, history merge (messages and summaries), running-turn scratch and `turn.summary`, cached views of recent sessions. |
| `src/core/turns.ts` | Pure turn views: requests and usage per turn (summaries plus the running scratch), the newest known usage, ledger totals, tool timings, the floor position. |
| `src/core/sync.ts` | Connection supervisor: handshake, snapshot, SSE resume, backoff, restart detection, history and `/turn` loading, ledger refresh, and each connection's `server.connected` stream id. A stream that ends without an error reopens quietly (the view stays live); the selected history is reloaded only for a genuinely new stream, a restart or a resync. Completion notifications check the session tree only on events that can change its busy state. |
| `src/core/view.ts` | Client view reporting: the current project, session and panel ids (`files` or `file`; NSH has no Git diff panel), keyed by the event stream that issued them, re-sent after every reconnect and retried on a capped backoff. |
| `src/store.ts` | Reactive view state: connection, model revision, drafts, overlays, alerts, prefs, the Files tree's directory listings and expanded set, and the view sent to Core. |
| `src/file-tree.ts` | Pure flattening of the Files tree (depth-first through expanded folders, `.git` skipped), shared with tests. |
| `src/strip-layout.ts` | Legacy pure subagent-strip layout helper; no longer rendered (child navigation uses cards and the heading rail). |
| `src/scroll-follow.ts` | Pure timeline follow decision (and the first-send pin's spacer and release): an upward scroll leaves follow, returning near the end resumes it. |
| `src/commands.ts` | The command registry from the manifest: availability terms, handlers, direct keys, the three-second Ctrl+X leader and Esc chain. |
| `src/ui/timeline.tsx` | Timeline blocks: context, user cards (turn headers), text, code fences, thoughts, groups and members, children, diagnostics (live, or from summaries), the floor row, footers, and the sticky user bar. |
| `src/ui/diff.tsx` | Diffs of edit, write and patch details: split at window width 1100 px and up, unified below, built from the tool detail lines (so the detail cap still applies). The empty side of an add or remove is a flat fill: NSH views cannot draw the hatch. |
| `src/ui/connect.tsx` | The native Connect screen: the Core address, saved in NSH Storage (and reopened from the header's Core button). A phone shows `ui/mobile/connect.tsx` instead. |
| `src/ui/mobile/` | The phone client's UI: `shell.tsx` (root tabs, conversation header with Back to Sessions, the back edge swipe), `sessions.tsx` (sections, rows), `sheets.tsx`/`sheet.tsx` (row menu, project switcher), `approval.tsx`, `settings.tsx` (connection card, grouped list), `connect.tsx` (pairing), `state.ts`. Pure rules (sections, transport, pairing links, health, tab visibility and the bottom inset) are in `src/mobile.ts`. |
| `src/ui/splash.tsx` | The launch splash: logo, five milestone stages, 30-segment bar and the fade into the first live frame. |
| `src/layout.ts`, `src/layout-state.ts` | The layout tree (pure: splits, groups, tabs, ratios, minimum 200 × 120 px, focus by geometry, join, move, restore, serialisation) and its live state: signals, persistence in `Storage` per project and worktree (`nexus.layout.<project>.<worktree>`), reconciliation with sessions, files and terminals, every action. Tests: `layout.test.ts`, `layout-ui.test.tsx`. |
| `src/ui/groups.tsx` | The tab area: group boxes with strips and bodies, the terminal layer, dividers, the group menu, drag and drop zones. |
| `src/ui/*` | Header, sidebars, the right panel and its icon rail, the docked composer (completion, Working row, location strip, activity bar) and waiting card, settings, overlays, alerts. |
| `src/gen/*` | Generated from `interface/`; never edit. |

## System tray

On desktop (macOS, Windows, Linux) NSH shows a tray icon through `nsh/desktop`'s `Tray` (`installTray` in `App.tsx`,
content in `src/tray-logic.ts`). Its menu lists each non-inactive project as a submenu of its root sessions with their
status; choosing one focuses the window and opens it. The icon gains a dot while any session waits on an approval or
question, and the tooltip says so. Web, mobile and the TUI ignore it (a client-specific difference, see the porting ledger).
No global shortcut is registered.

## Standalone recorder

The recorder (plan 54) is a desktop and web feature, separate from dictation and
the Manager. Its `Record` entry sits in the header right of Notifications and
Manager, against the right toggle; the phone shell has no header or recorder modal, and the recorder
commands are desktop-only. Opening the modal never opens the microphone: an
explicit `Start recording` creates the Core recording and then starts capture.
The web client uses `getUserMedia` (AudioWorklet, with a ScriptProcessor
fallback); the native desktop app uses the `RecorderMic` module, which reports
itself unavailable on iOS and the other mobile targets. Capture is mono 16 kHz
PCM16 in roughly one-second chunks.

The modal shows the microphone and the Core destination, separate Capture, Audio
and Transcript rows, a level meter, the transcript with a provisional tail, and
`Jump to live` when the reader has scrolled away. Esc or Minimize keeps capture;
Stop releases the microphone first and finishes the audio independently of
transcription. `Copy transcript`, `Retry transcription`, `Recover unsaved
audio`, Recent recordings and confirmed deletion are the actions; there is no
Save As or browser download. Unacknowledged chunks are spooled in IndexedDB for
up to 30 seconds, or in memory with an explicit warning when durable storage is
unavailable. A lost stream or lease interrupts capture, never restarts the
microphone, and recovery uploads only already-spooled audio up to the sealed
final sample count; gaps stay visible rather than being filled with silence.

Recordings stay in the configured Core's Nexus home (`recordings/<id>/`),
including when Core is remote; the destination row names a non-loopback Core
host. They remain until explicitly deleted, including abandoned empty
recordings. Quitting the native desktop app while this client owns a capture
asks `Stop and exit` / `Keep recording`; closing or reloading a browser tab uses
the browser's generic close confirmation instead, the approved client-specific
difference recorded in the porting ledger.

Core's current create contract requires a client-generated
`X-Recorder-Recovery` capability and supports resume-by-idempotency-key; the NSH
controller is still being adapted to it, so end-to-end recording against this
Core is not yet verified. The recorder has deterministic controller, spool,
view-model and UI tests, but no real microphone, real STT model, ten-minute or
hour-long run, recovery drill or latency measurement has been performed.

## Platform notes

- **Web.** Served same-origin by `scripts/serve.mjs`; the host proxies `/api`
  with the token from `daemon.json` and can start Core. Callers cannot read
  `daemon.json` or spawn a daemon from the browser, so the host owns both.
  It accepts only origin-form request targets, forwards path and query to the
  daemon's own origin, and answers malformed input (an `Origin: null`, a bad
  percent escape) with 4xx instead of failing.
- **macOS and iOS.** The same app, run by NSH's AppKit and UIKit hosts:
  `npm run macos` (or `npm run macos:open` for hot reload) and `npm run ios`
  (iOS simulator), `npm run ios:catalyst` (an iPhone-sized Mac window) or
  `npm run ios:device` (a device build; add `--sign "Apple Development: …" --profile App.mobileprovision` for a signed `.ipa`).
  `nsh package App.tsx --target macos` writes a `.app`; `--target ios-simulator`
  a simulator `.app`, and `--target ios` an `.ipa`.
  App Transport Security blocks plain HTTP to a network address by default, so
  `scripts/native-info.mjs` adds `NSAllowsArbitraryLoads` (which covers LAN,
  `.local` and Tailscale IP addresses) and, on iOS,
  `NSLocalNetworkUsageDescription`, then ad-hoc signs the app again; the
  scripts above run it for you. A device `.ipa` is signed before it can be
  patched: package without `--sign`, run the script on the `.app`, then sign with
  your identity and profile. `NSAllowsArbitraryLoads` permits plain HTTP to any
  address, which is right for a self-installed client but needs justification for
  App Store review; prefer an `https://` Core address (for example through
  `tailscale serve`) for distributed builds. A simulator runtime is installed with
  `xcodebuild -downloadPlatform iOS`; the Catalyst host (`npm run ios:catalyst`)
  shows the iPhone layout without one.
- **Connecting natively.** A native build has no host process. On macOS it reads
  `~/.nexus/daemon.json` (the same 0600 file the TUI uses) and connects to the
  local Core automatically (using its token if present); `~/.nexus10` is read until the home is
  migrated. There is no Connect screen or Core button: without a local Core the
  app starts offline and reconnects when `127.0.0.1:4747` (or the address in
  `daemon.json`) appears. iOS opens the Connect screen and enters the Mac's LAN
  address; start Core there with `nexus serve` or `nexus daemon start`.
  Core defaults to `0.0.0.0` and serves `/api/*` without a token. **Anyone who
  can reach it can use the API: use only a trusted LAN or Tailscale/private
  network, or restrict access with a firewall.** Set `NEXUS_HOST=127.0.0.1`
  for local-only, token-protected access. `apiBase()`/`setApiBase()` in
  `src/core/transport.ts` are the single place the origin changes; `localCore()`
  there reads the daemon file, and `apiUrl()` prefixes URLs the platform loads
  itself (artifact images).
- **Native services.** `native/` registers `Microphone`, `RecorderMic` and `Mermaid` in
  `nexus/native`. `Mermaid.render(source, width)` compiles through the shared
  `nexus-mermaid` crate on every target. `Mermaid.renderText` returns the shared
  pie/Gantt/timeline rows, and `Mermaid.renderPng(source, width, maxHeight, pixelRatio, theme)`
  rasterizes with bundled fonts
  (Monaspace Argon with monochrome Noto Emoji fallback) on every target, including web,
  because NSH's own SVG backend deliberately
  draws no text. The timeline's `MermaidFence` draws the text rows or the PNG,
  falls back to the source, and copies the exact source from
  `◇ mermaid · copy source`; `src/mermaid.ts` caches by
  `(source, width, appearance, pixel ratio)`, passes the screen's
  `pixelRatio()` so retina displays get a native-resolution PNG, and looks the native module up with `nativeModule("nexus/native")` when it is
  first needed, so importing the timeline for a pure helper does not load
  `nexus/native` outside the app bundle. `App.tsx` therefore has a bare `import "nexus/native"`: `nsh package` links a native UI set into the web runtime only when the bundle imports it, and without that import the packaged web build (`npm run build`, `npm run serve`) fails with `unknown native module nexus/native`, so every Mermaid block falls back to source (the dev host links everything and hid this). `e2e/shots.mjs` fails if the Mermaid shot has no diagram. `src/dictation.ts` does the same for
  `Microphone` and treats a missing module as a client without capture. `RecorderMic` is the recorder's continuous 16 kHz mono PCM16 capture module; it reports unavailable on iOS and other mobile targets, and only its macOS path has been exercised here. The Apple native bridge records 16 kHz mono WAV for dictation and Manager pipeline voice on macOS and iOS; packaged apps need `NSMicrophoneUsageDescription` (set by `scripts/native-info.mjs`). Device permission, recording and playback on macOS remain unverified. `src/mermaid-logic.ts` holds the
  closed-fence scan and tone classes.
- **Type size.** Shared interface text defaults to 14 px on web and macOS and 16 px on iOS. Explicitly sized text may differ, but all timeline text (rows, tool labels, code, badges and prose) is 16 px.
- **Safe areas and touch.** The header pads by `safeArea().top`, the composer dock and
  the sidebar footer by `safeArea().bottom`, so the status bar and home indicator
  never cover chrome. Phone and tablet idioms (`platform.idiom`, as `touch`) keep hover-only
  actions visible (the user card's Copy/Fold, tab close, session row menu) and
  use finger-sized targets; session rows are at least 72 px and icon buttons 44 px below
  820 px. `nsh.json` grants every network host, since the address is the user's,
  and reads `~/.nexus` / `~/.nexus10` for the local daemon file.

## Install on an iPhone

A physical iPhone needs a signed development build; a simulator does not (use
`npm run ios`). The order matters: `nsh package` signs the app, and the
local-network keys must be in `Info.plist` *before* that, so package without
`--sign`, patch, then sign.

1. **Make Core reachable.** On the Mac:

   ```sh
   nexus daemon stop
   nexus daemon start                  # defaults to 0.0.0.0, without a token
   curl http://<mac-ip>:4747/api/info      # JSON, no token
   ```

   `<mac-ip>` is the LAN address (`ipconfig getifaddr en0`) or the Tailscale
   address (`100.x.y.z`). Remove any existing loopback `NEXUS_HOST` override,
   or explicitly set `NEXUS_HOST=0.0.0.0`. This exposes Core without
   authentication; use only a trusted network or firewall. Check the same URL from the iPhone's Safari first;
   if it does not load, the problem is the network, not the app.

2. **Find the signing assets.** `security find-identity -v -p codesigning` lists
   the identity. The development provisioning profile must include the iPhone's
   UDID and the app's bundle id. Xcode keeps its profiles here; the loop prints
   each profile's App ID:

   ```sh
   for p in ~/Library/Developer/Xcode/UserData/Provisioning\ Profiles/*.mobileprovision; do
     security cms -D -i "$p" > /tmp/profile.plist
     printf '%s | %s | %s\n' "$(plutil -extract Name raw /tmp/profile.plist)" \
       "$(plutil -extract Entitlements.application-identifier raw /tmp/profile.plist)" "$p"
   done
   ```

   Pick the one whose App ID is `TEAMID.dev.nexus10.nsh` (or a wildcard). If
   none matches, create one, or build with `--id` set to the App ID an existing
   profile covers.

3. **Package and patch.** From `nexus-nsh/`:

   ```sh
   npm run gen
   nsh package App.tsx --target ios --out .nsh/out-ios [--id com.example.app]
   node scripts/native-info.mjs .nsh/out-ios/Nexus.app
   ```

   `--id` overrides `nsh.json`'s `dev.nexus10.nsh` when the profile covers a
   different App ID. The app is unsigned here and must not be installed yet.

4. **Sign it.** Substitute the profile, identity and team from step 2:

   ```sh
   PROFILE="$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles/<UUID>.mobileprovision"
   security cms -D -i "$PROFILE" > /tmp/profile.plist
   plutil -extract Entitlements xml1 -o /tmp/entitlements.plist /tmp/profile.plist
   cp "$PROFILE" .nsh/out-ios/Nexus.app/embedded.mobileprovision
   codesign --force --deep --sign "Apple Development: Name (TEAMID)" \
     --entitlements /tmp/entitlements.plist --timestamp=none .nsh/out-ios/Nexus.app
   ```

   `codesign -dv --verbose=2 .nsh/out-ios/Nexus.app` should show that identity,
   not `adhoc`.

5. **Install and launch.**

   ```sh
   xcrun devicectl list devices
   xcrun devicectl device install app --device <UDID> .nsh/out-ios/Nexus.app
   xcrun devicectl device process launch --device <UDID> dev.nexus10.nsh
   ```

   Xcode's **Window → Devices and Simulators → +** installs the same `.app`.

6. **Trust it once on the phone.** **Settings → Privacy & Security → Developer
   Mode → on** (restart), and **Settings → General → VPN & Device Management →
   your Apple Development identity → Trust**. The app must be unlocked to launch
   from `devicectl`.

7. **Connect.** Enter `http://<mac-ip>:4747` (not `localhost`; that is the phone)
   on the Connect screen and tap **Connect**. Allow **Local Network** when iOS
   asks. The address is stored; the **Core connection** card in Settings reopens the screen.

   If it says Core is not reachable: check the Safari test from step 1, the
   Local Network switch for Nexus, and that Core is still bound to `0.0.0.0`
   (the default unless `NEXUS_HOST` or `--host` overrides it). A
   development profile expires; re-sign and reinstall when it does. The Connect
   screen now probes the address before saving it and prints the failure, so
   tap **Core**, re-enter the address and read the message. An App Transport
   Security message means the build was patched after signing (redo steps 3–4
   in order); a plain timeout means the phone cannot route to the Mac.

### Remote iPhone updates over Tailscale (pending verification)

Using Core over Tailscale and installing the app are separate operations. Merely
connecting both devices to Tailscale does not make the phone available to Xcode:
Bonjour/mDNS discovery does not cross the tailnet.

The third-party [Xcode Tailscale Bridge](https://github.com/petejkim/xcode-tailscale-bridge)
relays Apple's device connection, but needs a one-time **local-network capture**
in addition to pairing. It relies on undocumented Apple behavior; remote Nexus
installation through it is **not yet verified**.

Resume checklist:

1. Put the iPhone and build Mac on the **same Wi-Fi/local network**. Keep the
   phone unlocked and awake.
2. In Xcode's **Window → Devices and Simulators** (Device Hub on newer Xcode),
   pair/trust the phone if needed and enable **Connect via network**, if offered.
3. Build the bridge using its upstream instructions. Choose **Capture Devices on
   This Network…**, or run its executable with `--capture`. Confirm `--diagnose`
   lists a captured device, not just a paired device. Capture again after re-pairing.
4. Leave the bridge running. Move the phone to a different Wi-Fi and keep
   Tailscale connected on both devices. Cellular operation remains unverified.
5. Check `xcrun devicectl list devices`. Only once the phone becomes available,
   repeat the package → patch → sign → install steps above using its device ID.
   Verify the updated app launches and still reaches Core over Tailscale.

Investigation on 2026-11-09: the phone was online in Tailscale, paired to the Mac,
and had Developer Mode enabled, but `devicectl` reported it unavailable. The
bridge built successfully in a temporary directory. Diagnostics found no captured
devices, and `--capture` returned `No _remotepairing._tcp adverts seen`. No app
was installed or updated. The next action is step 1, not another remote capture
attempt. The temporary checkout may not survive; rebuild it if missing.

The inspected build had a seven-day Personal Team provisioning profile expiring
**2026-11-14**; re-check the actual profile before the next install. Do not assume
an HTTPS `itms-services` link can install a free Personal Team build. Paid-account
ad-hoc distribution or TestFlight are alternative workflows to investigate, not
configured Nexus features. Do not uninstall the existing app to fix discovery:
that removes its saved data and does not supply the missing capture record.

## Images and context notes

Paste images or text into the composer using the platform paste shortcut. **Ctrl+V** is also bound on Apple
platforms (where browsers paste with Cmd+V), matching the TUI: it reads the clipboard once, image first, else text
(long text collapses into the paste preview), else the toast "The clipboard is empty"; Ctrl+V elsewhere is already
the platform key. The draft inserts a marker such as `[Image A]` at the caret and
shows a square thumbnail for each image above its input, with the muted filename
above the thumbnail and an individual Remove image button. Backspace immediately
after a marker deletes the entire marker and its attachment in one press. Image-only messages
are supported; after sending, the same square thumbnail sits above the user
message text, and failed sends keep the draft. Clicking a composer thumbnail opens
the drawing modal: drag to draw, `1`-`4` or the swatches pick a colour, `u` undoes,
`x` clears, `enter` or Done merges the marks into the image through `nexus-annotate`,
and `esc` cancels. Only the marked-up image is sent. Clicking a thumbnail in a sent
message opens a read-only full-size preview (`esc` closes it); the sticky user header
never shows an image. PNG, JPEG, GIF and WebP are supported, with up to eight
images and 8 MiB combined. Bytes are stored by Core, so reload and continuation
keep the same image context.

A large text paste (at least 500 characters, regardless of line count) collapses into one
`[Pasted ~N tokens]` marker at the caret; shorter multiline pastes stay inline. The
composer shows no preview for it; pasting the same content again reveals it in place of its marker.
Immediately reversing an edit to the marker restores the text it stands for.
Sending sends the marker and the full text separately: Core
stores the text as a collapsed part, so the model reads it while the user
message shows a clickable chip above its text, with no inline preview in the
message. Clicking the chip opens the full pasted text in a modal. A failed send keeps the collapsed
draft.

A background shell completion (`→ Background Shell Done: …`) is a plain context
notice, without a user-message card or a new turn number. It shows the shell icon
instead of a fold chevron and only the label `Background Shell Done`. Clicking opens the full notice, including the command and output; neither appears in the collapsed row.

The top header omits the busy indicator; activity stays with the conversation.

The system prompt opens in its detail view without an inline preview.

Settings reads and edits shared defaults, timeline detail, reduced-motion choice and disabled tools through Core's
`/api/config`, using the current file revision for each write. Configuration
errors are shown in Settings, and `config.changed` refreshes the view after an
external edit. Typing in the Settings search filters the section rail and the
rows; clearing it restores the selected section. The session context meter uses
Core's budget; `~` marks an
estimate.

## K5-K11 client parts (2026-10-29)

- **Search (K5).** Desktop search, `/search` and `/search <text>` open the session switcher with focus in
  its field (prefilled by the argument); phone search and `/search` filter the sessions list inline with
  the field focused. Both ask `GET /api/search` after 150 ms (two characters or more) and show matching
  user-message snippets alongside title matches. The phone list retains its query when reopened.
- **Archive (29).** `/archive` posts the same archive command as the row menu. Any `session.archived`
  event — this client, another client, the Manager or Core auto-archive — closes the archived session's
  tab and any archived descendant tabs, focusing the neighbour as Close tab does; on a phone the Sessions
  tab replaces an open archived conversation.
- **Older messages (K6).** A session opens with its newest 200 messages (`message?limit=200`);
  when more exist the timeline starts with `Older messages are not loaded` and a Load older
  messages button (`turn.load_older`, also in the palette) that reads the page before the oldest
  loaded message. A running session loads every older page by itself (so the row does not show
  there); pages already read stay cached across a resync. A failed page toasts and is not retried
  automatically; the button retries.
- **Approvals (K7).** See the waiting card above.
- **Cache warning (K9).** Choosing a model or agent for an existing session asks
  `…/switch-cost` first; when `cache_lost` it confirms with the reasons and the cached token count.
  A failed check never blocks the switch.
- **Editor (K10).** A project file opens directly as editable source, including Markdown;
  Preview switches Markdown to prose without dropping the draft. Save (`cmd+s`) is
  `PUT …/file` with the `revision` it was read at; a stale write (`stale_file`) keeps
  the draft and marks the file `changed on disk · reload`. Reload asks first when dirty;
  `files.changed` reloads a clean editor and warns a dirty one. Find supports match-case,
  previous/next matches and replace/replace-all; closing Find returns focus to the editor.
  The editor owns clipboard and undo/redo shortcuts. Esc closes Find first, then closes
  the file with confirmation before dropping unsaved changes. Syntax highlighting and
  a draft-versus-disk diff are available.
- **Provider usage (K11).** `/usage` (palette: Show provider usage) shows every connected provider from
  `GET /api/usage`, in a table of used gauge, percent left, reserve (for periods of at least seven days)
  and expiry. Window detail, every Codex note, Claude's `Weekly (Breakdown)` row (and any `other` window without usage) and xAI per-product credit notes are hidden, as are xAI prepaid credits
  and Copilot chat, completions and AI-credit details. Core stores the latest snapshot and
  refreshes it every 10 minutes by default; Settings → Context changes the interval, and `r` refreshes it on demand.
  Scroll the table for further providers; Esc closes the modal without waiting.
  A provider with `reset_credits.available > 0` gets a `Limit resets   N available · expires 3d 4h` row (soonest expiry,
  `+N` for further distinct ones); that row and the provider name link (`↗`) to its `dashboard_url`, where the credit is
  redeemed (nothing is clickable when the URL is empty). The project rail has a **Provider usage** button (a gauge icon; `◔` in the TUI) directly above
  Add project: hovering it previews one line per provider (`Claude  5h 100% · wk 77% +22%`, the weekly reserve coloured, `· N resets`, errors dimmed) from
  the cached snapshot (read on hover until one is held, a failed read retries on the next hover, and it never touches an open modal); clicking opens the modal. The TUI does the same.
- **Tool images (K8).** A tool row whose result has `media` stays folded and notes the image count; opening it shows the images
  (`/api/artifact/{id}`, same origin) under the output.

## Onboarding

While Core's `ui.onboarded` is false, desktop and web NSH open a full-window tour once the splash is gone (`src/onboarding.ts`, `src/ui/onboarding.tsx`, mounted in `App.tsx`; the phone never shows it). It matches the TUI step for step: welcome, connect a provider (the same connection modal as Settings), choose models for agents (a picker of connected providers' models writes `agents.models`; the default agent button cycles `defaults.agent`), start web search, then lessons. On the search step (`search-service.ts`) NSH asks for SearXNG's state and starts it in the background unless it already runs or cannot start, then polls until it runs; the step shows the state, address, runtime, detail and last error, and its Retry button starts it again. Next never waits for the container. Selecting a model with listed effort levels opens its per-agent effort picker; `e` or the effort button reopens it. Enter, ←/→, ↑↓, `s` and the buttons work; Finish and Skip write `ui.onboarded`. `/onboarding`, the palette and Settings > About replay it. Settings → Tools shows the same search status and follows a background start. Wording is `[onboarding]` in `interface/manifest.toml`. Test: `onboarding.test.tsx`, including the shared `interface/scenarios/web-search.json`.

## The Manager

The header's **Manager** label toggles a borderless, fully opaque notification dropdown: caption, recent model-context lines,
current tool/status, the Manager's card, **Tell the Manager…** input and **Open Manager session**. While it or a
call is open, a one-row field of braille cells replaces the label: three slow sine waves travel across ten cells,
lighting only a few dots. Waves travel only while the voice is connected (disconnected: a frozen quiet wave; muted microphone: a frozen flat line; no animation frames). Idle, thinking, listening and speaking change the speed and brightness; idle and thinking are gray, listening is
drawn in `manager.listening` and speaking in `manager.speaking`, and their height follows the measured voice level.
Reduced motion freezes the field (still in the speaker colour) and ASCII terminals get one state glyph. Click the field to toggle the dropdown; an open
dropdown dims everything outside it except the indicator. With the live voice connected, hovering the field shows **Stop** and clicking it stops the
voice (`/api/manager/live/stop`) while the control call, backend session and typed field stay.
The dropdown has two voice buttons: **Connect** / **Disconnect** (connected by default: opening Manager or Connect starts Live immediately; Disconnect stops only audio) and **Mute** / **Unmute** (live voice only; keeps the connection, sends no microphone audio, wave gray and still, caption "Muted"; Disconnect clears it). The input has a solid inset surface; debug navigation does not start audio. Enter sends text; with the voice disconnected, the first typed request starts a control
call with audio disabled. Esc/outside click closes the dropdown while audio continues. Automatic cards do not steal
keyboard focus. With the dropdown closed, session keys work normally. The explicit stop shortcut or `/manager stop`
ends the control call. The debug button reuses the current persistent Manager session and follows episode rollover;
it shows canonical context inside Nexus with its composer disabled. The palette's Manager context view and the raw
inspector remain available. See [Manager](../docs/manager.md).

Live uses its own audio connection and does not require Dictation setup. The header indicator appears immediately with
**Connecting…** in the dropdown. Playback uses an adaptive jitter buffer (120 ms, growing by 60 ms per mid-speech underrun up to 300 ms for that call) and the speaking state holds through
350 ms pauses. Both clients draw the same braille field; real audio quality and talk-over interruption still need listening checks.

Working labels use the shared travelling shimmer: one pass every 1.5 seconds,
with a brighter highlight over secondary text. Reduced motion keeps the label static.

For modal geometry checks against a disposable visual host, run
`node e2e/modal-layout.mjs --url http://127.0.0.1:4820 --out /tmp/modal-shots`
(optionally `--browser /path/to/chrome`). It checks centred placement, width classes,
the height cap, visible footers and Esc at normal and short window sizes.

Settings rows are separated by a subtle divider and each keeps its note beneath the
label. Selected sections and setting rows use a neutral gray highlight
(`interactive.row_selected`) across the entire row block, including its value and note;
no left bar marks the focused pane. Choice and switch rows are the same segmented
controls as the TUI; each option is a press target. Left returns focus to the section
heading without changing the setting. (The TUI, which is keyboard-first, binds ←/→ to the
focused segment instead; its Tab returns to the rail.)

Theme offers System, Light and Dark. System follows the device appearance,
including changes while NSH is running.

Live microphone packets continue during silent output, with browser echo cancellation enabled. The shared silent-output regression scenario covers both clients.

Running responses use request-local streaming checkpoints: after subscribing,
the client reads `/turn`, seeds the running partial, and merges newer deltas by
request id and sequence. A completed part replaces its folded text; a saved
assistant message clears scratch. Token deltas have no durable cursor. Finished
session compaction leaves messages, starting context and turn summaries intact.


The Files command palette offers New file, New folder, Rename file or folder,
and Delete file or folder. Paths are relative to the displayed workspace root.
Delete is permanent and asks for confirmation; a folder's descendant count is
shown when Core can count it within its safety budget.

Desktop Files and editor views renew a 60-second workspace watcher lease while
visible and release it on close. Disk changes refresh the file tree; clean text
follows its disk revision, while unsaved edits remain intact with a changed-on-disk
notice. Native watcher failure shows **Polling every 3 seconds**. These global
resource events never enter a session's model context.
