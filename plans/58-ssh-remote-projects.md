# 58. Projects on another machine over SSH

User request (2026-11-30, revised 2026-12-11): Nexus can connect to another machine over SSH and work on a project
there. The project appears in the project rail like any other, marked with a remote (cable) icon. **Planning only:
nothing is built until the user approves this plan.**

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

- **The local Core owns the SSH connection** and the credential leases. Whether it also proxies the remote Core to
  every client (TUI, Rune desktop/web, phone), as §6 describes, or clients reach the remote Core directly through its
  tunnel, is §10 Q1.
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
- Browser: plan 67 makes CEF run displayless on SSH and server hosts (`plans/67-cef-browser.md:35, 118–121`).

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
  the remote `daemon.json`. It runs detached (`setsid`/`nohup`, or a user service, §10 Q3) so turns outlive the link.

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

## 6. The local Core as proxy

- **Routing.** API calls naming a project, session, terminal, turn, approval or file are resolved through a routing
  table: local ids are served locally, remote ids are forwarded with the remote's token and the response is passed
  through. Lists (projects, sessions, rail, search, usage) merge local and remote results; every remote object carries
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
- **Manager:** its tool calls go through the same routing, so remote sessions work like local ones; `via Manager` is
  set by the remote Core from the forwarded origin.

## 7. Automatic setup

Each step is shown to the client as a progress row, with the SSH stderr on failure.

1. **Connect** the ControlMaster. SSH prompts (host key, key passphrase) are shown in the client.
2. **Probe** with a fixed script: OS and architecture, `uv`, `nexus --version`, the remote home's marker, and a running
   remote Core (`daemon.json`).
   - **Nexus already running there, compatible:** adopt it; skip to step 5 without restarting it.
   - **Installed, not running, compatible:** skip to step 5.
3. **Install or upgrade** only when Nexus is missing or incompatible (different `api_version.major`), to the local
   Core's version:
   - Release build: run the release `install.sh --release v<local> --core-only` there (checksum-verified; a new
     Core-only mode that skips the TUI, Rune, the web bundle and firecrawl-local).
   - Dev build or a remote without internet: build the Core wheel locally, copy it over the master and
     `uv tool install` it.
   - `uv` missing: install it with Astral's installer; without internet, upload the `uv` binary for the remote's
     architecture.
   - Browser engine: installed with the displayless CEF engine where plan 67 supports the platform.
4. **Compatibility:** the same `api_version.major` is required; a newer or older minor is accepted, and the client
   reports what is missing. Upgrading a remote Core that is running asks first, because it may have running turns.
5. **Start** the remote Core, unless it is already running, detached on its unix socket with `--host 127.0.0.1`, wait for `/api/info`, open the
   tunnels, push credentials.
6. **Register the project:** forward `POST /api/project {path}`; the remote validates the path. The local Core then
   creates the local `project` row. The remote path field completes through the remote's file API once connected.

## 8. UI (TUI and Rune in the same change; mobile limits apply)

