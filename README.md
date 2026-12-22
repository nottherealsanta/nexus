<div align="center">

<img src="docs/images/logo.png" alt="Nexus" width="100%">

**One workspace for coding agents — on your own machine.**

Run agents in parallel, inspect their changes and test the result in a browser, from your terminal, desktop app, web app or phone.

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/hero-dark.gif">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/readme/hero-light.gif">
  <img src="docs/images/readme/hero-dark.gif" alt="The Nexus desktop app showing a coding session, scrolling the timeline and opening the subagents popover" width="100%">
</picture>

### Watch the walk-through (5 minutes)

<a href="docs/images/readme/nexus-walkthrough.mp4">
  <img src="docs/images/readme/video-preview.gif" alt="A walk through Nexus: several sessions at once, speech to text, sub agents, switching models, the built-in browser, the terminal, the Manager and the phone app. Click to watch with sound." width="100%">
</a>

[Download the video with sound (MP4, 16 MB)](docs/images/readme/nexus-walkthrough.mp4) ·
[Captions (SRT)](docs/images/readme/nexus-walkthrough.srt)

## Install

On macOS or Linux, install [uv](https://docs.astral.sh/uv/) first, then run:

```sh
curl -LsSf https://github.com/nottherealsanta/nexus/releases/latest/download/install.sh | sh
```

The installer downloads the latest release and checks it against its `SHA256SUMS`; `nexus update` moves you to a
newer one later. Then sign in with a provider and start:

```sh
nexus login codex        # or: claude, copilot, grok, opencode, openai, groq, nvidia, opendesign
nexus                    # the terminal client
nexus web                # the web app in your browser
```

Your sessions and projects live on your machine. Nexus Core runs in the background on your machine, and every client
connects to it; closing a client does not stop the agent working.

## One Core, every client

Nexus Core is the workspace: sessions, tools, the agent loop, history and the event stream. The desktop app, web app,
terminal and phone app are views onto the same Core, so they stay in live sync and show the same session while you
switch between them.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/desktop-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/readme/desktop-light.png">
  <img src="docs/images/readme/desktop-dark.png" alt="Nexus desktop app: sessions sidebar, conversation timeline with a rendered code diff and turn dots beside the scrollbar, and the composer with the model selected" width="100%">
</picture>

The desktop app (macOS) and the web app are the same workspace in a window. Turn dots beside the scrollbar mark where
each turn starts, so you can see your place in a long session at a glance; hover the rail to jump. Sessions, files,
Git changes, terminals, browser tabs, subagents and kernels are all one click away.

## Terminal

Run `nexus` in a project for the keyboard-first client: tabs and splits, a full timeline, the same sessions and
history as every other client, and the same commands and shortcuts.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/terminal-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/readme/terminal-light.png">
  <img src="docs/images/readme/terminal-dark.png" alt="Nexus terminal client showing a session with a subagent, a concise answer, turn dots beside the scrollbar and the composer" width="100%">
</picture>

## Phone app

Pair the phone app with your Core to follow a running build and send the next instruction without going back to your
desk. It has the same sessions, approvals, questions and Manager as the other clients.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/phone-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/readme/phone-light.png">
  <img src="docs/images/readme/phone-dark.png" alt="Nexus phone app showing a conversation with a finished subagent, a concise answer and the composer with the model selected" width="220">
</picture>

## Manager voice

The Manager is a voice agent above all of your sessions. Ask what needs you, what is running or what finished; it can
find and read sessions, start or steer them, answer approvals, and put a card on your screen. It runs as a visible
session of its own, and anything it sends or answers is shown in each session it touches, labelled `via Manager`.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/manager-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/readme/manager-light.png">
  <img src="docs/images/readme/manager-dark.png" alt="The Manager on a phone: the dot field, a typed question, and a card listing sessions that need you, are running or finished" width="260">
</picture>

## Subagents, shells and resources

Agents can launch subagents: child sessions that work in parallel with their own context. Message a subagent to steer
it, queue a follow-up, or interrupt it mid-tool; its timeline stays part of the same session tree. The location line
collects every live resource behind a chip — subagents, background shells, browser tabs and code kernels — with a
popover for each.

<img src="docs/images/readme/subagents.gif" alt="Opening the subagents popover from the location line in the desktop app, listing the finished scout subagent" width="100%">

## Browser with comments

Give the agent a real browser tab to test its work. Turn on **Comment** and click anything on the page; your note
becomes a pin pointing at that element, and the agent reads your comments and comes back with the fix.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/browser-comments-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/readme/browser-comments-light.png">
  <img src="docs/images/readme/browser-comments-dark.png" alt="Nexus desktop app with a web page open in the browser pane and a numbered comment pin on the Pro plan card" width="100%">
</picture>

## Code kernels

The `code` tool runs Python in persistent kernels. Variables and imported modules survive between cells, so the
agent can explore data, test an idea and keep the results in the same kernel. Click a kernel to see its details:
cells, variables, who created it and who else is using it — and delete it when it is no longer needed.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/readme/kernel-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/readme/kernel-light.png">
  <img src="docs/images/readme/kernel-dark.png" alt="Kernel details popover in the desktop app listing kernel cells, variables, creator, recent cells and users" width="100%">
</picture>

## Any provider, real approvals

Sign in with the provider you already use — Codex, Claude, Copilot, Grok, OpenCode, OpenAI, Groq, NVIDIA or
OpenDesign. The `claude` provider drives your own Claude Code through the Agent SDK; install Claude Code and sign in
with `claude auth login` first. Nexus does not ship it.

Tools run in your workspace with explicit approvals and clear results — reads, edits, patches, bash (including
background jobs), web search, MCP servers and skills. What the model receives is what you see, in order: one
timeline, with clipping announced whenever context is compacted or cut. Open the inspector to see every event down to
the wire.

## How it works

```mermaid
flowchart LR
  T[Terminal] --> C
  D[Desktop app] --> C
  W[Web app] --> C
  P[Phone app] --> C
  C[Nexus Core on your machine] --> G[Agent loop]
  G --> M[Any provider]
  G --> K[Tools: workspace, browser, kernels, MCP]
  G --> S[Session and event log]
  S --> C
  C --> U[One ordered timeline in every client]
```

Nexus Core runs on your own machine and owns the sessions, tools, history and event stream. Clients speak only to
Core's local HTTP API; closing a client never stops a session, and any client can reconnect to the same event log.
The clients, shared crates and services each live in their own public repository and are composed here as
submodules or installed binaries — see [docs/components.md](docs/components.md).

## Documentation

- [docs/README.md](docs/README.md) — the full index of docs for the current code
- [docs/components.md](docs/components.md) — how Nexus Prime is composed, and how to bump or link components
- [docs/llm-providers.md](docs/llm-providers.md) — providers, sign-in, replay and quirks
- [docs/tools.md](docs/tools.md) — workspace tools, approvals, browser tools, code kernels and MCP
- [docs/manager.md](docs/manager.md) — the Manager, voice calls, cards and automations
- [docs/voice.md](docs/voice.md) — speech-to-text, dictation and speech playback
- [docs/inspector.md](docs/inspector.md) — the session inspector down to raw events
- [plans/README.md](plans/README.md) — what has landed and what is next
- [AGENTS.md](AGENTS.md) — working on Nexus itself

## Licence

Nexus's own source has no published licence file yet. Third-party components and notices, including the licences of
bundled or installed tools, are recorded in
[THIRD-PARTY/firecrawl-local.md](THIRD-PARTY/firecrawl-local.md) and in the component repositories.
