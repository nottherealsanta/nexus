# Nexus design

How Nexus looks and why, for anyone adding a screen or a control. It covers the desktop app and the phone (Rune) and the
terminal (TUI). Approved by the user on 2027-01-02.

- **Colours and shapes are data.** They live in [`interface/theme.toml`](interface/theme.toml); the tables here explain
  them. If a value here and there differ, `theme.toml` is right and this page needs fixing.
- **More detail:** the phone in [`nexus-rune/docs/phone-design.md`](nexus-rune/docs/phone-design.md), the terminal in
  [`interface/design-language.md`](interface/design-language.md).
- Change a rule here in the same change as the code that changes it.

## Principles

1. **Quiet until it matters.** The page is black and grey. Colour appears only when something needs you, is working, is
   new or failed.
2. **Say a thing once, and only if it is unusual.** The main branch, an idle state, a provider shown by its logo and a
   zero count are left out.
3. **What needs you comes first**, in every list, with the same amber diamond everywhere.
4. **Icon and number before words** for facts that repeat: `2/12` with the subagent icon, not "2 subagents running". The
   words are in the hover text and the accessibility label.
5. **Corners are subtle.** Nothing is a pill, and nothing is sharp.
6. **Choices of the same kind are the same size.** Only the fill says which one is the main one.
7. **A background means "on".** An icon button at rest has none.
8. **A state is never only a colour.** It also has a mark, a weight or a word.
9. **The timeline is the agent's context.** Show what the model has, in order, and nothing else.

## Colours

Use the token, never the hex value. Check changes with `python3 check_theme.py` in `interface/`.

### Surfaces and lines

| Token | Dark | Light | Used for |
|---|---|---|---|
| `surface.canvas` | `#0B0B0B` | `#FCFCFC` | The page: conversation, Board |
| `surface.sidebar` | `#141414` | `#f6f6f6` | Top bar, rail, sidebars |
| `surface.panel` | `#1e1e1e` | `#efefef` | Cards, message box |
| `surface.raised` | `#242424` | `#ffffff` | Menus, dialogs, toasts |
| `surface.composer_unfocused` | `#181818` | `#f6f6f6` | Message box without focus |
| `border.default` | `#2a2a2a` | `#dcdcdc` | Thin lines and card edges |
| `border.strong` | `#4a4a50` | `#bdbdbd` | Outlined buttons, option rows |
| `interactive.hover` | `#181818` | `#efefef` | Pointer over a row or button |
| `interactive.active` | `#242424` | `#ffffff` | Keyboard focus on a rail tile |
| `interactive.sidebar_selected` | `#222222` | `#e6e6e6` | Selected session and project |
| `interactive.row_selected` | `#363636` | `#dadada` | Selected row in a menu or picker |
| `interactive.scrollbar` | `#3c3c3c` | `#c4c4c4` | Scroll bars |

Greys are neutral in both themes: no yellow or blue tint.

### Text

| Token | Dark | Light | Used for |
|---|---|---|---|
| `text.highlight` | `#ffffff` | `#111111` | Selected title, peak of the Working shimmer |
| `text.primary` | `#ffffff` | `#0D0D0D` | Titles, messages |
| `text.secondary` | `#a4a9ae` | `#4f555b` | Labels, resting icons, done tickets |
| `text.muted` | `#868c93` | `#5c636a` | Times, ids, branches, group heads |
| `text.faint` | `#6f757c` | `#7f868d` | Unit letters only |

### Meaning

| Token | Dark | Light | Means |
|---|---|---|---|
| `interactive.accent`, `border.focus` | `#e8a46e` | `#a84e16` | Links, keyboard focus |
| `status.warning` | `#e0af68` | `#8a5d00` | Needs you (the diamond), warnings |
| `status.info` | `#7aa7f0` | `#2a5fc4` | Information |
| `status.success` | `#8fc46a` | `#2f7a1f` | Success, added lines |
| `status.error` | `#f27d8f` | `#c0283f` | Failed, removed lines |
| `interactive.multi` | `#a78bfa` | `#6743ae` | Questions with several answers |