- **`+` on the project rail** (and `project.add`) opens a choice: **Local** (today's picker / typed path) or **Remote
  (SSH)**. The choice is remembered as the default for the next time.
- **Remote form:** host alias, with suggestions from `~/.ssh/config` `Host` entries (no wildcards) and remotes already
  connected; remote path; optional name. Then the progress rows from §7 and done, or the error.
- **Rail and sidebar:** a remote project shows a **cable icon** and a connection dot (connected, connecting,
  disconnected), with the host label in its tooltip and header (`api · devbox`). Context menu: Reconnect, Disconnect,
  Upgrade Nexus there, Remove.
- **Opening a remote project that is not connected** shows a *Connect to `<host>`* prompt with Connect and Cancel;
  Connect runs §7 with its progress rows. Nothing connects in the background before that.
- **Session view:** a *disconnected* banner with the last error. The composer keeps the draft; sending queues the
  message for delivery on reconnect, or is disabled with the reason (§1). Terminal tabs and the context header name
  the host.
- **Phone:** remote projects and sessions appear as on desktop, with the cable icon and state. The phone cannot add a
  remote.
- The cable icon needs a new entry in the interface manifest and theme; `check_manifest.py` covers both clients.
  Paired TUI/Rune tests and screenshots, as in the parity skill.

## 9. Connection lifecycle

- States: `idle` (never connected or disconnected by the user), `connecting`, `installing`, `connected`,
  `disconnected` (last error, next retry), `incompatible`. Published as a new local event, `remote.status`.
- **On demand:** a remote connects only when the user clicks Connect (§8). After a drop, it retries (1 s, 2 s, 5 s,
  10 s, then every 30 s) while a client has one of its projects open, and returns to `idle` otherwise. Resume the remote
  SSE from the stored cursor; a `410` falls back to a snapshot resync.
- Local Core restart: remotes start `idle`. The remote Core keeps running on the host; the next Connect adopts it.
- **Browser, web search and Firecrawl in remote sessions:** the browser runs on the remote (displayless CEF, plan 67);
  screenshots work through the normal tool path. The live browser pane over the proxy is a later milestone. Web search
  and Firecrawl use the local services through `ssh -R`, so the remote needs neither.

## 10. Open questions

Answered by the user on 2026-12-11 (§1): remote home (`~/.nexus`, adopt an existing Nexus), short-lived credentials,
connect on demand, shell access on the remote is acceptable, disconnected composer keeps the draft and queues.

1. **Routing (decides the size of D and E):** the local Core proxies the remote Core to clients (clients unchanged
   apart from UI; the Manager and phone see remote projects for free), or clients connect to both Cores directly
   through the tunnel the local Core opens (no proxy layer in Core, but both clients must hold two Cores' state).
2. **Remote sessions while disconnected:** show the last known state read-only (recommended), or mirror remote history
   into the local log so it stays fully readable offline?
3. **The remote Core's lifetime** once started: keep it running until the user removes the last project on that host
   (recommended), or stop it after an idle period?

## 11. Milestones (each checked before the next)

- [ ] **A. Headless remote Core.** `install.sh --core-only`; credential lease mode in `llmhub/auth` plus the local
  lease endpoint; copied API keys. Test: two Cores on one machine (scratch homes) with a mock provider; the remote
  calls the provider with a leased token and never refreshes.
- [ ] **B. SSH supervisor.** The `remote` model, probe, ControlMaster, tunnels, states and backoff. Tested with a fake
  `ssh` shim that runs commands locally and forwards sockets; one manual run against `localhost` over real SSH.
- [ ] **C. Automatic setup.** Install and upgrade (release and wheel upload), version check, detached start, adopting a
  running Core, project registration, progress events.
- [ ] **D. Proxy routing.** Routing table, forwarded routes, merged lists, id mapping, forwarding of 401, 404 and 409.
- [ ] **E. Events.** Remote SSE subscription, live relay, `remote.status`, resync on reconnect. Test: drop the link
  mid-turn; the turn finishes remotely and the client catches up.
- [ ] **F. Terminals and files** over the proxy, with terminal safety checked from a non-loopback client; measure
  latency of file trees, search and terminal echo.
- [ ] **G. Clients.** `+` Local/Remote choice, remote form and progress, cable icon and connection dot, disconnected
  banner, phone rows. TUI and Rune paired.
- [ ] **H. Manager** acting on remote sessions.
- [ ] **I. Browser and web services:** `ssh -R` for SearXNG and Firecrawl; displayless browser on the remote; live
  pane later.
- [ ] **J. Docs:** new `docs/remote.md`; update `docs/api.md`, `docs/daemon.md`, `docs/auth.md`,
  `docs/llm-providers.md`, `docs/manager.md`, `docs/terminals.md` and both client READMEs.

## 12. Risks

- Proxied latency over slow links (file trees, search, terminal echo). Measured in F.
- Version skew between Cores: the local Core installs its own version; a hand-started remote Core needs the strict
  major check.
- Credentials on another machine: leases limit exposure to access tokens with an expiry, and copied API keys are
  revoked on local sign-out, but a compromised remote account can spend the user's quota until then.
- A Linux host with systemd-logind `KillUserProcesses=yes` kills the remote Core at logout; detect it in the probe and
  tell the user (or use a user service with lingering).
