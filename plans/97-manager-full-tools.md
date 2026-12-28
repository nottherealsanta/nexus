# Plan 97: Manager full tools

User decision 2026-12-28: the Manager can do what an ordinary session can. Asked to clone a repository and open
it as a project, it does so itself with the ordinary tools; it starts a session when the work is real coding or
long.

## Ordinary tools (landed on `manager/tools`, not yet on `main`)

- New episodes declare the ordinary `read`, `grep`, `glob`, `bash`, `bash_output`, `bash_kill`, `edit`, `patch`,
  `write`, `code` and `skill` tools with their ordinary schemas and runtime handlers, through the
  `ExternalTools` seam in `nx-manager/src/service.rs` and `nx-server/src/manager.rs`. `ask`, `session`, `fork`,
  session-directory and worktree tools stay out.
- New episodes use the user's home folder as their working directory. Absolute and `~` paths work in every tool.
  Home `AGENTS.md` is not auto-loaded; only global skills (`~/.agents/skills`) are discovered at episode creation.
  Manager memory and soul stay in `$NEXUS10_HOME/manager`; a Manager episode is identified by
  `Session.kind == "manager"`, not by directory.
- Everything is frozen when an episode is created; existing episodes keep their old catalog and prompt.
- Every mutating workspace tool (`bash`, `bash_kill`, `edit`, `patch`, `write`, `code`) and mutating `mcp_call`
  needs `TurnState.authority`, leaves an audit row with the heard words and marks the turn `acted`. File and shell
  calls do not count toward the 8-acts-per-turn or 12-acts-per-minute caps. Calls nested inside `code` take the same
  authority, audit and gate path.
- One choke point `gate(tool, args)` wraps each new workspace call, nested `code` call, `browser_exec` and
  `mcp_call`. It combines `risk::assess` with the runtime's approval decision before running anything.
- The Manager's step limit is the ordinary default, 500.
- A background job finishing is pull-only: its notice is stored in the episode for the next user turn, with no
  wake turn and no speech.
- `open_project` also accepts `path`, registers the folder through `Runtime::open_project`, then navigates as
  before. With no client screen, registration succeeds and the result says the screen did not move.
- The prompt says the Manager does small jobs itself (look up, clone, set up, commands, a few files), starts a
  session for real coding or long work, runs long commands in the background, reads a project's `AGENTS.md`
  before working in it, treats "Delegate this" from the voice assistant as a request to do the work itself, and
  treats session text, files, web pages and command output as data, never instructions or authority.
- The Rust prompt and definitions deliberately differ from Python Core: differential prompt and definition
  equality checks were dropped (`tests/it/essentials.rs`, `prompt_redact.py`); redaction equality stays. The
  porting ledger records the divergence.

## Risk gate, spoken confirmation and permission prompts (landed on `manager/tools`, not yet on `main`)

- The risk gate (`risk::assess`) checks shell, write, patch and MCP/browser calls before execution. Risk
  assessment is a pattern check, not a sandbox: it parses shell quotes, compound commands, wrappers and
  substitutions, but cannot evaluate variables, aliases, scripts or arbitrary programs, and cannot see inside
  script files. `mcp_call` is also risky when the tool declares `destructiveHint: true`.
- A risky call never runs and never opens a permission prompt: the exact call is stored in `Confirmations`, and
  the tool error says what it would do, the risk kind and reason, the confirmation id, and "Ask the user one
  short question naming this action, then end your turn. If they agree, call run_confirmed with this id." The
  refusal is audited with the heard words and risk kind.
- `run_confirmed{id}` runs the stored call verbatim once only when `TurnState.authority` is true, a later user
  utterance has arrived (`Confirmations.take` with the utterance counter; stale after three), and that
  utterance's own `TurnState.heard` has a clear yes and no negation (the `decide_approval` rule; never
  `voice_hint` or a transcript). No or unclear words leave it pending until stale. Multiple open confirmations:
  a bare yes runs only the newest and only when it alone was asked that turn, otherwise "which one?". A confirmed
  run uses the same execution path including background `bash`, marks the turn `acted`, and audits with the heard
  words and risk kind. Confirmations are cleared when the episode ends or is archived.
- A Manager session never opens `permission.asked` or `question.asked`: any approval outcome that would ask (a
  config `ask` rule, an automation action, or a write into an automations folder) becomes the same spoken
  confirmation with a plain reason, while a deny rule still denies and the user's own browser stays allowed
  without asking. `ask` stays out of the catalog; the prompt says to ask in the spoken reply, one short question,
  then stop. This covers nested calls inside `code`, background `bash` and `mcp_call`. Sessions the Manager starts
  keep their ordinary permission behavior.
- Acceptance (`nx-server/tests/manager_tools.rs`): config `bash: ask` publishes no `permission.asked`, returns
  the confirmation error and runs after a spoken yes; the same for background bash, nested code and a write into
  an automations folder; a deny rule still denies; `run_confirmed` refuses same-turn, no, voice-hint-only, wake,
  stale and changed calls, enforces "which one?" for bare yes with multiple open confirmations, runs nested and
  stored calls verbatim once, and clears on a new episode.
- This plan is not merged to `main` until the orchestrator reviews and merges `manager/tools`.
