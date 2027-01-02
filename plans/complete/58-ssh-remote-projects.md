# 58. Projects on another machine over SSH

User request (2026-11-30, revised 2026-12-11): Nexus can connect to another machine over SSH and work on a project
there. The project appears in the project rail like any other, marked with a remote (cable) icon. **Planning only:
every question in §10 is answered; nothing is built until the user approves starting milestone A.**

## 1. Decisions

User, 2026-12-11 (these replace the 2026-11-30 decisions where they differ):

- **A full Nexus runs on the remote machine** and owns the remote project: its sessions, timeline, store, tools,
  terminal, Git and worktrees, file explorer, watcher, AGENTS.md, agent and skill discovery, MCP and automations. The
  remote Core is ordinary Nexus, run headless.
- **Sessions live on the remote.** The remote Core stores them in its own home; the local Core does not mirror them.
- **Credentials are passed to the remote** so the remote Core calls providers itself, like any other Nexus. The local
  Core stays the one place where the user signs in (§5).
- **Setup is automatic.** Choosing *Remote* when adding a project is the consent: Nexus probes the host, installs or
  upgrades Nexus there, starts it, connects and registers the project, showing each step. There is no separate
  install prompt.
- **The rail's `+` asks Local or Remote first** (§8), then continues with the matching flow.
- **One project, one look.** A remote project is a normal project on the local Core's rail and in every list, with a
  cable icon and a connection state.
- **Change as little as possible** (user, 2026-12-11, second round). Both sides stay ordinary Nexus; the new work is
  connecting them. Remote home: the remote's normal Nexus home (`~/.nexus`). **If Nexus is already installed and
  running there, Nexus just connects to it**; install or upgrade only when it is missing or incompatible.
- **Short-lived credentials** are fine: OAuth access-token leases, copied API keys (§5).
- **Connect on demand.** An idle remote project does nothing in the background. Clicking it shows a *Connect to
  `<host>`* prompt; Connect opens the link. Once open, a dropped link retries while a client has the project open.
- **Anyone with a shell on the remote as that user may reach the remote Core** (same as a local Core).
- **Disconnected composer:** the draft is kept. Sending queues the message and delivers it when the remote is
  connected again, if the existing queue can hold it without much change; otherwise sending is disabled with the
  reason and the draft stays.

Kept from 2026-11-30:

- **The local Core owns the SSH connection** and the credential leases, **and proxies the remote Core** to every
  client (TUI, Rune desktop/web, phone) (§6, §10 Q1).
- **System `ssh`.** `~/.ssh/config`, ssh-agent, host aliases, keys and ProxyJump work as they already do. Nexus
  stores only the host alias, the remote path and the connection state.
- **v1 scope:** agent tools, file explorer and editor, Git panel and worktrees, the integrated terminal, and remote
  projects on the phone like any other project. **Not in v1:** external workers (Claude Code, Antigravity).
- **Disconnects:** a running remote turn keeps running on the remote. Clients show the project as *disconnected* and
  catch up on reconnect.
- **The Manager** sees and acts on remote sessions as on local ones.

Considered and rejected (2026-12-11): a local Core with a small remote execution helper, the way Zed and Cursor
Self-Hosted Machines work (sessions and tokens local, only files and processes remote). Core has no workspace I/O
layer: task tools, `files.py`, `worktrees.py`/`git_ops.py`, `file_watch.py`, `terminals.py`, context discovery, MCP,
hooks and automations each use `Path` and subprocesses directly (scout inventory, 2026-12-11). Running a full remote
Core reuses all of it unchanged. SSHFS was rejected because processes would still run locally.

## 2. What others do (research, 2026-12-11)