In the terminal the diamond uses `interactive.accent`.

### Controls

| Token | Dark | Light | Used for |
|---|---|---|---|
| `controls.contrast` | `#f4f4f4` | `#262626` | The one main button of a card: almost white, never pure white |
| `controls.on_contrast` | `#0B0B0B` | `#FCFCFC` | Text on it |
| `controls.live` | `#3c3c3c` | `#e6e6e6` | Send with text, Stop, and Mic while recording |

### Agents

An agent's name and its working dots use its colour; whole rows never do. Build is blue, Orchestrate amber, Quick green,
Scout teal and Fork sky. Custom agents get violet, rose or gold from their name.

| | amber | blue | violet | green | teal | rose | sky | gold |
|---|---|---|---|---|---|---|---|---|
| Dark | `#d18a38` | `#5c9cf5` | `#a78bfa` | `#86b97a` | `#55b9a5` | `#dc8295` | `#69b7d5` | `#c9a94a` |
| Light | `#905200` | `#2459ac` | `#6743ae` | `#396a30` | `#126d5d` | `#9a405a` | `#23687f` | `#735d0c` |

The unread dot is agent blue.

### Phone, dark

The phone's page is pure black and the steps above it are smaller. Its light theme is the desktop's.

| Canvas | Bars | Panel | Raised (sheets, cards) | Selected | Line | Strong line |
|---|---|---|---|---|---|---|
| `#000000` | `#0c0c0c` | `#121212` | `#161616` | `#1c1c1c` | `#232323` | `#414146` |

## Shapes, sizes and type

| Corner | px | For |
|---|---|---|
| small | 4 | Session rows, project tiles, small icon buttons, command blocks |
| button | 5 | Buttons, fields, chips, Mic and Send |
| card | 6 | Cards and panels |
| message | 8 | The message box |
| sheet | 10 | The top corners of a phone sheet |

Only dots, the Manager's dot field and meters are round. The terminal has no corners.

- **Spacing:** 4, 8, 12, 16 and 24.
- **Heights:** the top bar is 46, a message-box button 32, a card's button 34. On the phone every target is at least 44.
- **Interface and prose:** Allo, in 400, 500 and 700. Bold is for titles and unread rows.
- **Code, commands, paths and figures:** OpenMono.
- **Case:** sentence case everywhere. No capitals for group heads.

## Marks

One mark per row, in this order; the first that applies wins. An idle session has none.

| Mark | Means | Colour |
|---|---|---|
| ◆ diamond | Needs you: an approval, a question, a ticket decision | amber |
| moving dots | Working | the agent's |
| red dot | Failed | `status.error` |
| blue dot, bold title | Finished and not read yet | agent blue |

A project tile on the rail has counts instead of a mark, one in each corner: needs you (amber) and unread (blue) above, running
(green) and idle (grey) below. Nothing for zero, `*` for more than nine.

## Desktop

### Top bar and rail

- One bar, 46 high, with the session tabs in it. A split window gives each pane its own strip of tabs.
- The sidebar button is at the far top left, right after the window buttons. Sessions, Files and Git sit at the
  sidebar's right edge; only the selected one has a fill.
- **◆ 1 needs you** appears on the right only for sessions you are *not* looking at. Pressing it goes to the next one.
- A project on the rail is the first letter of its name (`locus` L). Where several start with the same letter, each gets a second
  one that tells it apart (`myfinances` MF, `myhome` MH). They are full strength while a session runs there and grey otherwise; no colours. The rail is
  48 wide, a tile 42 × 46; 6 cells in the terminal. General is the diamond, first, without a hover card.
- The rail's foot holds the Board, voice, usage, add project and settings icons, all quiet.
- The Manager's dot field stays in the bar.

### Session list

