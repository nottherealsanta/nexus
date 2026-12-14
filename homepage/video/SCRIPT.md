# Nexus demo video: script (v1)

Target: 1920×1080, 60 fps, ≤ 2:30 (aim 2:25). Fast cuts (2–4 s per shot), screen footage of the real
TUI and Rune clients, punchy motion-graphics titles, energetic electronic music ducked under the voice.
Voice: Libra TTS, one consistent voice, brisk delivery. Jokes are dry, one-liners.

| # | Time | Scene | Visuals | Voiceover |
|---|------|-------|---------|-----------|
| 1 | 0:00–0:10 | Cold open | Black → Nexus mark; rapid flashes of TUI and Rune frames on the beat | "This is Nexus. A coding agent that runs as a server, right on your laptop. Clients come and go. The work keeps going. Unlike you after lunch." |
| 2 | 0:10–0:32 | One Core, every client | Diagram: Nexus Core on your laptop → terminal (TUI), desktop app, phone app connect to it (caption: "Runs on your laptop. Clients are just windows into it."). Same session open in TUI and Rune side by side, typing in one appears in the other. Both clients close; agent keeps working. Phone shows same live state. | "Start a session in the terminal. Open the same session in Rune. Type in one, it shows up in the other. Live. Close both. The agent keeps working, because it runs in the Core. Pick it up on your phone, from the couch. It's not stalking you. It's sync." |
| 3 | 0:32–0:44 | Providers | Provider connect flow / model picker: Claude, OpenAI, Gemini, local models; switch model mid-session | "Connect any provider. Claude, OpenAI, Gemini, local models. Switch mid-session. Nexus is model-agnostic. And emotionally available." |
| 4 | 0:44–1:06 | Sub agents | Orchestrator spawns scout + build children; sidebar shows children working; user/orchestrator messages a working child (steer); an idle child is continued | "Big task? Nexus delegates. A scout reads the code. Builders work in parallel, each in its own worktree. Change of plan? Message a sub agent mid-flight. When it's done, continue it later. It remembers everything. Unlike your last standup." |
| 5 | 1:06–1:18 | Self-forking | Session forks into three branches; cache-hit / cached-token indicator | "Not sure which approach wins? Fork the session. Every fork shares the cached prefix, so exploring three ideas costs about as much as one. Parallel universes, at cache prices." |
| 6 | 1:18–1:34 | Browser + comments | Agent drives a browser (navigate, click, screenshot); user comments on a page element; agent fixes it | "Nexus drives a real browser. Clicks, forms, screenshots. See something off? Comment right on the page. The agent gets the element, the screenshot, and your opinion. Mostly the opinion." |
| 7 | 1:34–1:42 | MCP | Connecting an MCP server; its tools appear | "Plug in MCP servers in seconds. GitHub, Linear, your database. More tools, fewer tabs." |
| 8 | 1:42–1:54 | Skills mid-session | A skill file is added while a session runs; the agent uses it next turn | "Teach it a new skill while the session is running. Drop in a skill file, and the agent picks it up on the next turn. No restart. No retraining. No pep talk." |
| 9 | 1:54–2:14 | Montage | Rapid-fire montage, 1.5–2 s per feature with a kinetic caption each: built-in sandboxed Python kernel (Monty) running a `code` cell that batches tool calls; built-in Firecrawl (scrape/crawl) and browser use; agent asking the user a question (ask card); automations; automatic worktree management (worktree create/switch); Manager dropdown; voice; inspector; mermaid diagram; terminal dock | "And there's more. A sandboxed Python kernel in every session, built on Monty. Firecrawl and browser use, built in. It asks you when it's stuck, runs automations on a schedule, and manages its own worktrees. Everything the model sees, you see." |
| 10 | 2:14–2:25 | Outro | Mark, `nexus.santa.build`, install command | "One Core. Every client. Every model. Nexus. Go build something. Or let it." |

VO lines are split per scene into `audio/vo/NN.wav` so the edit can place each line at its scene start.
