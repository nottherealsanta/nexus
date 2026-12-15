# Nexus demo video: script (v7e: 85.36 s cut, no splash, 1.3× voice, trimmed)

Target: 1920×1080, 60 fps, ~1:25 (85.36 s). Same cut and scene order as v7d, shifted 4.0 s earlier by removing
the splash screen: scene 1 opens directly on the 3D screen at 0:00, already moving.
Never say "Rune": say terminal, desktop app, web app, phone app. Nexus runs **on your own machine** as a server;
never imply a cloud service.

Voice: jon-like (warm, brisk, dry), cheerful profile `jon_cheerful_v23` style, delivered at 1.3× speed. Each line
below is rendered **as its own file** (`audio/vo/<voice>/<id>.wav`) and placed on the timeline by the mix, so pauses
are real silence, not TTS pacing. Unchanged lines reuse their v2.3 recordings where possible.

## Voiceover lines (machine-readable)

Format: `- <id> | <pause before, s> | <text>`. The pause is measured from the end of the previous line in the same
scene (the first line of a scene: from the scene start). A pause ≥ 0.6 s marks a punchline beat. Scene timing in the
table below is a slot, not a hard cut: the mix may shift a scene's lines by up to ±0.5 s to land on the beat.

### 1 · Cold open (0:00–0:05.7)
- 01a | 0.2 | Nexus. A coding agent that runs on your machine, as a server.
- 01b | 0.3 | It works without you.

### 2 · One server, every client (0:05.7–0:19.2)
- 02a | 0.15 | Start in the terminal.
- 02b | 0.1 | Open the same session in the desktop app.
- 02c | 0.1 | Type in one, it shows up in the other.
- 02d | 1.3 | Close them both.
- 02e | 0.1 | The agent keeps going. It lives in the background, not in a window.
- 02f | 0.2 | Check in from your phone.

### 3 · Providers (0:19.2–0:26.2)
- 03a | 0.2 | Bring any provider. Claude, OpenAI, Gemini, or local models.
- 03b | 0.4 | Nexus has no favourites.

### 4 · Sub agents (0:26.2–0:37.7)
- 04b | 0.2 | A scout reads the code. Builder agents can work in parallel and can use separate worktrees.
- 04c | 0.2 | Change of plan? Message a sub agent mid-task.
- 04d | 0.15 | Continue it later. It remembers everything.

### 5 · Self-forking (0:37.7–0:43.4)
- 05a | 0.15 | When there are many paths, it can fork itself.
- 05b | 0.15 | Forks share the prompt cache, so it's cheap.

### 6 · Browser and page comments (0:43.4–0:50.9)
- 06a | 0.15 | It drives a real browser.
- 06b | 0.15 | See something off? Comment right on the page.
- 06c | 0.1 | The agent gets the element and a screenshot.

### 7 · MCP (0:50.9–0:55.7)
- 07a | 0.15 | Plug in any MCP server.
- 07b | 0.4 | More tools. Fewer tabs.

### 8 · Skills mid-session (0:55.7–1:00.3)
- 08a | 0.15 | Use /learn to add a skill, at any point in the session.
- 08b | 0.2 | No restart.

### 9 · Montage (1:00.3–1:14.6)
- 09a | 0.15 | A sandboxed Python kernel, on Monty.
- 09b | 0.1 | Firecrawl and browser use, built in.
- 09c | 0.1 | Stuck? It asks you.
- 09d | 0.1 | Automations on a schedule. Worktrees, managed.
- 09e | 0.1 | A Manager watches every session. The inspector shows what the model saw.

### 10 · Outro (1:14.6–1:25.4)
- 10a | 0.2 | One server, on your machine. Every client. Every model.
- 10b | 0.2 | Nexus.
- 10c | 0.3 | Go build something.
- 10d | 0.3 | Or let it.

## Shots

| # | Slot | Scene | Visuals (footage clips in `footage/clips/`) |
|---|------|-------|---------|
| 1 | 0:00–0:06 | Cold open | Opens directly on the 3D screen at 0:00, already moving: full-frame screen pushes/eases into the angled Nexus close framing. No splash, no flat cross-dissolve, no logo beat. |
| 2 | 0:06–0:19 | One server, every client | Diagram: Nexus on your machine → terminal, desktop app, phone app (caption "Runs on your machine. Clients are windows into it."). Same session in terminal and desktop app side by side, typing in one appears in the other. Both close; agent keeps working. Phone shows the same live state. |
| 3 | 0:19–0:26 | Providers | Model picker: Claude, OpenAI, Copilot (Gemini), Ollama; switch model mid-session. Opens on the whole screen, then moves to the close reading shot. Hold on the picker long enough to read. |
| 4 | 0:26–0:38 | Sub agents | Orchestrator spawns scout + 2 builders; show the context timeline, then click into a sub agent and show the sub agent's own timeline; message a working child (steer); continue an idle child. Opens on the whole screen, then moves in. |
| 5 | 0:38–0:43 | Self-forking | Session forks into three; cached-token indicator on each fork. Opens on the whole screen, then moves in. |
| 6 | 0:43–0:51 | Browser + comments | Agent drives the browser (navigate, click, screenshot); user comments on a page element; agent gets the element and a screenshot. Opens on the whole screen, then moves in. |
| 7 | 0:51–0:56 | MCP | MCP server connected; its tools appear and get called. Opens on the whole screen, then moves in. |
| 8 | 0:56–1:00 | Skills | `/learn` command in the session; skill added and loaded on the next turn. Opens on the whole screen, then moves in. |
| 9 | 1:00–1:15 | Montage | ~2.5 s per feature, one kinetic caption each, in VO order: `code` cell in the Monty kernel batching tool calls; Firecrawl scrape + browser use; ask card; automation; worktree create/switch; Manager dropdown; inspector. Alternates whole-screen and close shots; every shot is a continuous camera move with changing push/pull, drift and orbit direction across cuts. |
| 10 | 1:15–1:25 | Outro | Logo mark at ~1/10 frame width with the word **"nexus"** below it, pair re-centred. No URL, no install command. Holds 3.0 s after 10d as the music resolves into its real ending fade. |

Framing rules: reading shots stay readable at some point in the shot; scenes 3–8 open on the whole UI window
(whole screen visible above the caption band, gentle angle retained) before moving to their close reading shot.
The montage alternates whole-screen and close framings and never holds the camera still.