- Search, with quiet grey icons beside it: the archive box, which shows archived sessions, and a plus for a new session, or in
  General for a conversation with an agent. No heading above it.
- **Groups:** Needs you, Working (both with a count), then Today, Yesterday and Earlier. Empty groups are left out and
  archived sessions come last. The state groups keep the list's own order, newest message first.
- **Line 1:** mark, title on one line, and the time the list is ordered by: your last message, not the last update.
- **Every row has the same height**, room for two lines. Without a second line the title is centred; the terminal leaves the
  line blank.
- **Line 2, only when there is something to say:** where the work is, its ticket, and the counts (browser tabs, subagents) at the far right.
  - A branch is `⌥ name`; a linked worktree has the worktree icon and its name. Nothing for `main` or `master`.
  - A ticket is the board icon with its number and title; only the number beside a branch. Not in the terminal, which has no tickets.
  - Subagents are working of all, with the icon before the number: `2/12`. White while any works, grey otherwise.
- Never say what the agent is doing right now ("reading 6 files") in a row. It changes too fast to help.
- The Subagents section for the open session stays below the list. A subagent's own subagents hang under it by thin tree lines
  (`border.strong`), at every level, here and in the list behind the subagent count.

### Cards that ask

- Approval: diamond, **Allow this command?**, "Waiting 2m" at the right; the command in a block; "Runs in ~/code/nexus on
  main" at the left; **Deny**, **For this session**, **Allow once** at the right.
- All answers are one size, outlined. Only the main one is filled, with `controls.contrast`.
- This is the one place that names `main`, because it says where a command will run.

### Message box and the line under it

- Agent, model and effort at the left. Model names are proper names from the catalogue ("Opus 5.6", not
  `claude-opus-5-6`). The logo stands for the provider; hover says its name, and a second account's name is kept.
- Mic and Send are the same 32 px square with an 18 px icon. They have no background at rest, and `controls.live` when
  pressing them would do something.
- The line below: path at the left, then the branch if it is not main; kernels, shells, browser tabs and subagents in
  the centre as icon and number, without boxes; "Working 7m 12s" at the right.

### Conversation

Your message is a flat band with a 2 px rule at its left. The agent's reply is plain text on the page.

While a tool group runs it shows its last five members, and a thought still arriving its last five lines, under a quiet
`… N earlier`. Pressing the header shows all of them (`⏷`); pressing it again returns to the last five (`⏵`).
A finished group folds to its counts unless it was expanded.

## Board

Work that outlives a session ([plan 102](plans/102-tickets.md)). On the desktop it is a tab, pinned first in every project.

- **Three columns:** To do | In progress | Done, of equal width and at least 262. In progress has what needs you on top,
  longest waiting first, then what is being worked on, then what is paused, without headings between them.
- **Column:** a tray a step off the page (`surface.sidebar` dark, `surface.panel` light), corner 10, with a mark, its name and its
  count. It is as high as its cards and scrolls on its own; an empty one is a single quiet line.
- **One card for every state**, so that the board reads evenly: 148 high, corner 8, the same fill and brightness whether to do,
  in progress or done. Title of up to two lines, then what matters now: the question, where it stands (Now), or what it is for.
  The foot has the state's mark and words with their time ("Decision · 40m", "Working · 2m", "Done · 2h"), then what runs (subagents, shells, browser
  tabs), the id and the ticks `✓ 1/3`. Only the mark is coloured: the amber diamond, and the dots while an agent works.
- **Done is the last day.** Older and put away tickets are under "Archived 47", a closed row below Done that opens in place.
- **Changing a ticket:** drag its card, or use its `⋯` or right-click menu. A line shows the place in To do; another column lights up
  as a whole. Every move can be undone from a message at the bottom; only Delete asks first.
