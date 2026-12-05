# 58. Projects on another machine over SSH

User request (2026-11-30): Nexus can connect to another machine over SSH and work on a project there. "Add project"
offers "from another machine". **Planning only: nothing is built until the user approves this plan and answers the open
questions in §9.**

## 1. Decisions (user, 2026-11-30)

- **A full Nexus Core runs on the remote machine.** That machine runs the tools, bash, Git and worktrees, the file
  explorer and editor, the terminal, the file watcher, and the AGENTS.md, agent and skill discovery, all with the
  code it already has. Rejected: a local Core with an SSH execution backend (every subsystem calls `Path` and
  `subprocess` directly with no abstraction, see §2) and SSHFS (processes would still run locally).
- **The local Core owns the SSH connection and proxies the remote Core** to every client: the TUI, NSH desktop/web and
  the phone. Clients still talk to one Core, their local one, and remote projects appear next to local ones.
- **System `ssh`.** Nexus runs the system `ssh` binary, so `~/.ssh/config`, ssh-agent, host aliases, keys and
  ProxyJump all work as they already do. Nexus stores only the host alias, the remote path and minimal connection state.
- **Install: offer, then ask.** When Nexus is missing or the wrong version on the remote, Nexus offers to install or
  upgrade it and asks first.
- **Provider credentials never leave the local machine.** The remote Core sends its model requests back through the
  local Core (§5).
- **v1 scope:** agent tools, the file explorer and editor, the Git panel and worktrees, the integrated terminal, and
  remote projects on the phone like any other project. **Not in v1:** external workers (Claude Code, Antigravity).
- **Disconnects:** a running remote turn keeps running on the remote machine. The clients show the remote project and
  its sessions as *disconnected*, Nexus reconnects automatically, and on reconnect the clients catch up.
- **The Manager** sees and acts on remote sessions exactly as it does on local ones.

## 2. What exists today (scout, 2026-11-30)

- A project is a local directory. `Project.path: str` (`nexus-core/nexus/store.py:655–665`). `Store.project_for_path`
  resolves the path and requires a directory visible to Core (`store.py:1113–1130`). `POST /api/project {path, name?}`
  goes through `server.py:1406–1411`, then `Runtime.open_project` (`runtime.py:511–534`), which publishes `project.created`.
