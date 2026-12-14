# Nexus demo video: script (v2)

Target: 1920×1080, 60 fps, ≤ 2:30 (aim 2:27). Same cut and scene slots as v1 (the user liked the pacing); new jokes,
and **a real pause before every punchline**. Never say "Rune": say terminal, desktop app, web app, phone app.
Nexus runs **on your own laptop** as a server; never imply a cloud service.

Voice: jon-like (warm, brisk, dry). Each line below is rendered **as its own file** (`audio/vo/<voice>/<id>.wav`)
and placed on the timeline by the mix, so pauses are real silence, not TTS pacing.

## Voiceover lines (machine-readable)

Format: `- <id> | <pause before, s> | <text>`. The pause is measured from the end of the previous line in the same
scene (the first line of a scene: from the scene start). A pause ≥ 0.6 s marks a punchline beat. Scene timing in the
table below is a slot, not a hard cut: the mix may shift a scene's lines by up to ±0.5 s to land on the beat.

### 1 · Cold open (0:00–0:10)
- 01a | 0.6 | This is Nexus.
- 01b | 0.3 | A coding agent that runs as a server, on your own laptop.
- 01c | 0.3 | Close every window, and it keeps working.
- 01d | 0.8 | It doesn't need you. It's nothing personal.

### 2 · One server, every client (0:10–0:32)
- 02a | 0.4 | Start a session in the terminal.
- 02b | 0.3 | Open the same session in the desktop app.
- 02c | 0.3 | Type in one, and it shows up in the other. Live.
- 02d | 0.6 | Now close them both.
- 02e | 0.3 | The agent keeps going, because it lives on the server, not in the window.
- 02f | 0.5 | Check in from your phone.
- 02g | 0.8 | Yes, from bed. Nobody has to know.

### 3 · Providers (0:32–0:44)
- 03a | 0.3 | Bring any provider. Claude, OpenAI, Gemini, or local models with Ollama.
- 03b | 0.3 | Switch models in the middle of a session.
- 03c | 0.5 | Nexus doesn't play favourites.
- 03d | 0.7 | Publicly.

### 4 · Sub agents (0:44–1:06)
- 04a | 0.3 | Big task? Nexus delegates.
- 04b | 0.3 | A scout reads the code. Two builders work in parallel, each in its own worktree.
- 04c | 0.4 | Change of plan? Message a sub agent while it's working.
- 04d | 0.3 | Done? Continue it later, and it still knows everything it learned.
- 04e | 0.8 | Finally, a colleague who reads the whole thread.

### 5 · Self-forking (1:06–1:18)
- 05a | 0.3 | Not sure which approach wins? Nexus forks itself.
- 05b | 0.3 | Every fork shares the prompt cache, so three ideas cost about as much as one.
- 05c | 0.8 | Indecision has never been this affordable.

### 6 · Browser and page comments (1:18–1:34)
- 06a | 0.3 | Nexus drives a real browser. Clicks, forms, screenshots.
- 06b | 0.4 | See something off? Comment right on the page.
- 06c | 0.3 | The agent gets the element, the screenshot, and your note.
- 06d | 0.6 | Finally, a precise way to say:
- 06e | 0.7 | make it pop.

### 7 · MCP (1:34–1:42)
- 07a | 0.3 | Plug in any MCP server. GitHub, Linear, your database.
- 07b | 0.7 | More tools. Fewer tabs.

### 8 · Skills mid-session (1:42–1:54)
- 08a | 0.3 | Teach it a new skill while it's working.
- 08b | 0.3 | Drop in a skill file, and it uses it on the very next turn.
- 08c | 0.6 | No restart. No retraining.
- 08d | 0.7 | No team offsite.

### 9 · Montage (1:54–2:16)
- 09a | 0.3 | And there's more.
- 09b | 0.3 | A sandboxed Python kernel, built on Monty, that batches tool calls in one step.
- 09c | 0.3 | Firecrawl and browser use, built in.
- 09d | 0.3 | Stuck? It asks you.
- 09e | 0.3 | It runs automations on a schedule, and manages its own worktrees.
- 09f | 0.3 | The Manager keeps an eye on every session, and the inspector shows exactly what the model saw.
- 09g | 0.7 | Even the bad ideas.

### 10 · Outro (2:16–2:27)
- 10a | 0.4 | One server, on your laptop. Every client. Every model.
- 10b | 0.4 | Nexus.
- 10c | 0.8 | Go build something.
- 10d | 0.8 | Or let it.

## Shots

| # | Slot | Scene | Visuals (footage clips in `footage/clips/`) |
|---|------|-------|---------|
| 1 | 0:00–0:10 | Cold open | Black → Nexus mark built as a real logo beat (not a plain pull-back), rapid flashes of terminal and desktop frames on the beat. **No giant blurry "Nexus" overlay.** |
| 2 | 0:10–0:32 | One server, every client | Diagram: Nexus on your laptop → terminal, desktop app, phone app (caption "Runs on your laptop. Clients are windows into it."). Same session in terminal and desktop app side by side, typing in one appears in the other. Both close; agent keeps working. Phone shows the same live state. |
| 3 | 0:32–0:44 | Providers | Model picker: Claude, OpenAI, Copilot (Gemini models), Ollama; switch model mid-session. Hold on the picker long enough to read. |
| 4 | 0:44–1:06 | Sub agents | Orchestrator spawns scout + 2 builders; sidebar shows children working; message a working child (steer); continue an idle child. |
| 5 | 1:06–1:18 | Self-forking | Session forks into three; cached-token indicator on each fork. |
| 6 | 1:18–1:34 | Browser + comments | Agent drives the browser (navigate, click, screenshot); user comments on a page element; agent fixes it. Land 06e on the fixed element. |
| 7 | 1:34–1:42 | MCP | MCP server connected; its tools appear and get called. |
| 8 | 1:42–1:54 | Skills | SKILL.md dropped in mid-session; the agent loads it next turn. |
| 9 | 1:54–2:16 | Montage | ~2.5 s per feature, one kinetic caption each, in VO order: `code` cell in the Monty kernel batching tool calls; Firecrawl scrape + browser use; ask card; automation; worktree create/switch; Manager dropdown; inspector. Mermaid and terminal dock only if time allows. |
| 10 | 2:16–2:27 | Outro | Mark, `nexus.santa.build`, install command **large and readable**. |

Framing rules (from the v1 review): verify every camera target in 1080p stills; reading shots use `srcw` ≥ 1400,
yaw/pitch near 0, and no depth of field, bloom, grain or halation over text; no neon floor streaks over text.