| Product | Remote side | Credentials | Disconnect |
| --- | --- | --- | --- |
| Claude Desktop SSH sessions | Helper server plus the full Claude Code engine, deployed to `~/.claude/remote/` | Desktop passes its inference credential to the host; a passed credential is not refreshed while disconnected | Engine keeps running; the app reattaches and catches up from a 16 MiB buffer, then from the transcript on the host |
| Codex app (Connections → SSH) | Full Codex app server on the host | User signs in on the host | Runs on the host |
| T3 Code | Downloads its runtime to `~/.t3/runtime`, starts or reuses a server, manages port forwarding | On the host | Host must stay up |
| opencode | Client attaches to another opencode server | Sign-ins stored on that server | — |
| VS Code Remote-SSH, JetBrains Gateway | Full backend, auto-installed, version-matched to the client | — | Backend survives |
| Zed | Headless `remote_server`, version-matched, uploaded or downloaded; ControlMaster; proxy mode reattaches to a running daemon | LLM calls stay local | Reattach |

Sources: zed.dev/docs/remote-development, claude.com/docs/third-party/claude-desktop/ssh-remote-sessions,
codex-docs.com/en/docs/remote-connections, code.visualstudio.com/docs/remote/ssh, `references/t3code/docs/user/remote-access.md`,
`references/opencode/packages/app/src/providers/connect/remote.tsx`.

Patterns taken: system `ssh` with one ControlMaster, version-matched install, a remote server that outlives the SSH
session and is adopted on reconnect, the route kept separate from the remote's identity, and catch-up after a drop.

## 3. What exists today

- A project is a local directory: `Project.path: str` (`nexus-core/nexus/store.py:665–676`); `Store.project_for_path`
  resolves it and requires `is_dir()` (`store.py:1141–1164`); `Runtime.open_project` (`runtime.py:530–549`);
  `POST /api/project` (`server.py:1906`).
- Add project: Rune `project.add` → `add_project` / `add_project_path` (`nexus-rune/src/commands.rs:598–615`, rail
  footer `ui.rs:491`); TUI `ApiCall::AddProject` (`nexus-tui/src/actions.rs:414, 1854`, `app.rs:11196–11207, 14549`).
- Clients connect to one Core by URL and optional token. Events are SSE (`GET /api/event`) with `<generation>:<id>`
  cursors; `/api/info` reports `api_version {major, minor}`. Ids are `prefix_<hex ms><8 hex>`.
- Credentials: `CredentialStore` in `~/.nexus/auth.json` (`docs/auth.md`). OAuth providers refresh and **rotate**
  refresh tokens (`llmhub/auth/codex.py:103–108`, `grok.py:85–95`, `claude_direct.py:112–121, 210–212`).
- Install: `install.sh` installs Core as a uv tool (`nexus10`) plus clients, firecrawl-local and the browser engine;
  `--release vX` picks a version; there is no Core-only mode yet.
- Browser: plan 67 makes CEF run displayless on SSH and server hosts (`plans/complete/67-cef-browser.md:35, 118–121`).

## 4. Shape

```mermaid
flowchart LR
  C[TUI / Rune / phone] -->|HTTP + SSE| L[Local Core]
  L -->|ssh ControlMaster, -L| R[Remote Core on host: sessions, tools, terminal, browser]
  L -->|credential leases| R
  R -->|ssh -R| S[Local SearXNG / Firecrawl]
```

- **A remote** is a local record: `{id, label, ssh_host, remote_home, state, remote_version, last_error}`. One remote
  per SSH alias; several projects on that host share its Core and tunnel.
- **A remote project** is a local `project` row with `remote_id` and `remote_project_id`; its `path` is the remote path
  (display only, never resolved locally). It sits on the rail with local projects.
- **Transport.** `ssh -N -o ControlMaster=auto -o ControlPath=<home>/ssh/%C -o ServerAliveInterval=15
  -L <local unix socket>:<remote Core socket> -R <remote socket>:<local service> <alias>`. HTTP, SSE, terminal streams
  and credential leases all travel over this one master. Short commands (probe, install, start) run as
  `ssh <alias> -- <argv>` on the same master. Nexus never builds a shell string from user input.