- The add-project UIs: the NSH overlay at `nexus-nsh/src/ui/overlays.tsx:325–345` (its text says "on the machine running
  Core"); the TUI inline path editor at `nexus-tui/src/app.rs:7466–7486`, `api.rs:1054–1067` and `actions.rs:1632–1636`.
- Workspace work is local and has no abstraction layer: `ToolContext.workspace: Path` (`tools/base.py:38–63`);
  `bash.py`, `files.py`, `git_ops.py`, `worktrees.py`, `file_watch.py`, AGENTS.md loading in `snapshot.py:48–99`, agent and
  skill discovery, the terminal PTY (`terminals.py:149–160`), and workers. This is why the remote work runs in a
  remote Core.
- Clients connect to a single Core by URL and optional token (NSH Connect, phone pairing, `docs/api.md:41–51`). A
  loopback bind needs the bearer token from `daemon.json`. Events are SSE (`GET /api/event`) with
  `<generation>:<id>` cursors (`docs/api.md:930–1069`). `/api/info` reports `api_version {major, minor}`. Ids are
  `prefix_<hex ms><8 hex>` (`store.new_id`), so collisions between Cores are unlikely but possible.
- Nothing remote exists yet: no SSH, no multiple Cores, no federation. The only related idea is
  `planning/multiplayer.md` (tailcat), which also says "never expose a shell".

## 3. Shape

```
clients (TUI, NSH, phone) ──HTTP/SSE──▶ local Core ──ssh (one ControlMaster)──▶ remote Core (127.0.0.1, token)
                                          ▲                                        │
                                          └──── LLM relay (ssh -R, token) ◀────────┘ model requests
```

- **A remote.** A new local record, `remote`: `{id, label, ssh_host (alias), remote_home?, state, remote_version,
  last_error}`. A remote project is a local `project` row with `remote_id` and `remote_project_id` set, and its
  `path` set to the remote path (display only; never resolved locally).
- **Transport.** The local Core starts `ssh -N -o ControlMaster=auto -o ControlPath=<home>/ssh/%C -o
  ServerAliveInterval=15 -L <local unix socket>:127.0.0.1:<remote port> -R <remote unix socket>:<local relay>
  <alias>`. Everything travels over that one master: HTTP to the remote API, SSE, the terminal stream, and the LLM
  relay. Short commands (probe, install, start) run as `ssh <alias> -- <cmd>` on the same master. Nexus never builds a
  shell string from user input; arguments are passed as an argv.
- **Remote Core.** It binds only to `127.0.0.1` (or a unix socket), so it needs its token, and the local Core reads that
  token over SSH from the remote `daemon.json`. It runs detached from the SSH session (as `nexus serve` under
  `nohup`/`setsid`, or a user service), so a remote turn outlives a dropped link. Its home is a dedicated
  `$NEXUS10_HOME` on the remote (§9 Q3).

## 4. The local Core as proxy

- **Routing.** Every API call that names a project, session, terminal, turn, approval or file is resolved through a
  routing table. Local ids are served locally; ids that belong to a remote are forwarded to that remote with its
  token, and the response is passed through. Lists (`/api/project`, sessions, project rail, search, usage) merge local
  and remote results, and every remote object carries `remote: {id, label, state}`.
- **Ids.** Remote objects keep their own ids. The local Core keeps an id → remote map, filled from forwarded
  responses and events. If an id collides with a local one, it gets a prefix (`r<remote>~<id>`) on the way out, and
  the prefix is removed on the way in (§9 Q4).
- **Events.** The local Core keeps one SSE subscription per connected remote and resumes it from the last remote cursor
  it stored. It forwards remote events into the stream it serves to its clients. Option A (recommended, §9 Q5):
  forwarded events are **live-only relays** stamped with `remote_id`. The local Core stores only its own remote cursor.
  When a client reconnects or a remote comes back, the client resyncs the remote's sessions through the normal
  `/open` and snapshot calls, which are forwarded. Option B: mirror every remote event into the local durable log, so
  that cursors and replay work unchanged. This costs storage and duplicates wire payloads.
- **Terminals** are forwarded byte for byte: the HTTP operations and the stream in `docs/terminals.md`. The terminal
  safety rule (only a loopback peer, or a token) holds on the remote Core because the local Core connects to it with
  its token over the tunnel. The local Core applies its own rules to its own clients, so the phone and other devices
  get no more terminal access to a remote than they have to a local terminal.
- **Files, Git, worktrees, the file watcher, MCP and automations** are forwarded routes. The remote Core does the work.
- **Not forwarded:** voice, the recorder, Manager state, client views, onboarding, provider login and the inspector's
  local data. These stay local.
- **The Manager.** Its tools call runtime and control functions. Those calls go through the same routing layer, so
  remote sessions work like local ones, and "via Manager" labels are set by the remote Core from the forwarded
  request's origin.

## 5. Models and credentials through the local Core (LLM relay)

- The local Core serves a relay endpoint, which reaches the remote only through `ssh -R` and requires a per-remote
  token. The remote Core is started with `NEXUS_LLM_RELAY=<socket>,<token>`.
- In relay mode the remote Core's provider layer sends each request it **has already built** to the relay instead of
  the provider: the dialect, URL path, headers without auth, and the exact body bytes. The local Core adds auth
  (refreshing tokens as it already does), sends the request to the real `base_url` and streams the response bytes
  back unchanged. The bytes are the same as a direct call, so the request prefix, prompt caching and Claude's signed
  thinking replay behave as they do locally.
- Wire events stay on the remote Core: the remote session's inspector shows the request as the remote built it. The
  local Core keeps a small relay log (provider, model, status, bytes and timing), which is useful for usage and
  diagnostics.
- **Model list and sign-in state:** the remote Core asks the relay which providers are signed in, and its model
  picker shows those. Logging in always happens on the local Core.
- **Local providers** (Ollama, `$OLLAMA_HOST`): the relay resolves them on the local machine (§9 Q6).
- **Errors:** a relay that cannot be reached is a network error and follows plan 34 (wait, never fall back). The turn
  keeps running and waits for the link to come back.

## 6. Bootstrap, install and versions

1. **Probe** with `ssh <alias> -- sh -c 'command -v nexus; nexus --version; uname -sm'` (a fixed script, never user
   text). The probe also detects OS and architecture, the presence of `uv`, and a running remote Core (its `daemon.json`).
2. **Missing or mismatched version:** the client shows *"Nexus is not installed on `<alias>` (or is version X). Install
   Nexus Y there?"* with Install and Cancel. Install uses the release `install.sh` (checksum-verified) or `uv tool install
   nexus==Y`, run over SSH with its output streamed to the client (§9 Q7). Nothing is installed without the user's yes.
3. **Compatibility.** The same `api_version.major` is required, and the local Core refuses a different major. A newer
   remote minor is accepted. An older remote minor is accepted, and the client reports what is missing; the user is
   offered an upgrade.
4. **Start** the remote Core detached (`--host 127.0.0.1`, a fixed port or a unix socket, the relay environment), wait
   for `/api/info`, then open the tunnel.
5. **Register the project.** The local Core forwards `POST /api/project {path}` to the remote, which validates the path
   on the remote. The local Core then creates the local `project` row that points to it.

## 7. Connection lifecycle and the disconnected state

- States: `connecting`, `connected`, `disconnected` (with the last error and the next retry time), `needs_install`,
  `incompatible`. These go into the local event log as a new event, `remote.status`, which clients render.
- Reconnect backoff: 1 s, 2 s, 5 s, 10 s, then every 30 s, plus an immediate retry when a client opens a remote
  project. On reconnect the local Core resumes the remote's SSE from the stored cursor; a `410` from the remote falls
  back to a snapshot resync.
- While disconnected, the remote project's sessions show a *disconnected* banner. Sending is disabled with a reason
  (§9 Q8). The last state the client knew stays visible. Running remote turns are not touched.
- Local Core restart: remotes that were connected reconnect on start. A remote Core that is already running is
  adopted, not restarted.

## 8. UI (TUI and NSH in the same change; mobile limits apply)

- **Add project** gets a choice between *This machine* and *Another machine (SSH)*. The SSH form has a host alias (with
  suggestions read from `~/.ssh/config` `Host` entries, without wildcards), a remote path (with completion through the
  remote's file API once it is connected), and an optional name. The flow then shows probe, install prompt,
  connecting, and done, or the error with the SSH stderr.
- **Project rail and sidebar:** a remote project carries the host label (for example `api · devbox`) and a connection
  dot (connected, connecting, disconnected). A remote's context menu offers Reconnect, Disconnect, Upgrade Nexus there,
  and Remove.
- **Session view:** a disconnected banner. The context header and terminal tabs name the host.
- **Phone:** remote projects and sessions appear in Sessions as they would locally, with the host label and the
  disconnected state on the row and in the session status. The phone cannot add a remote (desktop only, §9 Q9).
- Paired TUI/NSH tests and screenshots, as in the parity skill.

## 9. Open questions for the user

1. **Who can add a remote?** Only the desktop clients (TUI, NSH), or the phone too?
2. **One remote Core per host, or one per project?** Recommended: one per host (alias). Several remote projects on
   the same machine share a Core and a tunnel.
3. **Remote home:** use the remote's normal `~/.nexus`, which the user could also use directly there and which
   keeps sessions visible if they run Nexus on that machine, or a dedicated `~/.nexus-remote` that only the proxy
   uses? An existing old-Nexus `~/.nexus` on the remote must not be touched in either case.
4. **Id collisions:** is prefixing only on collision acceptable, or should every remote id be visibly namespaced?
5. **Events:** live relay plus resync (recommended), or mirror remote history into the local log so that it is
   readable while disconnected?
6. **Local-model providers (Ollama) for a remote session:** run them on your machine through the relay (recommended),
   or on the remote?
7. **Install source:** the public release `install.sh` (and which version: the same as local), or a wheel copied from
   your machine over SSH, so it also works for dev builds and remotes without internet?
8. **Sending while disconnected:** disable the composer, or queue the message locally and deliver it on reconnect?
9. **Browser, web search and Firecrawl tools in remote sessions:** these use local services today (Chrome, SearXNG,
   Firecrawl Local). Disable them for remote sessions in v1, run them on the remote, or relay them to your machine?
10. **Remote Core lifetime:** keep it running when no client is connected (needed for "turns keep running"), and stop
    it when the user removes the last project on that remote? Install it as a user service (launchd/systemd), or
    start it with `nohup` on each connect?
11. **Who may connect:** the remote Core has a token and listens only on loopback. Is it acceptable that anyone with a
    shell on the remote as that user can reach it, the same as a local Core today?

## 10. Milestones (each checked before the next)

- [ ] **A. Remote Core runnable headless.** Relay-mode provider transport behind `NEXUS_LLM_RELAY`, plus the local
  relay endpoint. Test: two Cores on one machine (scratch homes) with a mock provider, where the request bytes from the
  relay equal those of a direct call.
- [ ] **B. SSH supervisor.** The `remote` model, probe, ControlMaster, tunnels, states and backoff. Tested with a fake
  `ssh` shim that runs commands locally and forwards sockets, so no real SSH is needed in CI; one manual run against
  `localhost` over real SSH.
- [ ] **C. Bootstrap.** Install and upgrade with consent, version handshake, detached start, adopting a running Core.
- [ ] **D. Proxy routing.** The routing table, forwarded routes, merged lists, id mapping, and forwarding of 401, 404
  and 409 errors.
- [ ] **E. Events.** The remote SSE subscription, relay into the local stream, `remote.status`, and resync on reconnect.
  Test: drop the link mid-turn; the turn finishes remotely and the client catches up.
- [ ] **F. Terminals and files** over the proxy, with the terminal safety rules checked from a non-loopback client.
- [ ] **G. Clients.** Add-from-machine flow, rail and sidebar badges, disconnected banners. TUI and NSH paired, plus
  phone rows.
- [ ] **H. Manager** acting on remote sessions.
- [ ] **I. Docs:** new `docs/remote.md`; update `docs/api.md`, `docs/daemon.md`, `docs/llm-providers.md`,
  `docs/auth.md`, `docs/manager.md` and both client READMEs; record the outcome here.

## 11. Risks

- Latency of proxied calls over slow links, especially file trees, search and terminal echo. Measure in milestone F.
- Two Cores of different versions: the version handshake must be strict, and features added in a newer minor must be
  checked before use.
- The relay is a credential-bearing endpoint. It is reachable only through the SSH reverse tunnel and protected by a
  per-remote token, but it lets the remote spend the user's provider quota. That is acceptable because the user chose
  the remote; the relay log shows what was spent.
