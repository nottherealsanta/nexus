# 12 — A new-session tab stays open until the user closes it (Rune + TUI)

**Wave B** (after 00; nexus-rune branch rebases onto 11 before merging). Parallel with 02, 03, 05.

## User report (2026-12-20)

> When a new tab is opened by the user, it should never be closed even if nothing is in the composer. It should act
> like another tab; the user closes it when they want. I opened a new tab, changed the model to start talking, a
> notification came, I moved to the previous tab, and my new tab closed. That's not okay.

## Current behaviour (read 2026-12-20)

- Rune: `nexus-rune/src/new_draft.rs`. The new-session view only becomes a tab **once the composer holds text or an
  image**: `sync()` (l.33–51) sets `held = !s.draft.text.is_empty() || !s.images.is_empty()` and only then
  `s.draft_tabs.insert(scope)` + `s.layout.add_draft(true)`. With an empty composer there is no `Tab::NewSession`, so
  switching to another tab (e.g. from a notification) leaves nothing to come back to; choices made in the view (model,
  effort, agent) are not kept with it. The draft tab is "in memory only; the saved layout leaves it out"
  (`layout.rs:156–161` `without_draft`). Entry points: `app.rs:815, 1384, 1421, 1433, 1666`; `layout.rs:710–714`
  (activating the tab), `:777` (`close_tab` → `new_draft::closing`); `schedule.rs:357`; composer `on_change`
  `ui.rs:3451`. Tests in `new_draft.rs` (`typing_in_the_new_session_view_creates_one_draft_tab`, …) and
  `layout.rs:1015` (`new_session_survives_snapshot_prune_and_tab_reconciliation`).
- TUI: `nexus-tui/src/app.rs:8572–8595` `show_new_session` — opens/focuses a blank `Tab::session("")` only if it is
  already in the layout or a draft has text (`has_draft`); otherwise it just shows the view without a tab
  (`draft_seen`, `app/tabs.rs:97, 226–231`). Same gap.

## Design (decided)

- Opening a new session (button, shortcut, `session.new` command, project with no sessions) **creates the
  `New session` tab immediately**, focused, whether or not anything is typed.
- The tab stays until the user closes it (close button, close-tab shortcut/command) or sends the first message
  (then it becomes the session's tab, as today). Switching tabs, groups or projects, opening a notification, or the
  composer becoming empty never closes it.
- The tab keeps everything set in it: composer text, images/pastes, **model, effort, agent/mode and worktree
  choices** — whatever the new-session view lets you pick — and restores them when you return.
- It is saved with the layout like any tab, so it also survives an app restart (drop the `without_draft` exclusion;
  persist its draft text and picks with the layout store; images may stay in memory only — say so in the tab if
  they are lost).
- One `New session` tab per project, as today: invoking New session again focuses the existing one. (Several
  new-session tabs at once is a separate change — not in scope; note it if the code makes it trivial.)
- Closing an empty `New session` tab asks nothing; closing one with text keeps today's behaviour (text kept for next
  time, `closing()`), unchanged.
- Phone: unchanged (no tabs on the phone; `sync` returns early there).

## Also: the New session tab sits at the right end of the strip (bug, user report 2026-12-20)

Opening a project with no sessions shows the "New session" tab at the far right of the tab strip, next to `+` and
`⋯`, instead of first on the left. Cause (read 2026-12-20): `tab_strip` (`nexus-rune/src/ui.rs:1357–`) draws a
placeholder `row().key("new-tab")…text("New session")` (l.1456–1459) when the group has no tabs (or nothing is
selected and no tab is active), **after** the tabs viewport, and that viewport `.grow(1.0)` (l.1453–1455) pushes the
placeholder to the right edge. With this step's design (a real `Tab::NewSession` created immediately) the placeholder
is no longer needed: remove it so the New session tab is an ordinary first tab, left-aligned. If any path still
needs a placeholder, place it inside the list at the start. Check the TUI shows its blank tab at the left as well.
Done when: a screenshot of an empty project (no sessions) shows the New session tab first on the left in both
clients, with a test.

## Also: the Show archived button belongs at the top of the session list (user report 2026-12-20)

In a project with no sessions, the session list shows "No sessions yet" and the **Show archived** toggle (archive
box icon) below it, floating in the list. It should be at the top. Cause (read 2026-12-20): in Rune's session list
(`nexus-rune/src/ui.rs:744–782`) the toggle normally sits at the right of the first date header ("Today" …, l.773);
when the list is empty there is no header, so it falls back to a row `"archived-only"` added **after** the empty
message (l.781–782). Fix: when there is no date header, put the toggle in a top row at the same place the first
header would have it (right-aligned, first row of the list, above "No sessions yet" / "No archived sessions"), so it
never moves between the empty and non-empty states. Same in the TUI if it has the same fallback.
Done when: screenshots of an empty project and of the archived-only view show the toggle at the top right in both
clients, matching its position in a non-empty list; test updated.

## Do

1. Rune: make `enter`/start-new create the tab (`add_draft(true)`) instead of waiting for `held`; keep the tab and
   the scope's draft (text + picks) across `leave`/`leaving`/`restore`; store the picks with the draft; include the
   tab in the saved layout. Update tests and add: open New session → change model → switch to another tab via a
   notification → the New session tab is still there with the model kept.
2. TUI: same behaviour in `show_new_session` / groups, same test.
3. Update `docs/` page for tabs/new session (find it via `docs/README.md`).

## Done when

- The user's scenario passes in both clients (test + a short screenshot sequence: new tab open, model changed, other
  tab focused with the New session tab still in the strip, back to it with the model kept).
- Restart keeps the tab (test with a scratch `NEXUS10_HOME`).
- `cargo test` both clients green; merged, pins bumped in one Prime commit.

## Result (2026-12-20)

- **Done.** nexus-rune `ca98cc2`, nexus-tui `6b33688`: New session creates its tab immediately, keeps its text,
  pastes/images, model, effort, agent/mode and worktree picks across tabs, groups, projects and notifications, is
  saved with the layout and restored on restart (images memory-only, with a notice when lost). Closing an empty tab
  asks nothing; closing one with text keeps the text and resets picks. One per project. Phone unchanged. The tab is
  first on the left in an empty project strip; Show archived is at the top right of the session list in empty,
  archived-only and non-empty views. `docs/layout.md` and `docs/porting-ledger.md` updated.
- Tests: nexus-rune `cargo test --lib` 632 passed; nexus-tui `cargo test` green (lib 654, `layout_tabs` 39,
  `behaviour` 143, `shell` 237).
- Screenshots: `/private/tmp/p24-12-shots/out/` — empty, empty-archived, archived-only, non-empty and new-session
  scenario sequences in both clients, plus a Rune restart with a scratch `NEXUS10_HOME`. Scripted Core's empty
  `/api/model` catalog meant screenshots showed text/agent/effort picks kept; model persistence is covered by
  tests.
