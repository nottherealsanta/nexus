# Nexus demo video: script (v3.0: 90 s cut, splash opening, 1.3× voice)

Target: 1920×1080, 60 fps, ~1:30 (85–95 s). Same cut and scene order as v2.3, tightened for 90 s, with a
splash-screen opening (0:00–0:04, music only, no VO); scene 1 starts as the curtain wipes left to right into the app.
Never say "Rune": say terminal, desktop app, web app, phone app. Nexus runs **on your own machine** as a server;
never imply a cloud service.

Voice: jon-like (warm, brisk, dry), cheerful profile `jon_cheerful_v23` style, delivered at 1.3× speed. Each line
below is rendered **as its own file** (`audio/vo/<voice>/<id>.wav`) and placed on the timeline by the mix, so pauses
are real silence, not TTS pacing. Unchanged lines reuse their v2.3 recordings where possible.

## Voiceover lines (machine-readable)

Format: `- <id> | <pause before, s> | <text>`. The pause is measured from the end of the previous line in the same
scene (the first line of a scene: from the scene start). A pause ≥ 0.6 s marks a punchline beat. Scene timing in the
table below is a slot, not a hard cut: the mix may shift a scene's lines by up to ±0.5 s to land on the beat.

### 0 · Splash (0:00–0:04)
No voiceover: music only. Nexus splash-screen animation: logo, particles, light sweep, flash, then a curtain wipes
left to right into the app.

### 1 · Cold open (0:04–0:10)
- 01a | 0.2 | Nexus. A coding agent that runs on your machine, as a server.
- 01b | 0.3 | It works without you.

### 2 · One server, every client (0:10–0:23)
- 02a | 0.15 | Start in the terminal.
- 02b | 0.1 | Open the same session in the desktop app.
- 02c | 0.1 | Type in one, it shows up in the other.
- 02d | 0.3 | Close them both.
- 02e | 0.1 | The agent keeps going. It lives on the server, not in the window.
- 02f | 0.2 | Check in from your phone.

### 3 · Providers (0:23–0:30)
- 03a | 0.2 | Bring any provider. Claude, OpenAI, Gemini, or local models.
- 03b | 0.4 | Nexus has no favourites.

### 4 · Sub agents (0:30–0:42)
- 04b | 0.2 | A scout reads the code. Two builders work in parallel, each in its own worktree.
- 04c | 0.2 | Change of plan? Message a sub agent mid-task.
- 04d | 0.15 | Continue it later. It remembers everything.

### 5 · Self-forking (0:42–0:47)
- 05a | 0.15 | When there are many paths, it can fork itself.
- 05b | 0.15 | Forks share the prompt cache, so it's cheap.

### 6 · Browser and page comments (0:47–0:59)
- 06a | 0.15 | It drives a real browser.
- 06b | 0.15 | See something off? Comment right on the page.
- 06c | 0.1 | The agent gets the element and a screenshot.
- 06d | 0.35 | Finally, a precise way to say:
- 06e | 0.4 | make it pop.

### 7 · MCP (0:59–1:04)
- 07a | 0.15 | Plug in any MCP server.
- 07b | 0.4 | More tools. Fewer tabs.

### 8 · Skills mid-session (1:04–1:09)
- 08a | 0.15 | Use /learn to add a skill, at any point in the session.
- 08b | 0.2 | No restart. No retraining.

### 9 · Montage (1:09–1:24)
- 09a | 0.15 | A sandboxed Python kernel, on Monty.
- 09b | 0.1 | Firecrawl and browser use, built in.
- 09c | 0.1 | Stuck? It asks you.
- 09d | 0.1 | Automations on a schedule. Worktrees, managed.
- 09e | 0.1 | A Manager watches every session. The inspector shows what the model saw.

### 10 · Outro (1:24–1:32)
- 10a | 0.2 | One server, on your machine. Every client. Every model.
- 10b | 0.2 | Nexus.
- 10c | 0.3 | Go build something.
- 10d | 0.3 | Or let it.

## Shots

| # | Slot | Scene | Visuals (footage clips in `footage/clips/`) |
|---|------|-------|---------|
| 0 | 0:00–0:04 | Splash | Nexus splash-screen animation: logo, particles, light sweep, flash, then curtain wipes left to right into the app. Music only, no VO. |
| 1 | 0:04–0:10 | Cold open | Curtain reveals the app; Nexus mark built as a real logo beat (not a plain pull-back), rapid flashes of terminal and desktop frames on the beat. **No giant blurry "Nexus" overlay.** |
| 2 | 0:10–0:23 | One server, every client | Diagram: Nexus on your machine → terminal, desktop app, phone app (caption "Runs on your machine. Clients are windows into it."). Same session in terminal and desktop app side by side, typing in one appears in the other. Both close; agent keeps working. Phone shows the same live state. |
| 3 | 0:23–0:30 | Providers | Model picker: Claude, OpenAI, Copilot (Gemini models), Ollama; switch model mid-session. Hold on the picker long enough to read. |
| 4 | 0:30–0:42 | Sub agents | Orchestrator spawns scout + 2 builders; show the context timeline, then click into a sub agent and show the sub agent's own timeline; message a working child (steer); continue an idle child. |
| 5 | 0:42–0:47 | Self-forking | Session forks into three; cached-token indicator on each fork. |
| 6 | 0:47–0:59 | Browser + comments | Agent drives the browser (navigate, click, screenshot); user comments on a page element; agent fixes it. Land 06e on the fixed element. |
| 7 | 0:59–1:04 | MCP | MCP server connected; its tools appear and get called. |
| 8 | 1:04–1:09 | Skills | `/learn` command in the session; skill added and loaded on the next turn. |
| 9 | 1:09–1:24 | Montage | ~2.5 s per feature, one kinetic caption each, in VO order: `code` cell in the Monty kernel batching tool calls; Firecrawl scrape + browser use; ask card; automation; worktree create/switch; Manager dropdown; inspector. Mermaid and terminal dock only if time allows. |
| 10 | 1:24–1:32 | Outro | Logo mark on top, the word **"nexus"** in OpenMono below it. No URL, no install command. |

Framing rules (from the v1 review): verify every camera target in 1080p stills; reading shots use `srcw` ≥ 1400,
yaw/pitch near 0, and no depth of field, bloom, grain or halation over text; no neon floor streaks over text.
