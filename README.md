<div align="center">

<img src="docs/images/logo.png" alt="Nexus" width="100%">

**A provider-agnostic agent harness for your terminal and browser.**<br>
One agentic loop, any model, real approvals, and a visible, ordered context timeline.

</div>

This repository is **Nexus Prime**: one composition of Nexus. Nexus is built from the provider wire up. A Python
Core (`nexus-core/`) owns sessions, tools and the agent loop; the clients speak only its HTTP API: the Ratatui
terminal client (`nexus-tui/`) and the Rune client (`nexus-rune/`) for the web, macOS, iOS and the phone PWA. A
frozen NSH reference client (`nexus-nsh/`) is kept building. What the model receives is what you see, in order, and
clipping is announced.

Nexus is composed from independently versioned components: the clients, the shared Rust crates, the interface, the
search service and the browser engines each live in their own public repository and are included here at these paths
as git submodules or installed binaries. [docs/components.md](docs/components.md) describes the composition, the
update workflow and how to build a different variant (for example Core plus the TUI only).

## Install

On macOS or Linux, with [uv](https://docs.astral.sh/uv/) installed
(`curl -LsSf https://astral.sh/uv/install.sh | sh`):

```sh
curl -LsSf https://github.com/nottherealsanta/nexus/releases/latest/download/install.sh | sh
```

It installs the latest GitHub release, checked against its `SHA256SUMS`; `nexus update` moves to a newer one later.
To build from a checkout instead (needs `uv`, Rust (`cargo`), Node and `nsh`), clone **with the components**:

```sh
git clone --recurse-submodules https://github.com/nottherealsanta/nexus && cd nexus
./install.sh               # ./install.sh --uninstall removes it; your data in ~/.nexus is never touched
```

Already cloned without them? `git submodule update --init --recursive` (or just run `nexus`, which initialises empty
components before launching). Prime's components are separate repositories: to change one, commit in that repository
and bump its pin here ([docs/components.md](docs/components.md#changing-a-component)).

Nexus keeps its state in `~/.nexus`. If you used an older Nexus, run `nexus migrate` once; it moves the old directory aside and
never deletes it. Old Nexus (0.7.x) is on the `nexus01` branch and the `v0.7.2` tag.

## Quick start

```sh
nexus login codex          # or: claude, copilot, grok, opencode, openai, groq, nvidia, ollama
nexus                      # the terminal client
nexus web                  # the browser client
nexus doctor               # check the install
```

The `claude` provider drives your own Claude Code through the Agent SDK. Install Claude
Code and sign in with `claude auth login` first; Nexus does not ship it.

## Documentation

[docs/README.md](docs/README.md) indexes the docs, which describe the current code: providers, auth, the agent loop,
tools, the HTTP API and the clients. [docs/components.md](docs/components.md) explains Nexus Prime and its components;
[plans/](plans/README.md) lists what has landed and everything still to do. Working on Nexus itself? Start with
[AGENTS.md](AGENTS.md).