- **Remote Core** listens only on a unix socket or `127.0.0.1` with its token, which the local Core reads over SSH from
  the remote `daemon.json`. It runs detached (`setsid nohup nexus serve …`) so turns outlive the link, and keeps
  running until the last project on that host is removed (§9).
- **Remote identity.** The local Core stores the remote home's id (from `/api/info`) with the remote record. If the
  alias later reaches a different home (the host was rebuilt or the alias changed), the remote goes `incompatible`
  with "this is a different Nexus" instead of silently mixing sessions.

## 5. Credentials passed to the remote

- **API keys** (opencode, openai, groq, nvidia) are copied to the remote Core's credential store when the remote is
  connected, and updated or removed when the user changes them locally.
- **OAuth providers** (codex, claude, copilot, grok): the local Core stays the only holder of the refresh token,
  because a refresh can rotate it and a second refresher would sign the other out. The local Core leases the remote a
  current **access token** with its expiry, through a new remote-auth endpoint. The remote's sign-in class runs in
  lease mode: `headers()` uses the leased token and asks the local Core for a fresh lease before expiry instead of
  refreshing itself.
- **While disconnected**, the remote keeps using the last lease until it expires. A turn that outlives it fails with a
  normal auth error and waits (plan 34), as Claude Desktop does. Reconnecting pushes fresh leases.
- **Sign-in and sign-out happen only on the local Core.** The remote's Settings → Providers shows the leased providers
  as "from <local machine>". Signing out locally revokes the remote's lease and deletes copied keys.
- **Ollama:** the remote uses its own `$OLLAMA_HOST`; forwarding the local one is not in v1.
- The remote's `auth.json` holds only API keys and leases, mode 0600, under the remote home.
- **Mechanics.** The local Core serves a small credential endpoint on a unix socket that reaches the remote only
  through `ssh -R`, guarded by a per-remote token. The remote Core is started with
  `NEXUS_CREDENTIAL_SOURCE=<socket>,<token>`; its sign-in classes then run in lease mode. A lease is
  `{provider, access_token, expires_at, account fields the adapter needs}`; the remote asks for a new one about
  5 minutes before expiry, and the local Core pushes one immediately after any local refresh or sign-in change.
- **Claude CLI profile** (`cli-profile`): leased like any other OAuth provider; the remote never reads a Claude CLI on
  the host.
- **An adopted remote Core started by hand** (no `NEXUS_CREDENTIAL_SOURCE`) keeps its own sign-ins and the local Core
  pushes nothing to it; the remote's Providers page says so. Restarting it under Nexus switches it to leases (asked
  first, because it may have running turns).
- **Two local machines on one remote** (a desktop and a laptop): the most recently connected local Core supplies the
  leases. Each local Core lists the same remote sessions. Recorded as accepted for v1.

## 6. The local Core as proxy

- **One generic relay, not per-route code** (user, 2026-12-11). A single forwarding layer in the local server looks
  up the id in each request path or body (project, session, terminal, turn, approval, file) in the id → remote map.
  Local ids are served locally as today. Remote ids are forwarded unchanged (method, path, query, body, streaming)
  with the remote's token, and the response is passed through, including status codes (401, 404, 409, 410) and
  streamed bodies. Existing route handlers stay as they are. A remote that is not connected answers `503
  remote_disconnected` with the remote's state, which the clients turn into the Connect prompt or the disconnected
  banner. Lists (projects, sessions, rail, search, usage) merge local and remote results; every remote object carries
  `remote: {id, label, state}`.
- **Ids.** Remote objects keep their own ids; the local Core keeps an id → remote map filled from responses and
  events. A collision with a local id is prefixed `r<remote>~<id>` outward and unprefixed inward.
- **Events.** One SSE subscription per connected remote, resumed from the stored remote cursor. Remote events are
  relayed live to clients, stamped with `remote_id`; they are not mirrored into the local log. On client reconnect or
  remote reconnect, clients resync remote sessions through the normal (forwarded) `/open` and snapshot calls.
