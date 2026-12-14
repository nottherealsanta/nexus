# Footage pipeline

Real Nexus clients, recorded at 1920x1080 / 60 fps (h264 MP4), against a real Core whose *model* is scripted.
Nothing here touches `~/.nexus` or a running Core: each capture makes a scratch `NEXUS10_HOME` and workspace under
`work/<name>-<scene>/` and a Core on a free port. Media, `work/` and `clips/` are gitignored.

## Method

| Client | How it is recorded |
|---|---|
| Rune (desktop and phone) | `nexus-rune --realtime --video` : the real binary renders headless on the wall clock against the live Core (1280x720 pt at 1.5x = 1920x1080; phone 430x932 pt at 3x = 1290x2796). `--script` replays taps/typing. |
| TUI | the real `nexus-tui` in a PTY, drawn by xterm.js in headless Chromium (1920x1080, font 22, 147x43 cells), CDP `Page.startScreencast` (PNG, wall-clock timestamps) re-timed to 60 fps CFR with ffmpeg. |
| Core | real Core (store, bus, HTTP/SSE, real tools) with `scripts/demo_core.py`: the provider is scripted by `scripts/scenes.py`. Tools (read, bash, patch, session, message_session, code ...) really run in the scratch workspace. |

All clients of a scene record **at the same time against the same Core**, so they show the same session and live sync is real.

## Capture a clip

