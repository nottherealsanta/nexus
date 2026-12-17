# Voice protocol

Connect to `ws://127.0.0.1:<port>/voice` with Origin `http://127.0.0.1:<port>` (localhost is also accepted). The server sends `ready` with output sample `rate` and boolean `trelis`. Input turns are binary little-endian u32 increasing turn ID followed by 0.1–16 seconds of mono 16 kHz float32. Output audio is binary u32 turn ID followed by mono PCM16 at `rate`.

JSON server messages have `type` and `turn`: `text` carries incremental `text`; `tool` carries `name` and `text`; `done` carries final `text`; `error` carries `text`; `barge` carries `reason`; `cancelled` acknowledges cancel. Send `heard` with `turn` only after playback, so the turn enters history; `cancel` interrupts generation, and `playback_stopped` disarms the detector.

Core may send `{"type":"status","text":"<digest>"}` on connection or whenever Nexus state changes; it has no turn ID. The server keeps only the latest string, truncates it to 600 characters, and snapshots it for subsequent turns. An empty string clears it. Manager-mode router and chat prompts receive the full digest as `Right now in Nexus:` only for a status or session question; otherwise the prompt gets only a one-line count (for example `2 sessions need you`). Demo mode ignores it. An in-flight turn keeps its original snapshot.

A silent, punctuation-only or filler-only transcript (`hmm`, `uh`, `um`, `oh`, `ah`, `mm`, `er`, repeated or combined) takes no action and speaks nothing: the server sends `done` with `text: ""` and no audio. The client plays no audio and sends no `heard`, so the turn does not enter history.

A local status reply emits `tool` with `name: "status_update"` and `text: "Checking"`, then speaks the digest verbatim; it sends no `delegate` or `action` message to Core.

During playback, binary barge frames consist of u32 `(turn | 1<<31)` and 320 16 kHz PCM16 samples. The first frame arms Trelis for the reply. Cancel, heard, and playback stop disarm it.

In manager mode, a validated request emits `delegate` with `turn` and ASR `heard`, then `tool` with name `ask_manager` and text `Asking the Manager`. Reply with JSON `speak` containing the same `turn` and a `text` string. The server speaks it and emits `done`. After 90 seconds (configurable via `LFM_DELEGATE_TIMEOUT`, in seconds) it speaks `The Manager didn't answer in time.` A new turn or cancel cancels the wait and acknowledges with `cancelled` for the interrupted turn. Demo mode does not use these messages.

Client `status` carries `text`, a short status digest (at most 600 characters) of what is going on in Nexus: the server keeps the latest one and puts it in the prompt so the voice can answer "What's up?" without a delegation. Core sends it on connect and again, at most every 2 seconds, when the text changed.

`POST /turn-check` takes `application/octet-stream` mono 16 kHz float32, 0.1–8 seconds, with the same Origin requirement. It returns `{ "finished": true|false }`; a busy detector returns 503.