- **Terminals** are forwarded byte for byte (`docs/terminals.md`). The local Core applies its own terminal rules to
  its clients, so the phone gets no more access to a remote terminal than to a local one.
- **Files, Git, worktrees, watcher, MCP and automations** are forwarded routes; the remote Core does the work.
- **Not forwarded:** voice, recorder, Manager state, client views, onboarding, provider login, the local inspector.
- **Inspector for remote sessions:** the inspector routes for a remote session are forwarded, so it shows the remote
  Core's wire log as the remote built it.
- **Queued messages while disconnected.** Sending in a disconnected remote session puts the message in a per-remote
  outbox in the local store (session id, text, attachments, client id, time). The client shows it as *queued* beside
  the composer, with Cancel; it is **not** shown in the timeline, because the model does not have it yet. On
  reconnect the local Core delivers the outbox in order through the normal send route; each message then appears in
  the timeline when the remote accepts it. A message the remote rejects (session archived, busy policy) returns to the
  composer with the reason. If reusing the existing send queue turns out to need more than a small change, v1 disables
  sending with the reason and keeps the draft instead (§1).
- **Adopting a Nexus that already has projects.** The remote's own projects and sessions are not imported wholesale.
  Adding a remote project whose path the remote Core already knows reuses that remote project, and its existing
  sessions appear in the list.
- **Manager:** its tool calls go through the same routing, so remote sessions work like local ones; `via Manager` is
  set by the remote Core from the forwarded origin.

## 7. Automatic setup

Each step is shown to the client as a progress row, with the SSH stderr on failure.

1. **Connect** the ControlMaster. SSH prompts (host key, key passphrase, one-time code) are shown in the client
   through `SSH_ASKPASS` pointing at a Nexus helper that relays the prompt as an event and waits for the answer.
2. **Probe** with a fixed script: OS and architecture, `uv`, `nexus --version`, the remote home's marker, systemd-logind
   `KillUserProcesses`, and a running remote Core (`daemon.json`).
   - **Nexus already running there, compatible:** adopt it; skip to step 5 without restarting it.
   - **Installed, not running, compatible:** skip to step 5.
   - **`~/.nexus` belongs to old Nexus (not migrated):** stop as `incompatible` with "run `nexus migrate` on
     `<host>`". Nexus never migrates or touches that home itself.
3. **Install or upgrade** only when Nexus is missing or incompatible (different `api_version.major`), to the local
   Core's version:
   - Release build: run the release `install.sh --release v<local> --core-only` there (checksum-verified; a new
     Core-only mode that skips the TUI, Rune, the web bundle and firecrawl-local).
   - Dev build or a remote without internet: build the Core wheel locally, copy it over the master and
     `uv tool install` it.
   - `uv` missing: install it with Astral's installer; without internet, upload the `uv` binary for the remote's
     architecture.
   - Browser engine: installed with the displayless CEF engine where plan 67 supports the platform; otherwise the
     remote's browser tool reports that it is unavailable there.
   - The install output streams into the progress rows. A failed install leaves the remote `incompatible` with the
     last lines of output and a Retry.
4. **Compatibility:** the same `api_version.major` is required; a newer or older minor is accepted, and the client
   reports what is missing. Upgrading a remote Core that is running asks first, because it may have running turns.
5. **Start** the remote Core, unless it is already running: detached, on its unix socket, `--host 127.0.0.1`, with
   `NEXUS_CREDENTIAL_SOURCE` and the forwarded SearXNG/Firecrawl addresses in its environment. Wait for `/api/info`,
   open the tunnels, read the token, push credentials, subscribe to events.
6. **Register the project:** forward `POST /api/project {path}`; the remote validates the path. The local Core then
   creates the local `project` row. The remote path field completes through the remote's file API once connected.
   A second project on the same host skips steps 2–5 when the remote is already connected.

## 8. UI (TUI and Rune in the same change; mobile limits apply)