One-time: `cd nexus-rune && cargo build`, `cd nexus-tui && cargo build`, `cd scripts/webterm && npm install`
(needs Playwright's Chromium; the script falls back to any `chromium-*` in `~/Library/Caches/ms-playwright`, or set `CHROMIUM=`).

```sh
cd homepage/video/footage
python3 scripts/capture.py sync      --name 02 --duration 14                       # 02_tui / 02_rune / 02_phone
python3 scripts/capture.py subagents --name 04 --clients tui,rune --duration 46 --speed 1.6 --clip-start 16 --clip-len 15
scripts/contact.sh                                                                  # clips/contact.png + ffprobe lines
```

`--clients tui,rune,phone`, `--speed` scales every scripted delay (slower = more to watch), `--clip-start/--clip-len`
trim the raw recording (kept in `work/<name>-<scene>/raw_*.mp4`) to the interesting window. Keep clips 4-15 s.
Look at frames: `ffmpeg -ss 6 -i clips/x.mp4 -frames:v 1 f.png`; `scripts/sheet.sh out.png COLS WIDTH imgs...` tiles them.

## Script a new scene

1. `scenes.py`: add a function `<name>_step(req, n)` returning a `Step` (thought, text, `tool(name, **args)` calls,
   `pause_before`, stream speeds). `n` = how many assistant messages the conversation already has; the step may read
   the conversation (`last_results`, `user_texts`, `session_ids`) to branch, e.g. to react to a steer. Register it in
   `ACTORS`, give it `WORKSPACES` files (written before the run), `PROMPTS`, `TITLES`, `AGENTS` (the session agent,
   e.g. `orchestrate`). Sub agents are recognised by a phrase in their first prompt (`CHILD_KEYS`).
2. `capture.py`: add `CAPTURES[<scene>]` with `tui_steps` (timed `keys`: Playwright key names, `type:<text>`;
   e.g. `Control+p`, `type:Subagents`, `Enter` opens the right sidebar) and `rune_script` (`{"t","type":"tap","key":"location-subagents"}`;
   find keys with `nexus-rune ... --tree out.json`).
3. `capture.py <scene> --name NN`.

Ideas per later scene: forks = `tool("fork", prompt=..., wait=False)` (the scripted provider sees the fork marker in the
user message, see `nexus-core/nexus/mock/provider.py`); skills = write a `SKILL.md` into the workspace
`.nexus/skills/` mid-scene from a timed `run` step; MCP = `[mcp]` config + a stdio MCP server script in the
workspace; providers/model picker = tap/key script only (no model call needed); ask card = `tool("ask", questions=[...])`;
code cell = `tool("code", code=...)` (verified: `CODE_CELL` in scenes.py, runs in the real Monty kernel).

## Limits found

- Rune has no key to open a collapsed `1 cell` / tool group except tapping it (`--script`); TUI uses `alt+d` for detail.
- `--realtime` Rune clips start ~0.3 s after the TUI one (they are launched after it logs `REC_START`).
- TUI frames only exist when the screen changes (about 10-35/s), so very fast TUI motion is as smooth as the TUI itself.


## Scene 6: browser + page comments

`capture.py browser` (agent drives the page), `browser_comment` (Rune: the real page-comment UI, then the agent's fix), `browser_page` (same, recorded
with the page tab open throughout), `browser_comment_tui` (TUI: the comment arrives via `setups.browser_comment`, which posts what Rune posts).
Needs: the installed CEF engine (`~/.local/lib/nexus/browser-engine/0.1.3`), `uvx`. The Core runs displayless (`SSH_CONNECTION` set) with a short
scratch `HOME=/tmp/nxbh` (browser-use's socket path limit) and a short `NEXUS10_HOME` symlink `/tmp/nxb-<name>` (engine control socket); port 47921 serves the
demo page from the scratch workspace. Rune keys: `browser-chip-open`; pane controls are keyed with the tab id, so the comment flow taps by point (see `_COMMENT_UI`).


## Short workspace path (v2)

`capture.py` creates the workspace at `<scratch HOME>/code/shop-api` and gives the TUI (`--user-home`) and Rune the same scratch HOME, so the footer shows `~/code/shop-api`. Old clips are kept in `clips/v1/` (gitignored).
`--ui-speed N` multiplies the time of every scripted UI action (slower = each state holds longer); `--speed` still scales the scripted model.
`scripts/strip.sh out.png clip...` tiles 6 frames per clip to check what a clip shows.

## Firecrawl scene

`capture.py firecrawl --name 09_firecrawl --clients tui,rune --duration 13 --speed 1.3`: the real `firecrawl` tool scrapes https://example.com (needs internet) with the real local Firecrawl. The Core finds `firecrawl-local` under the scratch HOME through `PREFIX=~/.local` (set in `capture.py`; see `nexus/firecrawl.py: binary()`). The scripted model then summarises the tool result.

## Scene 9 montage commands (v2)

Record raw (12 s) then trim, e.g. `capture.py m_code --name 09raw_m_code --clients rune,tui --duration 12 --ui-speed 1.4 --speed 1.3`, trim with ffmpeg `-ss/-t` (code 1.5+8, ask 2.5+8, automation 3+8, worktree 2+8, mermaid 3+7, inspector 2+8, manager 3.5+7, terminal 5+7).
The `code` cell (`CODE_CELL` in scenes.py) is one line `asyncio.gather(bash, read, bash)` so Rune's two-line preview and the TUI both show the batching; clients hide the cell output unless "raw" is opened.

## Pitfalls fixed in the second pass

- `tui_record.mjs` waits until the TUI has drawn the session list before `Ctrl+K` + title. Typing earlier went into the composer and created a duplicate session that ran the scene twice (the second `patch` then failed: "Edit retry.py failed").
- The `skill` tool is only declared when the session starts with a skill, so the `skills` scene seeds `code-review` first.
- Browser scenes use `HOME=/private/tmp/nxbh` (a real path, so clients abbreviate it); `m_worktree` uses `/private/tmp/nxh-<name>` so the "directory changed" notice is short; a scratch `.zshrc` hides the real user and host in the terminal dock.
- Check a capture with `sqlite3 work/<n>/home/nexus.db "select count(*) from session"` (1 expected, more only for sub agents/forks) and `select name,is_error from turn_tool`.

## Model label

The scripted model is presented as `opencode/deepseek-v4.1-flash-1214` (`demo_core.py`: provider name, `model.last`, and an `opencode-go` entry in the providers fixture, which the Core's catalog maps to the "opencode" connection). All projects are named `shop-api` (`scenes.py`, last lines). Client labels that cannot be changed from here: the Settings > Providers row reads "OpenCode Go".

## 4K recording (v3)

Rune: `--size 1920x1080 --scale 2` (a real 1080p layout, sidebar the same pt width) = 3840x2160 @ 60. TUI: xterm.js DOM renderer (`canvas=0`, the canvas addon mis-scales at dpr 2), viewport 1920x1080 CSS px, `deviceScaleFactor 2`, font 16 = about 198x56 cells, screencast `maxWidth/Height` 3840x2160. Phone unchanged (430x932 @ 3x).
Encode: h264 High, level 5.2 (4K60 fits, no HEVC needed), `-preset medium -crf 16 -pix_fmt yuv420p`, 60 fps CFR. About 0.3-2.3 MB per clip. The 720p-layout clips are in `clips/v2_720/` (gitignored).
Point taps (ask, automation, comment toggle) are in 1920x1080 pt: re-derive them with `scripts/keys.py ... --size 1920x1080 --scale 2` if the layout changes. Scratch homes outside the repo (browser, worktree) get a copy of the repo `AGENTS.md` in the workspace so the context card does not print "AGENTS.md not found". The worktree scene uses `HOME=/private/tmp/h`, so the notice reads `/private/tmp/h/code/shop-api -> /private/tmp/h/code/shop-api-fix-retry-backoff` (the client prints absolute paths).
