# Voice protocol

Connect to `ws://127.0.0.1:<port>/voice` with Origin `http://127.0.0.1:<port>` (localhost is also accepted). The server sends `ready` with output sample `rate` and boolean `trelis`. Input turns are binary little-endian u32 increasing turn ID followed by 0.1–16 seconds of mono 16 kHz float32. Output audio is binary u32 turn ID followed by mono PCM16 at `rate`.

JSON server messages have `type` and `turn`: `text` carries incremental `text`; `tool` carries `name` and `text`; `done` carries final `text`; `error` carries `text`; `barge` carries `reason`; `cancelled` acknowledges cancel. Send `heard` with `turn` only after playback, so the turn enters history; `cancel` interrupts generation, and `playback_stopped` disarms the detector.

Core may send `{"type":"status","text":"<digest>"}` on connection or whenever Nexus state changes; it has no turn ID. The server keeps only the latest string, truncates it to 600 characters, and snapshots it for subsequent turns. An empty string clears it. Manager-mode router and chat prompts receive it as `Right now in Nexus:`; demo mode ignores it. An in-flight turn keeps its original snapshot.

A local status reply emits `tool` with `name: "status_update"` and `text: "Checking"`, then speaks the digest verbatim; it sends no `delegate` or `action` message to Core.

During playback, binary barge frames consist of u32 `(turn | 1<<31)` and 320 16 kHz PCM16 samples. The first frame arms Trelis for the reply. Cancel, heard, and playback stop disarm it.

In manager mode, a validated request emits `delegate` with `turn` and ASR `heard`, then `tool` with name `ask_manager` and text `Asking the Manager`. Reply with JSON `speak` containing the same `turn` and a `text` string. The server speaks it and emits `done`. After 90 seconds (configurable via `LFM_DELEGATE_TIMEOUT`, in seconds) it speaks `The Manager didn't answer in time.` A new turn or cancel cancels the wait and acknowledges with `cancelled` for the interrupted turn. Demo mode does not use these messages.

Core may send `{"type":"menu","version":"m_<hex>","lines":[{"n":1,"text":"...","kind":"act|luna|status|chat"}, ...]}` on connect and whenever it changes (the same moments as `status`; no turn ID). The server keeps the latest menu per connection and snapshots it per turn. With a menu, manager mode routes by asking the model for one line number (no tools; unparseable or out of range means the `something else` luna line) instead of the tool-calling router. `chat` chats locally and `status` speaks the digest locally. An `act` or `luna` pick runs ASR; if the transcript is only social words or filler the server chats instead, otherwise it emits `delegate` with `turn`, `heard` (the ASR transcript, never model text) and `choice` `{"version":"m_..","n":<int>}`, followed by the usual `tool` event; Core answers with `speak` as above. Without a menu the tool-calling router is used unchanged.

Client `status` carries `text`, a short status digest (at most 600 characters) of what is going on in Nexus: the server keeps the latest one and puts it in the prompt so the voice can answer "What's up?" without a delegation. Core sends it on connect and again, at most every 2 seconds, when the text changed.

`POST /turn-check` takes `application/octet-stream` mono 16 kHz float32, 0.1–8 seconds, with the same Origin requirement. It returns `{ "finished": true|false }`; a busy detector returns 503.