- **`+` on the project rail** (and `project.add`) opens a choice: **Local** (today's picker / typed path) or **Remote
  (SSH)**. The choice is remembered as the default for the next time.
- **Remote form:** host alias, with suggestions from `~/.ssh/config` `Host` entries (no wildcards) and remotes already
  connected; remote path; optional name. Then the progress rows from §7 and done, or the error.
- **Rail and sidebar:** a remote project shows a **cable icon** and a connection dot (connected, connecting,
  disconnected; nothing for idle), with the host label in its tooltip and header (`api · devbox`). Context menu:
  Connect / Disconnect, Upgrade Nexus there, Remove.
- **Remove** asks first and says what happens: the project leaves this Nexus; its sessions stay on `<host>`. Removing
  the last project on a host also stops the Nexus Core there (§9).
- **Opening a remote project that is not connected** shows a *Connect to `<host>`* prompt with Connect and Cancel;
  Connect runs §7 with its progress rows. Nothing connects in the background before that.
- **Session view:** a *disconnected* banner with the last error. The composer keeps the draft; sending queues the
  message for delivery on reconnect, or is disabled with the reason (§1). Terminal tabs and the context header name
  the host.
- **Phone:** remote projects and sessions appear as on desktop, with the cable icon and state. The phone cannot add a
  remote. It can press Connect; when SSH needs an interactive answer (passphrase, host key) the phone shows "Connect
  from your computer" instead.
- **Interface additions:** the cable icon and state colours in `interface/theme.toml`; the commands `project.add`
  (now with the Local/Remote choice), `remote.connect`, `remote.disconnect`, `remote.upgrade` in
  `interface/manifest.toml`; a shared scenario for each state (idle, connecting with progress, connected,
  disconnected with a queued message, incompatible). `check_manifest.py` covers both clients.
- Paired TUI/Rune tests and screenshots, as in the parity skill.

## 9. Connection lifecycle

- States: `idle` (never connected or disconnected by the user), `connecting`, `installing`, `connected`,
  `disconnected` (last error, next retry), `incompatible`. Published as a new local event, `remote.status`.
- **On demand:** a remote connects only when the user clicks Connect (§8). After a drop, it retries (1 s, 2 s, 5 s,
  10 s, then every 30 s) while a client has one of its projects open, and returns to `idle` otherwise. Resume the remote
  SSE from the stored cursor; a `410` falls back to a snapshot resync.
- Local Core restart: remotes start `idle`. The remote Core keeps running on the host; the next Connect adopts it.
- **Disconnect** (user action): closes the tunnels and the master; the remote goes `idle`. Running remote turns are
  not touched.
- **Lifetime:** the remote Core runs until the last project on that host is removed from the local Core; then the
  local Core runs `nexus stop` there over SSH (when the host is reachable; otherwise on the next contact) and deletes
  the remote record. The remote home and its sessions are kept.
- **Connection loss detection:** the master's `ServerAliveInterval=15` / `ServerAliveCountMax=3`, plus the remote SSE
  heartbeat, mark the remote `disconnected` within about 45 s.
- **Browser, web search and Firecrawl in remote sessions:** the browser runs on the remote (displayless CEF, plan 67);
  screenshots work through the normal tool path. The live browser pane over the proxy is a later milestone. Web search
  and Firecrawl use the local services through `ssh -R`, so the remote needs neither.

## 10. Questions (all answered)

Answered by the user on 2026-12-11 (§1): remote home (`~/.nexus`, adopt an existing Nexus), short-lived credentials,
connect on demand, shell access on the remote is acceptable, disconnected composer keeps the draft and queues.

1. **Routing:** the local Core proxies the remote Core to clients (§6), as one generic relay keyed by the id →
   remote map rather than per-route code. Clients change only for the cable icon, the Connect prompt and the add flow.
   (User, 2026-12-11.)
2. **Remote sessions while disconnected:** the last known state stays visible, read-only; no local mirror. (Default
   taken; the user can revisit.)
3. **Remote Core lifetime:** it keeps running on the host until the user removes the last project on that host; then
   the local Core stops it. (User, 2026-12-11.)

## 11. Milestones (each checked before the next)

- [ ] **A. Headless remote Core and credentials.** `install.sh --core-only`; lease mode in `llmhub/auth` behind
  `NEXUS_CREDENTIAL_SOURCE`, the local credential endpoint, copied API keys, revoke on local sign-out. Test: two Cores
  on one machine (scratch homes) with a mock provider; the remote calls the provider with a leased token, asks for a
  new lease before expiry, and never refreshes.
- [ ] **B. SSH supervisor.** The `remote` record and store migration, probe, ControlMaster, tunnels, askpass relay,
  states, on-demand connect and retry while open, `remote.status`. Tested with a fake `ssh` shim that runs commands
  locally and forwards sockets; one manual run against `localhost` over real SSH.
- [ ] **C. Automatic setup.** Adopt a running Nexus, start an installed one, install or upgrade (release and wheel
  upload, `uv` bootstrap), old-Nexus home detection, version check, detached start, project registration (reusing a
  path the remote already knows), progress events, Remove and stopping the remote Core with the last project.
- [ ] **D. Generic relay.** Id → remote map, the single forwarding layer (bodies and streams passed through with
  their status codes), `503 remote_disconnected`, merged lists, collision prefixes, and the per-remote outbox for
  queued messages.
- [ ] **E. Events.** Remote SSE subscription, live relay stamped with `remote_id`, resync on reconnect. Test: drop the
  link mid-turn; the turn finishes remotely, a message queued meanwhile is delivered on reconnect, and the client
  catches up.
- [ ] **F. Terminals and files** over the relay, with terminal safety checked from a non-loopback client; measure
  latency of file trees, search and terminal echo.
- [ ] **G. Clients.** `+` Local/Remote choice, remote form with host suggestions and progress rows, Connect prompt,
  cable icon and connection dot, disconnected banner, queued-message chip, Remove confirmation, phone rows. TUI and
  Rune paired, manifest and theme entries, shared scenarios, screenshots.
- [ ] **H. Manager** acting on remote sessions.
- [ ] **I. Browser and web services:** `ssh -R` for SearXNG and Firecrawl; displayless browser on the remote; live
  pane later.
- [ ] **J. Docs:** new `docs/remote.md`; update `docs/api.md`, `docs/daemon.md`, `docs/auth.md`,
  `docs/llm-providers.md`, `docs/manager.md`, `docs/terminals.md`, `docs/stream-events.md` (`remote.status`) and both
  client READMEs.

## 12. Testing and acceptance

- **No real remote in automated tests:** the fake `ssh` shim (runs the argv locally, maps `-L`/`-R` sockets) plus two
  Cores in scratch `$NEXUS10_HOME`s on one machine. Mock provider only; real-provider calls need the user's approval.
- **Manual end-to-end** once B–G land: real `ssh localhost`, then a real Linux host. Add a remote project from Rune
  and the TUI, run a turn with bash, file edits, the terminal and Git, drop the network mid-turn, queue a message,
  reconnect, and check that everything caught up.
- **Done when:** a remote project behaves like a local one from both desktop clients and the phone; the remote machine
  needed nothing but SSH access; no refresh token left the local machine; `nexus check` passes.

## 13. Risks

- Proxied latency over slow links (file trees, search, terminal echo). Measured in F.
- Version skew between Cores: the local Core installs its own version; an adopted remote Core needs the strict major
  check.
- Credentials on another machine: leases limit exposure to access tokens with an expiry, and copied API keys are
  revoked on local sign-out, but a compromised remote account can spend the user's quota until then.
- A Linux host with systemd-logind `KillUserProcesses=yes` kills the remote Core at logout. The probe detects it and
  tells the user (exempt the user, or enable lingering).
- Generic relay pitfalls: a route whose id is not in the path or body, or a list a client builds from several calls,
  needs a small explicit rule. Inventory them in D before relying on the generic path.
