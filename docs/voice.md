# Voice

Manager conversation is separate from dictation, recording and general synthesis. Choose self-hosted AmphionLive or GPT-Live in [Manager settings](manager.md#choose-a-voice-backend).

Rune's standalone recorder (2026-12-05): desktop native capture through `rune-media`, a continuous 16 kHz
resampler, a durable Rune-owned `nexus-recorder-spool`, sequential lease/chunk/heartbeat/stop transport, pending-create
and spool recovery, and the modal/header statuses. Browser capture uses `getUserMedia` + Web Audio and stores pending
chunks, create intents and recovery capabilities in the NSH-compatible IndexedDB spool. Rune requires Web Locks for
cross-tab safety; browser storage is best-effort and may be evicted. See [plan 54](../plans/complete/54-standalone-recorder.md).
Synthetic capture, the transport against a scratch Core, spool recovery after restart and the unavailable-STT path
are tested; a real microphone and a real local STT model remain unverified.

Adapted from old Nexus `docs/voice.md`. Models come from the standard Hugging Face
cache (`$HF_HUB_CACHE`, `$HF_HOME/hub`, `$XDG_CACHE_HOME/huggingface/hub`, then
`~/.cache/huggingface/hub`). Nexus keeps no copy of its own. The runtime is the
optional extra: `nexus voice init` installs the packages the platform needs
(Cohere through MLX `mlx-audio` on Apple silicon, Moondream Photon through
`moondream`, PyTorch, numpy, Hugging Face Hub and ptts).

Defaults, changeable in `config.toml`: `[voice] stt_model` is
`mlx-community/cohere-transcribe-2.0-nano-8bit` on macOS arm64 and
`moondream/parakeet-redux` on other supported platforms (Linux x86-64/aarch64);
`[speech] tts_model = "gradium/phonon-40m-en"`.

The default STT model on Apple silicon is Cohere Transcribe 2 Nano (MLX 8-bit,
568 MB including its configs, tokenizers and weights), loaded through
`mlx-audio` at a pinned Git commit. The fallback engine is Moondream's packed
ternary Parakeet Redux checkpoint (177.8 MB of weights, 179 MB including its
config, tokenizer and ternary manifest). Photon reads the base-3 packed
checkpoint; the CPU and Metal paths keep the packed codes, and CUDA uses
Kestrel's resident dense form. Nexus does not decode a custom weight container
or build a f32 Transformers model. An explicit
`stt_model = "moondream/parakeet-redux"` on a Mac keeps working through Photon.

## Status

`GET /api/voice` returns `{stt, tts}`, each `{state, repo, revision, cache_path,
size, error}`. `state` is `unsupported`, `runtime_missing`, `absent`,
`downloading`, `ready`, `loaded` or `error`. It never loads a model or downloads
(`nexus/voice/hf_cache.py`, `nexus/voice/status.py`). Every STT model uses one
pinned snapshot:

- `mlx-community/cohere-transcribe-2.0-nano-8bit` at revision
  `a672c2ff33b580749bd81473b4526a1a0b021e9f`, with every tree file except
  `README.md` and `.gitattributes` (11 files, 568,348,043 bytes);
- `moondream/parakeet-redux` at revision
  `2bf128600aac4b16946f7ed8372e56117fe5e23b`, with `model.safetensors`,
  `config.json`, `ternary.json` and `tokenizer.json`.

The manifest sizes and SHA-256 hashes are checked before a download is reported
as ready. For an absent pinned model `size` is the expected download size, so
consent dialogs show the real figure. The selected engine's runtime modules are
checked: `mlx_audio`, `mlx`, `numpy` and `huggingface_hub` for Cohere;
`moondream`, `kestrel`, `kestrel_native`, `kestrel_kernels`, `torch`, `numpy`
and `huggingface_hub` for Parakeet. For Parakeet the installed runtime must also
be exactly `moondream 2.6.1` with `kestrel 0.9.1`; any other version is reported
as `runtime_missing` with a reinstall message.

Cohere inference is supported on macOS on Apple silicon. Setting it on any other
platform reports `unsupported` with a message to use
`moondream/parakeet-redux`. Parakeet STT inference is supported on macOS 14 or
newer on Apple silicon (the locked PyTorch 2.14 wheel is macOS 14+), and on
glibc Linux x86-64 (glibc 2.28 or newer) and aarch64 (glibc 2.34 or newer). The
native Kestrel and PyTorch wheels have CPython 3.14 builds for those platforms.
The Cohere weights are Apache-2.0; the Parakeet weights are CC-BY-4.0. The
Photon runtime is installed separately from PyPI; at the version examined, its
`kestrel-kernels` dependency is proprietary M87 Labs software and Kestrel
enables basic usage telemetry by default. Nexus does not redistribute the
runtime. Review those terms before enabling the voice extra; see
`nexus-core/nexus/voice/NOTICE`.

On Apple silicon, the voice extra restricts PyTorch to below 2.15: the current
Kestrel Metal extension does not include a library for 2.15. Status reports an
incompatible installed version as `runtime_missing`; rerun `nexus voice init`
after updating Nexus and restart the daemon to repair an existing environment.

## Speech to text

`POST /api/voice/transcribe` takes a raw WAV body (not JSON): mono, 16 kHz,
PCM16, 0.2 seconds–60 minutes. It returns `{text}`. The transcript is only a response;
Core never adds it to a prompt or sends it to a model. The client can place it
in the editable composer. `?partial=1` requests a live preview; if any inference
is already running, Core immediately returns 409 `{error, code: "voice_busy"}`
instead of queuing the preview. Invalid WAVs return a 4xx JSON `{error, code}`.

Recordings longer than 60 seconds are transcribed in consecutive windows, cut near quiet
audio and joined in order. Core caches window transcripts in memory so live previews and
the final request can reuse unchanged audio; the cache is bounded and does not survive restart.

Composer dictation shows a static **Listening…** placeholder in an empty draft before live words arrive;
starting dictation focuses the composer so typing can take over. The recording controls continue to indicate capture when the draft or preview has text. Both clients request a partial
transcript about every 0.4 s of new audio and show its words plainly at the cursor where
recording began. The preview is transient: editing, copying and sending use the real
draft. On stop the final transcript replaces the preview and is committed into the draft.
In Rune, the composer switches from Interrupt to Send as soon as dictation starts, or when the draft has
text or an attachment. Sending during capture waits for the final transcript before delivering the message.

The Nexus Browser extension captures its own audio and uses the extension-only `/api/browser/ext/transcribe` route; Core returns the transcript without posting a comment. At Nexus Browser launch, Core grants microphone access to that extension's origin in the browser profile, not to web origins.

`POST /api/voice/stt/download` explicitly starts the pinned Hugging Face
download and returns 202. `nexus voice init` can also download the model; a status check or
transcription never downloads missing weights. Progress is published as the
global `voice.progress` event with `model: "stt"`, `state`, `bytes_done`,
`bytes_total` and `error`. Core verifies every manifest size and hash before
reporting `ready`. The worker writes to the standard HF cache, not a Nexus model
directory.

No STT runtime is imported or started at daemon startup.
`POST /api/voice/stt/prepare` starts the selected engine from the verified local
snapshot before capture; transcription also starts it on demand. STT runs in one
isolated child process (`nexus/voice/worker.py`) so the daemon's environment is
never changed:

- The model id selects the engine and is passed to the worker with the verified
  local snapshot path; no remote repo resolution is intended. Cohere loads the
  snapshot directory with `mlx_audio.stt.load` and calls `generate` with a
  float32 16 kHz array and `language="en"`. Parakeet gives Photon an owned
  directory of symlinks, so Kestrel takes its local checkpoint branch; the
  snapshot is authoritative for the checkpoint, tokenizer and ternary manifest.
  A missing or deleted cache fails as a missing file instead of an implicit
  `snapshot_download`.
- For Photon, Kestrel's telemetry reporter is replaced by a no-op and its Hugging
  Face config probe is disabled. A process-local Python socket guard, best
  effort and not an OS sandbox, rejects non-loopback DNS lookups and connections
  made through Python's socket module. Native runtime libraries can bypass it;
  the pinned versions, offline environment and local snapshot are the primary
  guarantees.
- The reviewed Parakeet runtime is exactly `moondream 2.6.1` with
  `kestrel 0.9.1`. The worker checks the installed distributions and fails closed
  on any other version instead of silently applying the private telemetry/probe
  shims to an unreviewed release. Cohere uses `mlx-audio` from the pinned Git
  commit (`mlx-audio 0.6.12`, `mlx 0.32.5`).
- The verified sizes and SHA-256 hashes are checked by Core before the worker
  starts. A missing or corrupt snapshot fails closed. No engine silently switches
  to another model on a load error.

Inference is serialized on the single worker. Internal recorder-window jobs share that worker:
interactive requests have priority, pending recorder previews are replaceable, and recorder finals
have bounded admission with retryable backpressure. The recorder scheduler shares this worker and
persists final transcript revisions separately from live-only segment events. Recorder capture and
transcription are independently managed; real-audio performance remains unverified.
After an idle hour the worker is stopped and its memory released; the next request starts a new one from the
cache. Errors include 409 `voice_busy`/`voice_model_not_cached` and 422
`voice_dependency_missing`/`voice_model_invalid`/`voice_load_failed`.

### Migrating from Underdog Bark

Older configuration files may still say
`[voice] stt_model = "ConwayResearch/Underdog-Bark-3.0-Clean"`. That engine is
no longer supported. `GET /api/voice`, `nexus voice status` and dictation report
an explicit message asking you to set `[voice] stt_model =
"mlx-community/cohere-transcribe-2.0-nano-8bit"` on Apple silicon or
`"moondream/parakeet-redux"` elsewhere in `config.toml` and download the new
model. Nexus does not rewrite the setting automatically and does not delete the
cached Bark files as part of the migration. An explicit Remove action in
Settings still deletes only the configured repository after its own
confirmation.

## Speech

`POST /api/voice/speak {stream_id, text}` speaks one Manager sentence (holder only, masked, 1200 characters at most; [api.md](api.md#the-manager)). `POST /api/voice/speak {session_id}` reads the final text of the session's latest
completed turn (thinking and tool calls are never spoken) and streams `audio/wav`
(mono PCM16; the header sizes are `0xFFFFFFFF` because the length is not known).
The client plays it. The daemon runs a warm `ptts` worker in a child process,
offline (`HF_HUB_OFFLINE=1`), unloaded after 10 idle minutes. Errors are JSON
`{error, code}`: 409 `speech_busy`/`speech_turn_active`, 404 `speech_no_answer`,
422 for the rest (`speech_model_not_cached`, `speech_dependency_missing`, …).
`POST /api/voice/speak/stop` stops the current answer; the worker stays loaded.
While any wake listener lease is held, Core holds the speech worker and model warm (a tiny
discarded synth on lease acquire suspends the 10-minute idle unload) and also prepares the shared
STT worker and warms the cascade LLM endpoint (mlx: a bounded tiny request), so the wake acknowledgement
and first cascade turn start with minimal latency; on the last release or expiry the normal idle timer
resumes.

The voice is `[speech] voice` ([config.md](config.md)); each request names it, so changing it needs no restart.
`POST /api/voice/speak {preview: true}` speaks one of a few made-up sentences in the chosen voice (no session or
stream needed). Settings → Voice and speech has the **Assistant voice** choice (`dictation.tts_voice`) and a
**Test the assistant voice** button (`dictation.tts_test`, command `voice.test_tts`) in the TUI and Rune; pressing it
while the sentence plays stops it. A voice that cannot be fetched answers 422 `speech_voice_unavailable`.

## Wake word

Core coordinates one offline wake-word listener across the TUI and Rune desktop. This section is
the Core side only: listening on the microphone and the client UI (Settings, header indicator,
starting the Manager voice call on detection) land separately. Core never receives wake audio;
state here is in memory and does not survive a daemon restart.

One client holds the wake listener at a time, bound to its connected event stream and a bearer
token that Core stores only as a SHA-256 hash (never in a GET or event).
`POST /api/wake/listener {client_id, stream_id}` acquires it and returns `{token,
lease_seconds, heartbeat_seconds}`: a 20 s lease with a nominal 5 s heartbeat. The latest acquire
wins and takes the lease over from any current holder, so clients call it when they gain focus
with listening enabled. `POST /api/wake/listener/heartbeat {token}` renews it; `POST
/api/wake/listener/release {token}` releases it (idempotent). Expiry releases it; when the bound
event stream detaches, the recorder's 20 s rebind grace applies before it expires, and the
reconnecting client acquires again on its new stream. `GET /api/wake/listener` returns the public
state `{holder_client_id, since}` for newly connected clients.

Every change (acquire, takeover, release, expiry) publishes the global live-only `wake.listener`
`{holder_client_id, since}`. A client that is no longer the holder stops listening and shows
that listening is active elsewhere. `POST /api/wake {token, phrase, score, at}` accepts a
detection only from the current holder (`phrase` is `nexus` or `hey_nexus`, `score` 0–1, `at`
the client timestamp), returns `202` and publishes the global live-only `wake.detected`
`{client_id, phrase, score, at}`; a non-holder or expired token is 409 and a bad body is 400.
Logs carry phrase, score and timing only.

`POST /api/wake/acknowledge` plays the local spoken acknowledgement for a detection. The body
may be `{}`; if it carries `token`, the token must be the current wake listener holder (a wrong,
expired or stale token is `409 not_holder`, a malformed token is `400`). Core picks a phrase
from `[wake] acknowledgements` ([config.md](config.md#wake-settings)), avoiding the previous
phrase when more than one is configured, and streams TTS exactly like `POST /api/voice/speak`:
`audio/wav`, mono PCM16, unknown-length header, `200`, plus the chosen phrase in the
`X-Nexus-Ack-Text` response header. An empty phrase list or unavailable TTS returns `204`.
The acknowledgement is a local UI sound: it never enters the Manager or model context, the
timeline or the event log. While a wake listener lease is held the speech worker and model stay
warm, so the first frame arrives without loading the model first.

Core also keeps the global "a client is playing Nexus speech" state clients use to pause
listening. `POST /api/voice/playback {client_id, stream_id, playing}` sets that stream's state
and returns `{playing, client_ids}` (`playing` is true if any client is playing; `client_ids` is
the sorted list of playing client labels), publishing the global live-only `voice.playback`
event on change. `GET /api/voice/playback` returns the current state for newly connected
clients. A client's playing state is cleared when its stream detaches or expires. The full
route and event contract is in [api.md](api.md#wake-word-and-speech-playback).

## Notification sounds

Both clients play two generated cues, best effort through the default audio
device: a single note when a session finishes, and a higher two-note cue
when a session waits for an approval or an answer. The finished cue follows the
root agent's own turn: sub-agent completions and synthetic parent-idle events do not sound it,
and the root can finish while sub-agents are still running. Replayed events, snapshots
and services without an output device stay silent. `NEXUS_COMPLETION_SOUNDS=off`
(also `0` or `false`) disables both cues. Settings › Notifications › Notification
sounds is the per-client switch; it is on by default. General sessions never sound either
cue or send a system, terminal or push notification: a session whose root has `kind` `manager` or `chat`, which
covers General agents' conversations, their subagents, WhatsApp chats and routine runs. A routine's message is
still kept as a notice in the app. A reminder has no session, so it keeps its notification and cue. The TUI plays them through
`rodio` in `nexus-tui/src/dictation.rs`; NSH uses Web Audio oscillators in
`nexus-nsh/src/cues.ts`.

## Dictation keyboard behavior

Once speech recognition is ready, Rune and the TUI play the short start chime before opening the
microphone, so the live transcript doesn't pick up the chime. If audio output is unavailable,
dictation still starts without it.

In Rune, leaving the composer (switching session, New session, closing its tab, or Back and tab changes on the phone) stops
recording. The transcript goes, unsent, to the draft or question answer where dictation started.

In both desktop clients, a keypress in the composer stops active dictation and leaves the
transcript in the editable draft. This includes navigation keys that don't change
the text. Typed text still applies. Esc cancels dictation: the microphone stops and
the live and final transcript are discarded, while text the user typed before or
during dictation stays (also while a final transcript is still pending). Enter finishes
transcription and sends the final transcript, just like the **Send** button. A keypress
keeps the latest live preview, or uses the final transcript if no preview has
arrived yet. Pasting text also takes over from dictation. Use **Stop** to keep the final
transcript as a draft.

### Option key

In the TUI and Rune, either Option key pressed on its own is the dictation key
(Settings › Dictation › **Option key dictation**, on by default):

- **Double-tap** (two taps under 300 ms each, the second within 400 ms of the first)
  toggles dictation like `voice.dictate`.
- **Hold** (300 ms with no other key) is push-to-talk, the quick-edit dictation: the
  words land at the cursor without the voice-transcript note, and letting go stops and
  keeps them. Another key pressed during the hold cancels that dictation and acts as an
  Option chord.
- Option with any other key is never dictation.

The TUI sees a bare Option key only through the kitty keyboard protocol (Ghostty, kitty,
WezTerm, iTerm2); other terminals keep Ctrl+D and Ctrl+X V. To see it, the TUI asks those
terminals for kitty flags 1|2|4|8 (all keys as escape codes, event types, alternate keys).
crossterm cannot request or read the associated-text field (flag 16), so in those terminals
Option-composed characters (⌥e → é), dead keys and most IME text are lost while the setting is
on; the user accepted this (2026-12-08). Turning **Option key dictation** off restores the
previous terminal mode. The Ctrl+Space hold was removed (2026-12-08).

## Transcript provenance

When Nexus inserts a nonempty final dictation result, both clients prepend
`[ transcribed voice ]` to the draft, once per message, if the
recording that produced that final transcript lasted at least 10 seconds. Shorter
recordings insert their words as ordinary text with no note; the note is
prepended when a later recording in the same draft reaches the threshold. The
note is visible and editable in the composer and remains ordinary message text
in the context timeline and the model's input. It covers mixed typed/dictated
messages too; empty, cancelled and failed transcriptions do not add it. Sending,
queueing, retrying and recalling the message preserve the same note, without
hidden model-only instructions. Clearing the draft clears the note. The threshold
is `VOICE_TRANSCRIPT_NOTICE_MIN_SECONDS` in each client (`dictation-logic.ts` in
NSH, `composer.rs` in the TUI) and is shared with the tests through
`interface/scenarios/voice-transcript.json`.

OS keyboard dictation usually arrives as ordinary text with no provenance flag,
so Nexus cannot automatically identify it. Users can add the same note manually.

## Standalone recorder

The standalone recorder is a desktop and web feature of the TUI and NSH, separate
from dictation and from the Manager. The phone shell has no recorder entry or
modal, and the recorder commands are desktop-only; the iOS native capture module
reports itself unavailable. The header entry (`Record`, or the active capture's
label) sits right of Notifications and Manager, against the right sidebar toggle, and works with Manager disabled and
with no notifications. Opening it (with no capture active) shows the Recordings
library: recent recordings newest first (title or date, date · duration), and a
red round `New recording` control at the bottom. Hovering or selecting a row
reveals delete (confirmed) and a `⋯` menu: Copy transcript, Rename
(`PATCH /api/recordings/{id}`), Export audio and Export transcript (saved to
`~/Downloads` with ` (2)`-style collision names on native clients, a browser
download on web; unavailable on iOS). Opening a recording shows its detail page:
`←` back and the name, a thin waveform of the whole recording
(`GET /api/recordings/{id}/peaks`) that seeks on click and drag, play/pause with
`m:ss / m:ss` (audio from `audio.wav`, only once the recording is sealed), and
the transcript, whose segment under the playhead is highlighted and kept in view
(auto-follow pauses for about 3 s after a manual scroll; clicking a segment
seeks). Highlighting is per segment: the transcript has no word timings. Space
toggles playback and ←/→ seek 5 s; Esc returns to the list, and Esc on the list
closes. Opening never opens the microphone, starts a capture or starts the
Manager. Capture begins only on `New recording`, which shows the live view below;
stopping returns to the library. The TUI draws the waveform with block
characters and plays through its rodio output.

The modal keeps three independent statuses: capture (`Recording · 12:34`, then
`Stopping`/`Stopped`/`Interrupted`), audio (`Saved to Core through …`, with
pending audio or gaps reported separately) and transcription (`Preparing`,
`Live`, `Catching up · Ns behind`, `Complete`, `Unavailable` or failed parts). It
shows the microphone and the Core destination, a level meter while capturing,
and the transcript with a replaceable provisional tail. Esc and `Minimize`
minimize without stopping; `Stop` releases the microphone first and then drains
the last audio. Auto-follow happens only while the reader is at the bottom;
otherwise `Jump to live` appears. `Copy transcript` is the only export in the
clients.

Audio is stored in the configured Core's Nexus home under
`recordings/<opaque-id>/`, never in the workspace, session log or model cache.
With a remote Core the audio goes to that Core's home; NSH shows the Core host in
the destination row (loopback reads `this computer`) and never uploads to another
service. The clients deliberately offer no Save As or browser download: the
recording stays in Core's Nexus home until the user deletes it. Deletion is
explicit and confirmed and also removes its transcript; recordings do not expire
automatically. A create that never received audio is kept as an empty recording
until it is explicitly deleted. Audio and transcripts are never inserted into a
session or model prompt by the recorder; a durable transcript belongs only to
the recording (`recordings/<id>/transcript/log.jsonl`), while live transcript
revisions travel as live-only events and are not replayed after a reconnect.

Each client has one microphone owner shared by dictation, the Manager's live call
and the recorder, so two features cannot open the device at once. Core allows
one active capture across clients: another client can view it (`REC elsewhere`)
but cannot use that client's microphone, and only the owner may upload or stop.
The owner heartbeats its lease (nominally every 5 seconds; expiry after 20) and
stops capture when the lease or event stream is lost. A headset or device
failure, callback overflow or storage failure also stops capture and is reported
as a gap rather than hidden.

Capture is mono 16 kHz PCM16 in roughly one-second chunks (at most 64 000 bytes),
with a 30-second bounded client spool; only Core-acknowledged audio is labelled
saved. Transcription runs independently of capture through the shared voice
worker: the scheduler closes energy-VAD utterances, uses bounded windows (up to
10 seconds, with a short overlap), drops stale previews, and persists final
revisions while provisional text stays live-only. Positions are integer sample
offsets, not word timestamps, and `Catching up` lag comes from processed audio
offsets. These are implementation defaults, not a measured latency guarantee.

After a client crash, reload, stream loss or lease expiry, the recording becomes
`Interrupted`; Nexus never restarts the microphone by itself. `Recover unsaved
audio` may upload only audio already present in the client's local spool (the
TUI's or native Rune's `<client Nexus home>/recorder-spool/`, or the shared web IndexedDB spool)
up to the sealed final sample count. Missing ranges stay visible, are never
filled with silence. Rune discovers web spools on launch and offers recovery without reopening the microphone;
it refuses inconsistent or incomplete local audio rather than sealing it. For NSH spools with recorded loss metadata,
use NSH to recover so that information is preserved. Recordings and their
recovered state survive a Core or client restart; a new recording is a new
recording, not gapless continuation.

Quitting the TUI, or the Rune / NSH desktop app (`app.quit` in `recorder_ui.rs`), while this client owns a capture asks
`Stop and exit` / `Keep recording`. A browser tab or window close cannot show
those controls and uses the browser's generic close confirmation instead; this
approved client-specific difference is recorded in the porting ledger.

Core's create contract now requires a client-generated recovery capability
(`X-Recorder-Recovery`) and supports resume-by-idempotency-key without creating;
see [api.md](api.md#recorder). The TUI and NSH create/recovery clients are still
being adapted to that contract, so end-to-end recording against this Core is not
yet verified. Rune sends the recovery capability, keeps a Rune-owned spool, recovers its unfinished spool at launch,
and implements NSH's recorder modal (`recorder_ui.rs`: labelled status rows, timestamped transcript, recent recordings
page + focus, 8-bar level meter, quit confirmation) as well as dictation speech-model consent and `voice.download` /
`remove_stt` / `tts`; only the headless test flow is verified (real microphone/STT unverified on hardware). Deterministic recorder tests exist for storage, leases,
scheduling, transcript logs and the clients' view models; no real microphone,
real STT model, hour-long run, recovery drill or latency measurement has been
performed for this feature.

## TUI

`/speak` (command `session.speak`, palette) plays the viewed session's latest answer:
`nexus-tui/src/speech.rs` posts to `/api/voice/speak`, reads the WAV header for the
sample rate and appends each PCM chunk to a `rodio` player on its own thread, so
audio starts with the first sentence. `session.speak_stop` (palette) stops the local
player and calls `/api/voice/speak/stop`. Only one answer is spoken at a time. An
ignored test (`cargo test --lib speaks_a_real_answer -- --ignored`, with
`NEXUS_SPEAK_URL`, `_TOKEN`, `_SESSION`) plays through the real device.

### Dictation

`/voice`, `Ctrl+D` or `Ctrl+X V` (`voice.dictate`) checks `GET /api/voice`. If the model is
absent a consent modal (repo, size) comes first, then `POST /api/voice/stt/download` with
progress; `runtime_missing` and `unsupported` show the status error as a toast. The TUI
prepares the model before capture, playing a repeating tone while a cold model loads.
`nexus-tui/src/dictation.rs` then captures with `cpal` on its own thread, using the shared
`nexus-tui/src/audio_capture.rs` primitives to downmix and resample to 16 kHz mono PCM16. It
plays start and stop cues, shows a blinking red square only during capture, and sends
paced `?partial=1` previews (at least 0.4 s of new audio apart) that appear inside the
composer at the cursor where recording began. See [Dictation keyboard behavior](#dictation-keyboard-behavior).
Cues use the default output device. The start cue uses its playback timestamps to wait for the
last sample instead of adding a fixed pause. If the cue fails, a warning appears and dictation still works. Set
`NEXUS_VOICE_SOUNDS=off` to silence TUI cues. To exercise the actual output device, run
`cargo test --lib plays_dictation_cues_on_real_output -- --ignored` in `nexus-tui`.
Real microphone capture is not yet checked.

The Option key hold is the quick-edit dictation (see [Option key](#option-key)): it adds the
words without the voice-transcript note (the toggle `voice.dictate` follows the 10-second
provenance rule).

## NSH (browser and desktop)

`/speak` and the Stop action (`nexus-nsh/src/speech.ts`, `speech-format.ts`) call
`/api/voice/speak` through the same-origin API path. The WAV header gives the sample rate,
PCM16 chunks are reassembled across odd byte boundaries and scheduled with Web Audio as
they arrive, so audio starts with the first sentence. Stop aborts the fetch, stops the
scheduled audio and calls `/api/voice/speak/stop`. One answer plays at a time, and API
errors show as toasts. Real playback against Core is not yet checked in a browser.

### Dictation

A mic button in the composer and `voice.dictate` (`nexus-nsh/src/dictation.ts`,
`dictation-logic.ts`, `voice-state.ts`) capture with `getUserMedia` (AudioWorklet, with a
ScriptProcessor fallback), encode a 16 kHz mono PCM16 WAV in the page and post it through
the same-origin API path. Live previews are paced like the TUI's and include audio from
the start of the recording. The composer wraps long lines and preserves paragraph breaks.
The Stop button matches Send's size; the controls and keyboard follow the shared
[dictation behavior](#dictation-keyboard-behavior). A missing model asks for consent
before the download and shows progress in the composer. Before capture, the client
prepares the model, playing a gentle repeating tone while a cold model loads; rising
and falling tones mark capture starting and stopping. A denied microphone is
a toast. Not yet checked in a browser.

Holding Ctrl+Space (350 ms) is the quick-edit dictation, adding the words without the voice-transcript note
(the toggle `voice.dictate` follows the 10-second provenance rule), using real key down/up events: release stops and inserts the
words as editable draft text, and losing focus stops it too (`src/space-hold.ts`). Desktop and web only.

Native NSH (macOS and iOS) has no `navigator.mediaDevices` or Web Audio, so it cannot
capture audio. There the mic button focuses the composer and points to the system
keyboard's dictation; in-app capture remains a web-client and TUI feature until the NSH
runtime provides audio input.

## Installing the runtime

The heavy packages (MLX `mlx-audio` on Apple silicon, Moondream Photon, PyTorch, numpy,
Hugging Face Hub and ptts) are the optional `voice` extra and are never installed with
Nexus. Platform markers pick what each platform needs; `mlx-audio` is pinned to a Git commit
and only installed on macOS arm64. `nexus voice init` installs the applicable requirements
quietly into the environment Nexus runs from (`uv pip install --python <that python>`, or
`pip` without uv), preserving errors. It prints model status and asks you to restart Core
(`nexus daemon stop` then `nexus daemon start`). It downloads both configured models into the
Hugging Face cache, verifying the pinned STT snapshot. Failures are reported per model and
return a nonzero exit code; rerun the command to retry. `nexus voice status` shows the status
without installing. The extra pins `moondream==2.6.1` and `kestrel==0.9.1` for Parakeet;
the worker refuses any other installed version rather than applying the reviewed private
shims to it. Models are downloaded only on request (through init or Settings). In a
development checkout `uv sync` removes these packages again; use `uv sync --extra voice`
there instead.

## Settings: Voice and speech

Both clients show the models in Settings → Voice and speech (manifest section `dictation`):
state, repo, size, cache path and any error (for example `nexus voice init`) per model, from
`GET /api/voice`. Download asks for consent first (repo, size: about 568 MB for the Cohere
speech-to-text model on Apple silicon or about 179 MB for Parakeet Redux, and 65 MB for text
to speech, from Hugging Face into the standard cache), then calls
`POST /api/voice/stt/download` or `/tts/download` and follows `voice.progress`
(STT events use `model: "stt"`; TTS events use `target: "tts"`, with `state`, `repo` and `error`). Remove
confirms (Cancel is the default) and calls `DELETE /api/voice/{stt|tts}`, which deletes only
that repo's folder from the cache; it is refused while a download runs or speech plays. Rows
are disabled with a reason when they make no sense in the current state. The settings are
read on open and after each action. Not yet checked against real downloads or in a browser.

## Benchmark

A real audio/model benchmark is opt-in and never downloads anything. Download the model
through the app first, then from `nexus-core`:

```sh
uv run --extra voice python -m nexus.voice.benchmark speech.wav --model mlx-community/cohere-transcribe-2.0-nano-8bit --repeat 3
uv run --extra voice python -m nexus.voice.benchmark speech.wav --model moondream/parakeet-redux --device cpu --repeat 3
```

It uses the same isolated offline worker for both engines (the default is the platform
default) and prints load time, per-run transcription time, real-time factor and RSS. The
2026-12-16 benchmark is in `reports/stt-benchmark-2026-12-16.md`.

## Verification status

Decision (2026-10-29): section I is accepted without a run against real audio, a real
model download or a browser. Everything above is covered by unit, fake-worker and API
tests. The Bark path is gone; its cached files are left for the user to remove. The
pinned Cohere and Parakeet Redux hashes and allowlists come from the Hugging Face
revisions. Both pinned models were prepared and transcribed real speech on Apple silicon
(Cohere MLX and Parakeet CPU, 2026-12-16). Real microphone capture, playback and Settings
in a browser are not verified.
