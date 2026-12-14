# Footage pipeline

Real Nexus clients, recorded at 3840x2160 / 60 fps (h264 MP4; see [4K recording](#4k-recording-v3)), against a real Core whose *model* is scripted.
Nothing here touches `~/.nexus` or a running Core: each capture makes a scratch `NEXUS10_HOME` and workspace under
`work/<name>-<scene>/` and a Core on a free port. Media, `work/` and `clips/` are gitignored.

## Method

| Client | How it is recorded |
|---|---|
| Rune (desktop and phone) | `nexus-rune --realtime --video` : the real binary renders headless on the wall clock against the live Core (1920x1080 pt at 2x = 3840x2160; phone 430x932 pt at 3x = 1290x2796). `--script` replays taps/typing. |
| TUI | the real `nexus-tui` in a PTY, drawn by xterm.js DOM renderer in headless Chromium (1920x1080 CSS, DPR 2, font 16, 198x56 cells), CDP `Page.startScreencast` (PNG, wall-clock timestamps) re-timed to 60 fps CFR with ffmpeg. |
| Core | real Core (store, bus, HTTP/SSE, real tools) with `scripts/demo_core.py`: the provider is scripted by `scripts/scenes.py`. Tools (read, bash, patch, session, message_session, code ...) really run in the scratch workspace. |

All clients of a scene record **at the same time against the same Core**, so they show the same session and live sync is real
(scene 8's `/learn` checklist is the exception: Rune and TUI are recorded in separate scratch runs so each can drive its own modal).

## Capture a clip

One-time: `cd nexus-rune && cargo build`, `cd nexus-tui && cargo build`, `cd scripts/webterm && npm install`
(needs Playwright's Chromium; the script falls back to any `chromium-*` in `~/Library/Caches/ms-playwright`, or set `CHROMIUM=`).

```sh
cd homepage/video/footage
python3 scripts/capture.py sync      --name 02 --duration 14                       # 02_tui / 02_rune / 02_phone
python3 scripts/capture.py subagents --name 04 --clients tui,rune --duration 26 --speed 1.0 --clip-start 9.5 --clip-len 15
scripts/contact.sh                                                                  # clips/contact.png + ffprobe lines
```

`--clients tui,rune,phone`, `--speed` scales every scripted delay (slower = more to watch), `--clip-start/--clip-len`
trim the raw recording (kept in `work/<name>-<scene>/raw_*.mp4`) to the interesting window. Keep clips 4-15 s.
Look at frames: `ffmpeg -ss 6 -i clips/x.mp4 -frames:v 1 f.png`; `scripts/sheet.sh out.png COLS WIDTH imgs...` tiles them.

## Current clips (4K60, `clips/`)

All clips are 3840x2160 60 fps h264 High@5.2 (except `02_phone.mp4`, 1290x2796). Old versions of the 04, 06 and 08 clips are in `clips/v3_old/`.
Stills from the v3 re-records are in `work/stills_v5/`.

| Clip | s | Shows |
|---|---|---|
| `02_tui.mp4`, `02_rune.mp4`, `02_phone.mp4` | 14 | one server, same session across clients |
| `03_providers_rune.mp4`, `03_providers_tui.mp4` | 15 | provider settings + model switch |
| `04_rune.mp4`, `04_tui.mp4` | 15 | **v3 re-record:** parent timeline (scout + 2 builders) → click child card → child timeline scrolls to result; no right sidebar |
| `05_fork_rune.mp4`, `05_fork_tui.mp4` | 15 | three forks with cached-token usage |
| `06_browser_rune.mp4`, `06_browser_tui.mp4` | 14 | agent drives the dark pricing page (yearly toggle, screenshot) |
| `06_comment_rune.mp4`, `06_comment_tui.mp4` | 15 / 14 | **v3 re-record:** dark page comment UI → comment card → fix |
| `06_page_comment.mp4` | 14 | **v3 re-record:** dark page stays open through comment → fix |
| `07_mcp_rune.mp4`, `07_mcp_tui.mp4` | 15 | MCP server tools appear and run |
| `08_skills_rune.mp4`, `08_skills_tui.mp4` | 14 | **v3 re-record:** `/learn ~/team-skills` typed with picker → scope → checklist → installed → `release-notes` loaded and written mid-session |
| `09_ask_rune.mp4` | 8 | ask card |
| `09_automation_rune.mp4` | 8 | automation create approval |
| `09_code_rune.mp4`, `09_code_tui.mp4` | 8 | `code` cell batching tool calls |
| `09_firecrawl_rune.mp4`, `09_firecrawl_tui.mp4` | 13 | Firecrawl scrape |
| `09_inspector_rune.mp4`, `09_inspector_tui.mp4` | 8 | inspector |
| `09_manager_rune.mp4` | 7 | Manager dropdown |
| `09_mermaid_rune.mp4`, `09_mermaid_tui.mp4` | 7 | mermaid diagram |
| `09_terminal_rune.mp4` | 7 | terminal dock |
| `09_worktree_rune.mp4`, `09_worktree_tui.mp4` | 8 | worktree create/switch |

## Script a new scene

1. `scenes.py`: add a function `<name>_step(req, n)` returning a `Step` (thought, text, `tool(name, **args)` calls,
   `pause_before`, stream speeds). `n` = how many assistant messages the conversation already has; the step may read
   the conversation (`last_results`, `user_texts`, `session_ids`) to branch, e.g. to react to a steer. Register it in
   `ACTORS`, give it `WORKSPACES` files (written before the run), `PROMPTS`, `TITLES`, `AGENTS` (the session agent,
   e.g. `orchestrate`). Sub agents are recognised by a phrase in their first prompt (`CHILD_KEYS`).
2. `capture.py`: add `CAPTURES[<scene>]` with `tui_steps` (timed `keys`: Playwright key names, `type:<text>`;
   `click:<x>,<y>` CSS-pixel click, e.g. `Control+p`, `type:Subagents`, `Enter` opens the right sidebar) and `rune_script` (`{"t","type":"tap","key":"location-subagents"}`;
   find keys with `nexus-rune ... --tree out.json`).
3. `capture.py <scene> --name NN`.

Ideas per later scene: forks = `tool("fork", prompt=..., wait=False)` (the scripted provider sees the fork marker in the
user message, see `nexus-core/nexus/mock/provider.py`); skills = `/learn` from a local source folder (see Scene 8 below);
MCP = `[mcp]` config + a stdio MCP server script in the
workspace; providers/model picker = tap/key script only (no model call needed); ask card = `tool("ask", questions=[...])`;
code cell = `tool("code", code=...)` (verified: `CODE_CELL` in scenes.py, runs in the real Monty kernel).

## Limits found

- Rune has no key to open a collapsed `1 cell` / tool group except tapping it (`--script`); TUI uses `alt+d` for detail.
- `--realtime` Rune clips start ~0.3 s after the TUI one (they are launched after it logs `REC_START`).
- TUI frames only exist when the screen changes (about 10-35/s), so very fast TUI motion is as smooth as the TUI itself.


## Scene 6: browser + page comments

`capture.py browser` (agent drives the page), `browser_comment` (Rune: the real page-comment UI, then the agent's fix), `browser_page` (same, recorded
with the page tab open throughout), `browser_comment_tui` (TUI: the comment arrives via `setups.browser_comment`, which posts what Rune posts).
The demo pricing page (`scenes_browser.py`, `BROWSER_FILES`) is dark: near-black canvas/panels, white/grey text, blue CTA, green `-20%`, no orange.
Re-record the page-showing clips (and keep the TUI browser clips in step):

```sh
python3 scripts/capture.py browser --name 06_browser --clients tui,rune --duration 14 --ui-speed 1.2
python3 scripts/capture.py browser_comment --name 06_comment --clients rune --duration 22 --clip-start 4 --clip-len 15
python3 scripts/capture.py browser_page --name 06_page_comment --clients rune --duration 14
mv clips/06_page_comment_rune.mp4 clips/06_page_comment.mp4
python3 scripts/capture.py browser_comment_tui --name 06_comment --clients tui --duration 14
```

Needs: the installed CEF engine (`~/.local/lib/nexus/browser-engine/0.1.3`), `uvx`. The Core runs displayless (`SSH_CONNECTION` set) with a short
scratch `HOME=/tmp/nxbh` (browser-use's socket path limit) and a short `NEXUS10_HOME` symlink `/tmp/nxb-<name>` (engine control socket); port 47921 serves the
demo page from the scratch workspace. Rune keys: `browser-chip-open`; pane controls are keyed with the tab id, so the comment flow taps by point (see `_COMMENT_UI`).

## Scene 4: sub agents

No right-sidebar focus: both clients stay on the parent's context timeline (scout + two builder cards), then open the
token-bucket builder's own timeline and watch it scroll. Rune taps the card key `child:demo_subagents_5_0:open`; TUI
clicks the card at CSS `(620,600)` (`tui_record.mjs` supports `click:x,y`; `keys` includes it in `tui_steps`).

```sh
python3 scripts/capture.py subagents --name 04 --clients rune,tui --duration 26 --speed 1.0 --clip-start 9.5 --clip-len 15
```

## Scene 8: skills mid-session (`/learn`)

`/learn` is a real Core + client command: it takes a source (`owner/repo`, GitHub URL, `./folder`, `~/folder`), asks
project or every-project, fetches/previews the skills, shows a checklist, installs them, and Core sends the installing
session a `[Nexus notice: skills added]` message. That notice wakes an idle session, so the scripted model loads the new
`release-notes` skill with the `skill` tool and writes `RELEASE_NOTES.md` in the same session — no follow-up prompt, no
restart. `WORKSPACES["skills"]` seeds `team-skills/release-notes/SKILL.md`; `setups.home_skill_source` copies it to the
scratch `HOME` (`/private/tmp/nxs`), so the user types `/learn ~/team-skills`.

```sh
python3 scripts/capture.py skills --name 08_skills --clients rune --duration 14 --speed 0.8
python3 scripts/capture.py skills --name 08_skills --clients tui --duration 14 --speed 0.8
```

(Run Rune and TUI separately: both drives install the same skill from one Core, so they cannot run the checklist at the
same time. Rune completes `/learn` to `/learn ` with Tab, then taps `learn-scope-project` / `learn-install`; TUI
completes with Enter, picks `This project` in the LearnScope palette, then Enter on the checklist.)


## Short workspace path (v2)

`capture.py` creates the workspace at `<scratch HOME>/code/shop-api` and gives the TUI (`--user-home`) and Rune the same scratch HOME, so the footer shows `~/code/shop-api`. Old clips are kept in `clips/v1/` and `clips/v2_720/`; the pre-v3 versions of the 04/06/08 re-records are in `clips/v3_old/` (gitignored).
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
- TUI timeline mouse clicks need the card's first text row (clicking the blank gap between cards hits `Target::Timeline`, not `Target::Block`).
- `/learn`'s added-skills notice is a user-role message that starts a turn; do not send a follow-up prompt while that turn runs (it would trigger a second skill load).

## Model label

The scripted model is presented as `opencode/deepseek-v4.1-flash-1214` (`demo_core.py`: provider name, `model.last`, and an `opencode-go` entry in the providers fixture, which the Core's catalog maps to the "opencode" connection). All projects are named `shop-api` (`scenes.py`, last lines). Client labels that cannot be changed from here: the Settings > Providers row reads "OpenCode Go".

## 4K recording (v3)

Rune: `--size 1920x1080 --scale 2` (a real 1080p layout, sidebar the same pt width) = 3840x2160 @ 60. TUI: xterm.js DOM renderer (`canvas=0`, the canvas addon mis-scales at dpr 2), viewport 1920x1080 CSS px, `deviceScaleFactor 2`, font 16 = about 198x56 cells, screencast `maxWidth/Height` 3840x2160. Phone unchanged (430x932 @ 3x).
Encode: h264 High, level 5.2 (4K60 fits, no HEVC needed), `-preset medium -crf 16 -pix_fmt yuv420p`, 60 fps CFR. About 0.3-2.3 MB per clip. The 720p-layout clips are in `clips/v2_720/` (gitignored).
Point taps (ask, automation, comment toggle) are in 1920x1080 pt: re-derive them with `scripts/keys.py ... --size 1920x1080 --scale 2` if the layout changes. Scratch homes outside the repo (browser, worktree) get a copy of the repo `AGENTS.md` in the workspace so the context card does not print "AGENTS.md not found". The worktree scene uses `HOME=/private/tmp/h`, so the notice reads `/private/tmp/h/code/shop-api -> /private/tmp/h/code/shop-api-fix-retry-backoff` (the client prints absolute paths).
