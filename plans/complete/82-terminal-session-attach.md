# 82 — Attach a terminal to a session

State: **Planning, open questions** (user, 2026-12-12). Follows the removal of the project-wide `N terminal shell`
chip from the session location line (TUI and Rune, 2026-12-12): the chip sat beside session-scoped counts and implied
the session could see the terminal, which it cannot ([terminals.md](../../docs/terminals.md#agent-control-boundary)).

## Goal

A terminal tab stays a user-only, project-scoped resource by default; launching one never makes it part of a session.
The user can explicitly **attach** a terminal to a session, which gives that session's agent a view of it, the way a
browser tab belongs to a session. Only then does the terminal appear among that session's resources.

## Constraints (already in force)

- Terminal bytes are untrusted and are not model context (`docs/terminals.md:130`). Anything the agent receives from
  a terminal must be a visible timeline item with provenance and clipping (one-timeline rule, AGENTS.md); no hidden
  injection.
- Agents never type into a terminal; `bash`/`bash_output`/`bash_kill` stay the only execution path. Any write access
  needs a separate reviewed grant contract (scope, expiry, revocation, takeover, credentials) — **out of scope here**.
- Tool definitions are declared up front; attaching must not add or change tools mid-session (prefix rule). Check
  eligibility at execution time instead.
- Attaching is a control-plane state change (session ↔ resource), not a task tool.
- Existing **Attach selected output → Add to draft** stays as the manual one-shot path.

## Proposed design

1. **Attachment state in Core.** `terminal.attached_sessions` (or a session → terminal link), set and cleared by the
   user only: `POST /api/terminal/{id}/session-attach {session_id}` / `DELETE …`. Persisted; cleared when the terminal
   closes or the session is deleted. Events `terminal.session_attached` / `terminal.session_detached`.
2. **Visible timeline marker.** Attaching/detaching adds a timeline item in the session ("Terminal *name* attached —
   read-only"), and the model receives the same text, so the agent knows the resource exists.
3. **Read access for the agent.** A tool declared up front (e.g. `terminal_read(terminal_id, lines?, since?)`) that
   returns the current screen and/or recent scrollback from Core's `pyte` checkpoint, clipped with announced counts.
   At execution it fails cleanly unless that terminal is attached to the calling session. Results are ordinary tool
   results, so they are in the timeline.
4. **Clients (TUI and Rune together).** Terminal tab menu / toolbar: *Attach to session…* (pick a session; default the
   focused one) and *Detach*. The tab shows an attached marker with the session name. The session's location line
   shows `N terminal` only for terminals attached to it, opening the resources modal's new Terminals section.
   Manifest rows in `interface/manifest.toml`.
5. **Docs.** `terminals.md` (agent boundary section), `tools.md`, `api.md`, porting ledger row.

## Open questions for the user

- **Q1 Read model.** Agent pulls on demand (tool call, step 3) only, or also a live feed (e.g. new output since the
  last turn appended to the next user/tool message)? Pull-only is simpler and keeps context cost explicit.
- **Q2 One session or many?** Can a terminal be attached to several sessions at once, and do sub agents of the
  attached session inherit access?
- **Q3 Agent-initiated attach.** Should the agent be able to *request* attachment (user approves), or is it user-only?
- **Q4 Scrollback depth.** Screen only, or retained scrollback too, and with what clip limit?
- **Q5 Write access later?** Confirm it stays out of scope (separate grant-contract plan if ever wanted).

## Steps

1. [ ] Answer Q1–Q5.
2. [ ] Core attachment state, endpoints, events, persistence and cleanup (step 1) with tests.
3. [ ] Timeline marker and `terminal_read` tool with eligibility check and clipping (steps 2–3); prefix test proving
   the tool list does not change on attach/detach.
4. [ ] TUI and Rune attach/detach UI, tab marker, session-scoped chip and resources section; screenshots of both.
5. [ ] Docs and ledger.