- **Ticket**, a modal over the board, 960 × 760 at most, corner 10, a step under its cards. Its bar has the id, the previous and next ticket and the menu; its
  state under the title opens the same menu. At the left is what goes on: the question, Now, Goal, What happened. At the right,
  290 wide, its background: Done when, which can be ticked, Details, Decisions. In a window under 760 the background follows below.
  There is one text box: in the question's card while it waits for you, otherwise fixed at the bottom beside Comment and the next
  step (Start, Continue, Open session). Options are bordered rows with their number key, and "Recommended" in grey.
  Where the next step starts a session, its agent, model and effort stand before the button, drawn as in the composer.
- **New ticket**: type straight onto the panel, without boxes or labels. The project is in the header; Create and Create
  and start are the same size, with Mic before them. Speech appears in the goal as it is spoken. Agent, model and effort are
  one line under the goal.

## Phone

- **Tabs:** Sessions, Board, Manager and Settings, each an icon with its word. A diamond marks a tab where something
  waits, except the one you are on.
- **Sessions** follows the desktop's groups and rows, with the mark at the right and one more group after Working: New since
  you looked. A session that needs you is the only
  one with a card, and can be answered there.
- **New session, New ticket, pickers and menus** are sheets from the bottom: drag down or tap above to close.
- **Conversation:** tool calls that finished are one sentence; the running one is a line of its own. Files are in the
  `⋯` menu.
- **Board** is one list of the same cards: In progress, To do, Done. A card is moved from its `⋯` menu. A ticket is a page with its answer fixed at the bottom.
- **Manager:** a small dot field, 72 × 18, in the title bar, still unless it is listening or speaking. On the desktop it
  stays as it was.

## Terminal

The same groups, rows, order, words and counts, in cells. Differences that come from the terminal:

- No corners, and glyphs instead of icons: `⌥` branch, `⑂` worktree, `↳` subagents, `$` shells, `◫` browser tabs, `λ`
  kernels.
- The approval's answers are a list with their keys, Allow once first, because it is driven from the keyboard.
- The provider keeps its name in the message box, because there is no logo.
- No Board, by the [client rule](plans/complete/25-release/README.md#client-rule-user-2026-12-22): new capabilities land in Rune.

## Motion

Motion shows work or follows a finger; it is never decoration. Working dots and the shimmer stop with reduced motion, and
sheets fade instead of sliding. Durations are in `[motion]` in `theme.toml`.

## Writing

- Short and plain: "Allow this command?", "Show all 27", "1 needs you".
- **Needs you** is the phrase for anything waiting on the user. Not "attention", "blocked" or "waiting on you".
- Times are short (`2m`, `3h`, `1d`); a duration that is running has seconds (`7m 12s`).
- Buttons say what happens: "Send answer", "Send back", "Create and start".

## Do and don't

| Do | Don't |
|---|---|
| Leave out the main branch and idle states | Fill a row because there is room |
| Put a thin line or space between things | Put a box in a box |
| Fill one main button per card | Make the main button bigger, or pure white |
| Show a fill when a button can do something | Give resting icons a background |
| Put the count after its icon | Spell it out in a chip |
| Reuse a mark above | Invent a badge or a colour |
| Give a hidden word a hover text and a label | Drop it without one |

## Adding something

1. Look for the same kind of thing here first, and reuse its parts.
2. A new colour or corner goes into `interface/theme.toml` for both themes, then into the tables above.
3. Check dark, light, a narrow window, and the phone at 320 px wide.
4. A change to something the terminal also has lands in both clients (`AGENTS.md`).

| What | Where |
|---|---|
| Colours, corners, motion | `interface/theme.toml` |
| Spacing and sizes | `nexus-rune/src/metrics.rs` |
| Phone type, buttons and edges | `nexus-rune/src/phone_style.rs` |
| Icons | `nexus-rune/icons/` and `nexus-rune/src/icons.rs` |
| Session rows, approval card, message box | `nexus-rune/src/ui.rs` |
| Board | `nexus-rune/src/board.rs`, `board_panel.rs`, `ticket_new.rs`, `phone_board.rs` |
| Terminal | `nexus-tui/src/render.rs` |
