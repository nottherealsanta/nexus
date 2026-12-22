"""The Manager service: one per daemon, above every project (docs/manager.md sections 5 to 7 and 10.7).

The Manager has visible sessions (``Session.kind == "manager"``), one row per
episode linked by ``continued_from``, so the loop, retries, provider auth, wire
log, usage ledger and recovery are the ones every session has. ``Runtime._agent``
hands such a session to :meth:`ManagerService.build_agent`, which supplies the
code-defined prompt and tools. Nothing here is reachable from a user file.

One call at a time. A client starts a call with the id of its event stream (the
bearer capability from ``server.connected``) and becomes the *holder*; starting
from another client moves the call. Only the holder's stream is accepted by the
routes that take one, and only the holder's view and navigation count.

Events (all carry ``call_id``, never a ``stream_id``): ``manager.state``,
``manager.caption``, ``manager.speech``, ``manager.card``, ``manager.navigate``.
They are ordinary durable global events, so a reconnecting client resumes them
from its cursor and ``GET /api/manager`` restores the call state.

Seams for the next steps (no voice code here): ``manager.speech`` carries one
sentence at a time for a speech-synthesis client; ``wake()`` starts a turn with
no authority.
"""
from __future__ import annotations

import asyncio
import json
import logging
import secrets
import textwrap
import time
from collections import Counter
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any

from ..config import CASCADE_MODEL_DEFAULT, CASCADE_URL_DEFAULT, ConfigFile
from ..llmhub.types import Message, Request, Text
from ..loop import Agent
from ..paths import home
from ..store import Project, Session
from . import context as ctx
from . import memory as memory_mod
from . import menu as menu_mod
from . import soul as soul_mod
from . import voice_context as voice_context_mod
from .consent import Consent
from .context import WorldRow
from .live.duplex import DUPLEX_URL_DEFAULT, DuplexVoice
from .live.media import FRAME_SAMPLES, RATE
from .live.protocol import LiveError
from .live.voice import LiveVoice
from .redact import redact
from .retrieval import HandleRegistry, Retriever
from .stage import Stage
from .state import SessionFacts, session_state
from .topics import Topics, model_writer
from .turn import RateLimiter, SentenceSplitter, TurnState
from .view import HolderView, View

if TYPE_CHECKING:
    from ..runtime import Runtime
    from .live.cascade import CascadeVoice

log = logging.getLogger(__name__)

MAX_UTTERANCE_CHARS = 4000
LIVE_CONSENT_REF = "codex/gpt-live"
AUDIO_FORMAT = {"path": "/api/manager/live/audio", "encoding": "pcm_s16le", "rate": RATE, "channels": 1,
                "frame_samples": FRAME_SAMPLES}
MAX_STEPS = 10  # tool rounds in one Manager turn; a voice turn that needs more should ask
MAX_PROGRESS_CHARS = 240  # one spoken report_progress update
MAX_PROGRESS_UPDATES = 4  # per turn
PROGRESS_MIN_INTERVAL = 3.0  # seconds between spoken updates in one turn
EPISODE_PREF = "manager.episode"
FAREWELL_GRACE = 3.0  # let the voice finish its farewell reply after the turn completes
FAREWELL_TIMEOUT = 15.0  # never wait longer for a reply that does not finish
CALL_IDLE_SECONDS = 30.0  # end an active call after this much silence with no Manager work

_END_PHRASES = frozenset({
    "bye", "bye bye", "goodbye", "good bye", "good night", "goodnight", "see you",
    "thats all", "thats all for now", "that is all", "that is all for now",
    "end the call", "end call", "hang up",
})
_END_FILLERS = ("all right", "thank you")
_END_FILLER_WORDS = frozenset({"okay", "ok", "alright", "thanks", "thank", "you", "yes", "yeah", "well"})


def is_end_phrase(text: str) -> bool:
    """True when a user transcript is only a spoken farewell, never a longer request containing one."""
    if not isinstance(text, str):
        return False
    normalized = text.lower().replace("\u2019", "'").replace("'", "")
    words = "".join(c if c.isalnum() else " " for c in normalized).split()
    while words:
        if " ".join(words) in _END_PHRASES:
            return True
        for prefix in _END_FILLERS:
            head = prefix.split()
            if words[:len(head)] == head:
                words = words[len(head):]
                break
        else:
            if words[0] in _END_FILLER_WORDS:
                words = words[1:]
            else:
                return False
    return False


class Forbidden(Exception):
    """The caller is not the holder of the call. The message names no ids."""


@dataclass
class Call:
    call_id: str
    stream_id: str  # the holder's bearer capability: never leaves this object
    client_id: str
    started: float
    phase: str = "idle"  # idle | thinking | replying
    error: dict[str, str] | None = None
    listening: bool = False
    speaking: bool = False
    turns: int = 0
    active: bool = True
    preview: dict[str, Any] | None = None
    preview_at: float = 0.0
    typed_only: bool = False
    ending: bool = False  # a spoken end phrase arrived; the farewell is finishing
    pending_transcript: tuple[str, str] | None = None  # (text, turn_id) already captioned for a live turn
    delegated_caption: str | None = None  # LFM delegate caption awaiting its transcript event
    transcript: list[tuple[str, str]] = field(default_factory=list)  # (role, text) voice transcript for handoff
    transcript_handed: int = 0  # lines of transcript already sent to the Manager


@dataclass
class Utterance:
    turn_id: str
    text: str
    source: str
    delegation_id: str | None = None
    episode_id: str | None = None
    local: Any = None  # tier 1: a menu_mod.Binding Core executes itself
    voice_transcript: str | None = None  # formatted <voice_transcript> block for this utterance


Narrator = Callable[[str], Awaitable[str]]


class ManagerService:
    def __init__(self, runtime: Runtime) -> None:
        self.runtime = runtime
        self.store = runtime.store
        self.bus = runtime.bus
        self.clock: Callable[[], float] = time.time
        self.handles = HandleRegistry(self.store.handles(), on_assign=self.store.save_handle)
        self.retriever = Retriever(self.store, handles=self.handles, clock=lambda: self.clock())
        self.topics = Topics(self.store, writer=None)
        self.narrator: Narrator | None = None  # None: one call on the Manager's model; tests inject a function
        self.holder_view = HolderView()
        self.limiter = RateLimiter(lambda: self.clock())
        self.consent = Consent(self.store, lambda: self.clock())
        self.last_activity = 0.0  # when the user last spoke, typed, or the client last reported audio
        self.stage = Stage(self._publish_card)
        self.call: Call | None = None
        self.turn: TurnState | None = None
        self.views: Any = None
        self.presented: dict[str, tuple[str, int]] = {}  # pending approval/question id -> (fingerprint, utterance index)
        self.baseline: dict[str, tuple[str, str]] | None = None
        self.pending_baseline: dict[str, tuple[str, str]] | None = None
        self.baseline_episode: str | None = None
        self.told_view: tuple[str | None, str | None, str | None] | None = None
        self._queue: asyncio.Queue[Utterance] = asyncio.Queue()
        self._worker: asyncio.Task[None] | None = None
        self.call_idle_seconds = CALL_IDLE_SECONDS
        self._idle_task: asyncio.Task[None] | None = None
        self._tools: Any = None
        self._lock = asyncio.Lock()
        self._topic_hook_ready = False
        self.live: LiveVoice | DuplexVoice | CascadeVoice | None = None
        self._live_starting = False  # a voice is being opened; `live` may already be set
        self._farewell_tasks: set[asyncio.Task[None]] = set()
        self._voice_carry: list[tuple[str, str]] = []  # voice transcript not yet handed to the Manager
        self._voice_work: set[str] = set()  # delegated voice requests in flight or queued
        self.live_factory: Callable[[], Any] | None = None  # tests inject a fake transport
        self.peer_factory: Callable[[], Any] | None = None  # ... and a fake WebRTC peer
        self.duplex_connect: Callable[[str], Any] | None = None  # tests inject a fake duplex service socket
        self.duplex_transcribe: Callable[[bytes], Any] | None = None  # Core's in-process local STT, injectable
        self.live_warm_pool: Any = None

    # -- wiring ---------------------------------------------------------------

    def attach_views(self, views: Any) -> None:
        """Connect the server's per-stream view store (``view_for``, ``has_stream``, ``on_detach``)."""
        self.views = views
        self.holder_view.views = views
        views.on_detach(self.on_stream_closed)

    @property
    def tools(self) -> Any:
        if self._tools is None:
            from .tools import ManagerTools

            self._tools = ManagerTools(self)
        return self._tools

    def settings(self) -> dict[str, Any]:
        return ConfigFile().read()["values"]["manager"]

    # -- the call -------------------------------------------------------------

    def is_working(self) -> bool:
        """True while a Manager turn or delegated voice work is in flight (independent of speaking)."""
        return self.turn is not None or bool(self._voice_work)

    def note_activity(self, call_id: str | None = None) -> None:
        """Reset the call's idle clock. A stale call_id is ignored."""
        call = self.call
        if call is None or not call.active:
            return
        if call_id is not None and call.call_id != call_id:
            return
        self.last_activity = self.clock()

    def _idle_blocked(self, call: Call) -> bool:
        if self.is_working() or call.speaking:
            return True
        live = self.live
        if live is None:
            return False
        if getattr(live, "_pending_delegations", None):
            return True
        return bool(getattr(live, "_pending", 0))

    async def _idle_watch(self, call: Call) -> None:
        """End the call after CALL_IDLE_SECONDS of silence, pausing while work or speech is running."""
        from ..runtime import Conflict

        try:
            while self.call is call and call.active:
                timeout = self.call_idle_seconds
                remaining = self.last_activity + timeout - self.clock()
                if remaining > 0:
                    await asyncio.sleep(remaining)
                    continue
                if self._idle_blocked(call):
                    await asyncio.sleep(timeout)
                    continue
                if self.last_activity + timeout - self.clock() > 0:
                    continue
                try:
                    await self.stop(call.stream_id, call_id=call.call_id)
                except (Forbidden, Conflict):
                    return
                return
        except asyncio.CancelledError:
            return

    def status(self) -> dict[str, Any]:
        settings = self.settings()
        call = self.call
        return {"enabled": bool(settings["enabled"]), "mode": settings["mode"], "model": settings["model"],
                "consent": self.consent.status(settings["model"]), "working": self.is_working(),
                "live_consent": self.consent.status(LIVE_CONSENT_REF) if settings["mode"] == "live" else None,
                "call": None if call is None or not call.active else {
                    "call_id": call.call_id, "holder": call.client_id, "phase": call.phase,
                    "error": call.error, "card": self.stage.payload,
                    "last_card": self.stage.last_payload,
                    "live": self.live.info() if self.live is not None else None, "preview": call.preview}}

    def _state_data(self, call: Call) -> dict[str, Any]:
        return {"call_id": call.call_id, "active": call.active, "phase": call.phase if call.active else "idle",
                "holder": call.client_id, "mode": self.settings()["mode"], "working": self.is_working(),
                "error": call.error, "preview": call.preview}

    def _publish_state(self, call: Call) -> None:
        self.bus.publish("manager.state", self._state_data(call))

    def _publish(self, kind: str, data: dict[str, Any]) -> None:
        call = self.call
        if call is None or not call.active:
            return
        if kind == "manager.speech" and self.live is not None:
            delegation_id = self._live_delegation(data)
            if isinstance(self.live, DuplexVoice) and delegation_id is None:
                self.bus.publish(kind, {"call_id": call.call_id, **data})
                return
            # GPT-Live and delegated duplex turns speak for themselves: the sentence goes to the voice
            # front, and the stage only shows it as a caption.
            self.live.speak(str(data.get("text") or ""), delegation_id)
            kind, data = "manager.caption", {"turn_id": data.get("turn_id"), "role": "manager",
                                             "text": data.get("text"), "final": True}
        self.bus.publish(kind, {"call_id": call.call_id, **data})

    def _live_delegation(self, data: dict[str, Any]) -> str | None:
        turn = self.turn
        return turn.delegation_id if turn is not None and turn.turn_id == data.get("turn_id") else None

    def report_progress(self, turn_id: str, text: str) -> str:
        """Speak one bounded, redacted interim update on an active unmuted spoken turn, separate from the answer."""
        turn, call, live = self.turn, self.call, self.live
        if call is None or not call.active or turn is None or turn.turn_id != turn_id:
            return "Progress was not spoken: there is no active Manager turn."
        if turn.source != "speech":
            return "Progress was not spoken: only spoken turns play progress updates."
        if turn.muted or turn.cancelled:
            return "Progress was not spoken: the user interrupted; keep working and give the final answer when ready."
        if live is None or turn.delegation_id is None:
            return "Progress was not spoken: the voice has no active delegated turn."
        cleaned = " ".join(str(text or "").split())
        if not cleaned:
            return "Progress was not spoken: the update was empty."
        if turn.progress_count >= MAX_PROGRESS_UPDATES:
            return (f"Progress was not spoken: limit {MAX_PROGRESS_UPDATES} updates per turn reached; "
                    "continue to the final answer.")
        now = self.clock()
        if turn.progress_count and now - turn.progress_at < PROGRESS_MIN_INTERVAL:
            return (f"Progress was not spoken: too soon after the last update "
                    f"(wait {PROGRESS_MIN_INTERVAL:g} seconds); continue working.")
        cleaned = redact(cleaned)[:MAX_PROGRESS_CHARS]
        if isinstance(live, DuplexVoice):
            if not live.progress(cleaned, turn.delegation_id):
                return "Progress was not spoken: the voice turn is no longer waiting."
        else:
            live.speak(cleaned, turn.delegation_id)
        turn.progress_count += 1
        turn.progress_at = now
        return "Progress update spoken separately; do not repeat it in your final answer."

    def _publish_card(self, card: dict[str, Any] | None) -> None:
        self._publish("manager.card", {"card": card})

    def _holder(self, stream_id: Any) -> Call:
        call = self.call
        if (call is None or not call.active or call.typed_only or not isinstance(stream_id, str)
                or not secrets.compare_digest(stream_id.encode(), call.stream_id.encode())):
            raise Forbidden("this client does not hold the Manager call")
        return call

    def require_holder(self, stream_id: str) -> None:
        """Raise :class:`Forbidden` unless ``stream_id`` is the holder's (for routes outside ``/api/manager``)."""
        self._holder(stream_id)

    async def start(self, stream_id: str, client_id: str, *, audio: bool = True) -> dict[str, Any]:
        """Start the call on this client, or move it here from another. Same holder again: the same call."""
        from ..runtime import Conflict

        settings = self.settings()
        if not settings["enabled"]:
            raise Conflict("the Manager is off; turn it on in Settings, Manager ([manager] enabled)",
                           code="manager_disabled")
        if self.views is None or not self.views.has_stream(stream_id):
            raise Conflict("the event stream for this call is not connected; reconnect and start again",
                           code="stream_closed")
        self._require_consent(Conflict, audio=audio)
        retired = None
        async with self._lock:
            call = self.call
            if call is not None and call.active and call.stream_id == stream_id:
                call.client_id = client_id
                return self._start_result(call)
            if call is not None and call.active and call.typed_only:
                raise Conflict("the Manager is handling a typed message; try again when it finishes", code="manager_busy")
            if call is not None and call.active:
                # The previous holder sees the new call_id and "Moved to ...".
                retired = self._retire(call, publish=True)
            call = Call(call_id=f"call_{secrets.token_hex(8)}", stream_id=stream_id, client_id=client_id,
                        started=self.clock())
            self.call = call
            self.holder_view.reset()
            self.presented.clear()
            self.told_view = None
            self.stage.card = None
            self.stage.last_card = None
            self._queue = asyncio.Queue()
            self._worker = asyncio.ensure_future(self._work(call))
            self.last_activity = call.started
            self._idle_task = asyncio.ensure_future(self._idle_watch(call))
            self._publish_state(call)
            result = self._start_result(call)
        # A voice or worker from the previous holder must not keep the lock
        # while it closes (a GPT-Live peer close can take seconds).
        if retired is not None:
            await self._teardown(retired)
        return result

    def _require_consent(self, conflict: type[Exception], *, audio: bool = True) -> None:
        settings = self.settings()
        refs = [settings["model"]]
        if settings["mode"] == "live" and audio:
            refs.append(LIVE_CONSENT_REF)  # GPT-Live also sends the user's voice and the Manager's words to OpenAI
        for ref in refs:
            status = self.consent.status(ref)
            if status["required"]:
                raise conflict("the Manager sends session text to a provider; acknowledge the privacy notice first "
                               "(POST /api/manager/consent)", code="consent_required", payload={"consent": status})

    def _start_result(self, call: Call) -> dict[str, Any]:
        return {"call_id": call.call_id, "holder": call.client_id, "mode": self.settings()["mode"],
                "model": self.settings()["model"], "preview": call.preview}

    async def stop(self, stream_id: str, *, call_id: str | None = None) -> bool:
        """End the call. Never stops a session. Returns True when a given call_id is stale and ignored."""
        async with self._lock:
            call = self._holder(stream_id)
            if call_id is not None and call.call_id != call_id:
                return True
            retired = self._retire(call, publish=True)
        await self._teardown(retired)
        return False

    def _retire(self, call: Call, *, publish: bool) -> tuple[Any, tuple[Any, tuple[str, Any] | None]]:
        """Mark the call ended and take its live voice and worker for `_teardown`.

        Everything here is synchronous: the awaits that can be slow (closing a
        GPT-Live peer, stopping a runtime turn and its worker) run in
        `_teardown` after the Manager lock is released, so another request can
        never wait seconds behind a call ending.
        """
        call.active = False
        call.phase = "idle"
        idle_task, self._idle_task = self._idle_task, None
        if idle_task is not None and not idle_task.done() and idle_task is not asyncio.current_task():
            idle_task.cancel()
        self._carry_voice_transcript(call)
        self.stage.card = None
        self.holder_view.reset()
        voice, self.live = self.live, None
        self._live_starting = False
        worker, self._worker = self._worker, None
        episode = (self.turn.episode_id if self.turn is not None else None) or self._episode_id()
        interrupt = None
        if self.turn is not None and episode is not None:
            self.turn.cancelled = True
            interrupt = (episode, self.turn)
        if publish:
            self._publish_state(call)
        return voice, (worker, interrupt)

    async def _teardown(self, retired: tuple[Any, tuple[Any, tuple[str, Any] | None]]) -> None:
        voice, (worker, interrupt) = retired
        if voice is not None:
            await voice.close("done")
        # A new call may have started on the same episode while the old voice or
        # worker closed; only the turn this call stopped is interrupted.
        if interrupt is not None and self.turn is interrupt[1]:
            await self.runtime.interrupt(interrupt[0])
        if worker is not None and worker is not asyncio.current_task():
            worker.cancel()
            await asyncio.gather(worker, return_exceptions=True)

    def on_stream_closed(self, stream_id: str) -> None:
        """The holder's event stream closed: the call ends (a session is never touched)."""
        call = self.call
        if call is not None and call.active and call.stream_id == stream_id:
            asyncio.ensure_future(self._closed(call))

    async def _closed(self, call: Call) -> None:
        async with self._lock:
            if self.call is call and call.active:
                retired = self._retire(call, publish=True)
            else:
                retired = None
        if retired is not None:
            await self._teardown(retired)

    async def live_start(self, stream_id: str) -> dict[str, Any]:
        """Open the configured voice front: the WebSocket duplex service (default) or GPT-Live over WebRTC.

        Either way the client sends and receives PCM16 mono 24 kHz on `/api/manager/live/audio` afterwards.
        """
        from ..runtime import Conflict

        async with self._lock:
            call = self._holder(stream_id)
            settings = self.settings()
            mode = settings["mode"]
            if mode not in ("duplex", "live", "cascade"):
                raise Conflict("the Manager has no voice mode configured ([manager] mode = \"duplex\", \"live\" or \"cascade\")",
                               code="live_mode_off")
            if mode == "live":
                status = self.consent.status(LIVE_CONSENT_REF)
                if status["required"]:
                    raise Conflict("GPT-Live sends your voice and the Manager's words to OpenAI; acknowledge the privacy "
                                   "notice first (POST /api/manager/consent with provider \"codex\")", code="consent_required",
                                   payload={"consent": status})
            if self.live is not None or self._live_starting:
                raise Conflict("a voice call is already open for this Manager call", code="live_busy")
            if mode == "live":
                prepared = self.live_warm_pool.take() if self.live_warm_pool is not None and settings["live_warm"] else None
                voice: LiveVoice | DuplexVoice | CascadeVoice = LiveVoice(
                    self, call, self.live_factory, self.peer_factory, prepared=prepared)
            elif mode == "cascade":
                try:
                    from .live.cascade import CascadeVoice
                except ImportError as exc:
                    raise Conflict(
                        "Cascade voice needs the Nexus voice extra (numpy, onnxruntime); "
                        "install Nexus with its voice dependencies.", code="voice_dependency_missing") from exc
                voice = CascadeVoice(self, call, url=settings.get("cascade_url", CASCADE_URL_DEFAULT),
                                     model=settings.get("cascade_model", CASCADE_MODEL_DEFAULT),
                                     transcribe=self.duplex_transcribe)
            else:
                voice = DuplexVoice(self, call, url=settings.get("duplex_url", DUPLEX_URL_DEFAULT),
                                    connect=self.duplex_connect, transcribe=self.duplex_transcribe)
            # Visible to stop, status and _retire while it opens: opening its own
            # WebRTC peer and signing the signaling call can take seconds, and
            # the Manager lock must not be held for any of it.
            self.live = voice
            self._live_starting = True
        try:
            await voice.open()
        except LiveError as exc:
            async with self._lock:
                ended = self.call is not call or not call.active or self.live is not voice
                if self.live is voice:
                    self.live = None
                    self._live_starting = False
                    if not ended:
                        self._set_error(call, {"code": exc.code, "message": exc.message,
                                               "fix": "The call is still open for typing; start it again to retry the voice."})
            await voice.close("startup_failed")
            if ended:
                raise Conflict("the Manager call ended while the voice was starting", code="live_cancelled") from None
            raise Conflict(exc.message, code=exc.code) from None
        except BaseException:
            async with self._lock:
                if self.live is voice:
                    self.live = None
                    self._live_starting = False
            raise
        async with self._lock:
            if self.live is voice:
                self._live_starting = False
            if self.call is not call or not call.active or self.live is not voice:
                ended = True
            else:
                ended = False
                self._set_error(call, None)
        if ended:
            await voice.close("ended")
            raise Conflict("the Manager call ended while the voice was starting", code="live_cancelled")
        return {"call_id": call.call_id, "audio": AUDIO_FORMAT}

    async def live_stop(self, stream_id: str, *, call_id: str | None = None) -> bool:
        """Stop voice without ending the Manager control call or its session.
        Returns True when a given call_id is stale and ignored."""
        async with self._lock:
            call = self._holder(stream_id)
            if call_id is not None and call.call_id != call_id:
                return True
            voice, self.live = self.live, None
            self._live_starting = False
            call.listening = call.speaking = False
            self._publish_state(call)
        if voice is not None:
            await voice.close("audio_stopped")
        # Stop also stops the Manager: the running turn is cancelled unless it already changed a session.
        while not self._queue.empty():
            utterance = self._queue.get_nowait()
            if utterance.delegation_id:
                self._voice_work.discard(f"{call.call_id}:{utterance.delegation_id}")
        self._carry_voice_transcript(call)
        turn = self.turn
        if turn is not None and not turn.acted:
            turn.muted = turn.cancelled = True
            episode = self._episode_id()
            if episode is not None:
                await self.runtime.interrupt(episode)
        return False

    async def debug_session(self) -> dict[str, Any]:
        """Ensure the persistent current backend session; never start audio or a model request."""
        async with self._lock:
            if self.current_episode() is None:
                await self._connect_global_mcp()
            session = self.current_episode() or self._new_episode(self.settings()["model"])
            return self.session_json(session)

    def live_voice(self, stream_id: str) -> LiveVoice | DuplexVoice | CascadeVoice:
        """The open voice (duplex or GPT-Live) for the holder's stream, for the audio socket."""
        self._holder(stream_id)
        if self.live is None:
            raise Forbidden("no voice call is open")
        return self.live

    def voice_context(self, call: Any = None) -> dict[str, Any]:
        """What a voice call needs at call open: shared memory and the assistant-only soul."""
        del call
        return {"memory": memory_mod.read_memory(), "soul": soul_mod.read_soul()}

    def record_voice(self, call: Any, kind: str, text: str) -> None:
        """Append user/assistant lines to this call's handoff transcript (no history is persisted between calls)."""
        text = text.strip() if isinstance(text, str) else ""
        if not text:
            return
        if kind in ("user", "assistant"):
            call.transcript.append((kind, text))

    def _take_voice_carry(self) -> list[tuple[str, str]]:
        carry, self._voice_carry = self._voice_carry, []
        return carry

    def _handoff_transcript(self, call: Call) -> list[tuple[str, str]]:
        lines = self._take_voice_carry()
        if 0 <= call.transcript_handed < len(call.transcript):
            lines.extend(call.transcript[call.transcript_handed:])
        call.transcript_handed = len(call.transcript)
        return lines

    def _carry_voice_transcript(self, call: Call) -> None:
        if 0 <= call.transcript_handed < len(call.transcript):
            self._voice_carry.extend(call.transcript[call.transcript_handed:])
            self._voice_carry = self._voice_carry[-100:]
        call.transcript_handed = len(call.transcript)

    def _publish_user_caption(self, call: Call, text: str) -> str:
        turn_id = f"mt_{secrets.token_hex(6)}"
        self._publish("manager.caption", {"turn_id": turn_id, "role": "user", "text": text, "final": True})
        return turn_id

    def voice_transcript(self, call: Call, text: str) -> None:
        """A finished user transcript from GPT-Live or LFM: caption it once and end the call on a farewell."""
        if self.call is not call or not call.active:
            return
        text = text.strip() if isinstance(text, str) else ""
        if not text:
            return
        self.last_activity = self.clock()
        self.record_voice(call, "user", text)
        if call.delegated_caption == text:
            call.delegated_caption = None
            return
        call.delegated_caption = None
        turn_id = self._publish_user_caption(call, text)
        call.pending_transcript = (text, turn_id)
        if is_end_phrase(text):
            self._begin_farewell_end(call)

    def live_utterance(self, call: Call, text: str, delegation_id: str) -> None:
        """The voice model delegated: the user's own transcript is an utterance with authority."""
        if self.call is not call or not call.active:
            return
        text = text.strip() if isinstance(text, str) else ""
        if not text:
            return
        self.last_activity = self.clock()
        if call.pending_transcript is not None and call.pending_transcript[0] == text:
            turn_id = call.pending_transcript[1]
            call.pending_transcript = None
        else:
            call.pending_transcript = None
            turn_id = self._publish_user_caption(call, text)
            call.delegated_caption = text
        if is_end_phrase(text):
            self._begin_farewell_end(call)
            return
        local = menu_mod.match(self, text) if getattr(self.live, "tier1", False) else None
        self.record_voice(call, "delegation", text)
        if delegation_id:
            self._voice_work.add(f"{call.call_id}:{delegation_id}")
            self._publish_state(call)
        block = voice_context_mod.transcript_block(self._handoff_transcript(call)) or None
        self._queue.put_nowait(Utterance(turn_id, text, "speech", delegation_id, local=local,
                                         voice_transcript=block))

    def _begin_farewell_end(self, call: Call) -> None:
        """Stop taking voice input now; retire the call after the farewell reply finishes."""
        if self.call is not call or not call.active or call.ending:
            return
        call.ending = True
        voice = self.live
        stop_input = getattr(voice, "stop_input", None)
        if callable(stop_input):
            stop_input()
        task = asyncio.ensure_future(self._end_after_farewell(call, voice))
        self._farewell_tasks.add(task)
        task.add_done_callback(self._farewell_tasks.discard)

    async def _end_after_farewell(self, call: Call, voice: Any) -> None:
        try:
            wait = getattr(voice, "wait_farewell", None)
            if callable(wait):
                try:
                    await asyncio.wait_for(wait(), FAREWELL_TIMEOUT)
                except TimeoutError:
                    pass
            await asyncio.sleep(FAREWELL_GRACE)
        except asyncio.CancelledError:
            return
        async with self._lock:
            if self.call is call and call.active:
                retired = self._retire(call, publish=True)
            else:
                retired = None
        if retired is not None:
            await self._teardown(retired)

    def live_ended(self, voice: LiveVoice) -> None:
        """The voice call ended by itself (lost, closed by the service): the Manager call goes on, with the error shown."""
        if self.live is voice:
            self.live = None
            if self.call is not None:
                self._carry_voice_transcript(self.call)

    def activity(self, stream_id: str, listening: bool, speaking: bool) -> None:
        call = self._holder(stream_id)
        call.listening, call.speaking = bool(listening), bool(speaking)
        if listening or speaking:
            self.last_activity = self.clock()

    def dismiss_card(self, stream_id: str | None, card_id: str) -> bool:
        if stream_id:
            self._holder(stream_id)
        return self.stage.dismiss(card_id)

    def choose_card(self, card_id: str, option: Any) -> dict[str, Any]:
        """Pick one option on the current choices card: close it and queue the user's typed utterance."""
        from ..runtime import Conflict

        card = self.stage.card
        if card is None or card.id != card_id or card.type != "choices":
            raise Conflict("that choices card is no longer showing", code="card_stale")
        options = card.payload.get("options") or []
        if not isinstance(option, str) or option.strip() not in options:
            raise ValueError("option must be one of the labels shown on the card")
        call = self.call
        if call is None or not call.active:
            raise Conflict("there is no active Manager call", code="no_call")
        label = option.strip()
        prompt = str(card.payload.get("prompt") or "")
        self.stage.clear()
        self.last_activity = self.clock()
        return self._enqueue(call, f'The user picked "{label}" for "{prompt}".', "typed")

    def navigate_result(self, stream_id: str, request_id: str, ok: bool, reason: str | None) -> bool:
        self._holder(stream_id)
        return self.holder_view.result(stream_id, request_id, ok, reason)

    def say(self, stream_id: str, text: Any, source: Any) -> dict[str, Any]:
        """Queue one user utterance. Returns at once; the turn's words arrive as events."""
        from ..runtime import Conflict

        call = self._holder(stream_id)
        if source not in ("typed", "speech"):
            raise ValueError("source must be 'typed' or 'speech'")
        if not isinstance(text, str) or not text.strip():
            raise ValueError("text must be a non-empty string")
        if len(text) > MAX_UTTERANCE_CHARS:
            raise ValueError(f"text is {len(text)} characters; the limit is {MAX_UTTERANCE_CHARS}")
        if not self.settings()["enabled"]:
            raise Conflict("the Manager is off", code="manager_disabled")
        self._require_consent(Conflict, audio=self.live is not None)
        self.last_activity = self.clock()
        return self._enqueue(call, text.strip(), source)

    def _enqueue(self, call: Call, text: str, source: str) -> dict[str, Any]:
        turn_id = f"mt_{secrets.token_hex(6)}"
        if source == "typed":
            self._publish("manager.caption", {"turn_id": turn_id, "role": "user", "text": text, "final": True})
        self._queue.put_nowait(Utterance(turn_id, text, source))
        return {"turn_id": turn_id}

    async def typed_session(self, episode_id: str, text: Any) -> dict[str, Any]:
        """Queue the user's words in the selected Manager session, even without a voice call."""
        from ..runtime import Conflict

        episode = self.store.session(episode_id)
        if episode is None or episode.kind != "manager":
            raise ValueError("not a Manager session")
        if episode.archived:
            raise Conflict("unarchive the Manager session before sending a message", code="session_archived")
        if not isinstance(text, str) or not text.strip() or len(text) > MAX_UTTERANCE_CHARS:
            raise ValueError(f"text must be non-empty and at most {MAX_UTTERANCE_CHARS} characters")
        self._require_consent(Conflict, audio=False)
        async with self._lock:
            call = self.call
            if call is None or not call.active:
                call = Call(call_id=f"call_{secrets.token_hex(8)}", stream_id="", client_id="typed",
                            started=self.clock(), typed_only=True)
                self.call = call
                self._queue = asyncio.Queue()
                self._worker = asyncio.create_task(self._work(call))
            turn_id = f"mt_{secrets.token_hex(6)}"
            self._queue.put_nowait(Utterance(turn_id, text.strip(), "typed", episode_id=episode_id))
            self.last_activity = self.clock()
        return {"turn_id": turn_id, "status": "busy"}

    def wake(self, text: str) -> dict[str, Any] | None:
        """Seam for a turn with no user words: it may inform and ask, but never act."""
        call = self.call
        if call is None or not call.active:
            return None
        turn_id = f"mt_{secrets.token_hex(6)}"
        self._queue.put_nowait(Utterance(turn_id, text, "wake"))
        return {"turn_id": turn_id}

    async def cancel(self, stream_id: str) -> dict[str, Any]:
        """Barge-in: stop speech now; cancel the turn only if nothing has had side effects."""
        call = self._holder(stream_id)
        turn = self.turn
        dropped = 0
        while not self._queue.empty():
            self._queue.get_nowait()
            dropped += 1
        if turn is None:
            call.speaking = False
            return {"cancelled": False, "muted": False, "dropped": dropped}
        turn.muted = True
        call.speaking = False
        if self.live is not None:
            await self.live.stop_speaking()
        if turn.acted:
            return {"cancelled": False, "muted": True, "dropped": dropped,
                    "reason": "the turn already changed a session, so it keeps going"}
        turn.cancelled = True
        episode = turn.episode_id or self._episode_id()
        if episode is not None:
            await self.runtime.interrupt(episode)
        call.speaking = False
        return {"cancelled": True, "muted": True, "dropped": dropped}

    # -- the worker -----------------------------------------------------------

    async def _work(self, call: Call) -> None:
        while call.active:
            utterance = await self._queue.get()
            if not call.active:
                return
            await self._run_turn(call, utterance)
            if call.typed_only:
                async with self._lock:
                    if self.call is call and self._queue.empty():
                        call.active = False
                        self.call = None
                        self._worker = None
                        return

    def _set_phase(self, call: Call, phase: str) -> None:
        if call.active and call.phase != phase:
            call.phase = phase
            self._publish_state(call)

    def _set_error(self, call: Call, error: dict[str, str] | None) -> None:
        if call.error != error:
            call.error = error
            self._publish_state(call)

    async def _run_turn(self, call: Call, utterance: Utterance) -> None:
        call.turns += 1
        turn = TurnState(turn_id=utterance.turn_id, source=utterance.source, heard=utterance.text, index=call.turns,
                         delegation_id=utterance.delegation_id, episode_id=utterance.episode_id)
        turn.local = utterance.local
        turn.voice_transcript = utterance.voice_transcript
        self.turn = turn
        self._set_phase(call, "thinking")
        try:
            await self._execute(call, turn)
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            log.exception("manager turn failed")
            self._fail(call, turn, {"code": "manager_error", "message": f"{type(exc).__name__}: {exc}",
                                    "fix": "Try again; if it keeps failing, run nexus doctor."})
        finally:
            self.turn = None
            if turn.delegation_id:
                self._voice_work.discard(f"{call.call_id}:{turn.delegation_id}")
            self.note_activity(call.call_id)
            if self.live is not None:
                self.live.turn_done(turn.delegation_id, bool(turn.spoken), call.error["message"] if call.error and not turn.spoken else None)
            if call.phase != "idle":
                self._set_phase(call, "idle")
            else:
                self._publish_state(call)

    def _fail(self, call: Call, turn: TurnState, error: dict[str, str]) -> None:
        self._set_error(call, error)
        text = f"{error['message']} {error['fix']}".strip()
        self._publish("manager.caption", {"turn_id": turn.turn_id, "role": "manager", "text": text, "final": True})

    async def _execute(self, call: Call, turn: TurnState) -> None:
        episode, first, recap = await self._admit(turn.episode_id)
        turn.episode_id = episode.id
        first_turn = first or not any(m.message.role == "user" for m in self.store.messages(episode.id))
        memory = memory_mod.read_memory() if first_turn else None
        rows = self.world()
        pending = self._pending_refs()
        snapshot = delta = None
        if first or self.baseline is None or self.baseline_episode != episode.id:
            snapshot = ctx.snapshot_text(rows, now=self.clock())
        else:
            delta = [*ctx.pending_delta(self.pending_baseline or {}, pending), *ctx.delta_text(self.baseline, rows)]
        self.baseline, self.baseline_episode = ctx.remember(rows), episode.id
        self.pending_baseline = pending
        voice_block = turn.voice_transcript
        if voice_block is None and self._voice_carry:
            voice_block = voice_context_mod.transcript_block(self._take_voice_carry()) or None
        text = ctx.turn_input(
            utterance=turn.heard, source=turn.source, snapshot=snapshot, delta=delta, recap=recap,
            memory=memory, voice_transcript=voice_block,
            view=self._view_for_turn(call), dismissed=self.stage.take_dismissed(),
            extra=[("This turn was started by a notification, not by the user speaking. You may inform and ask; "
                    "you may not act.")] if not turn.authority else None)
        call.preview = None
        self._preview(call, text, "Input", force=True)
        subscription = self.bus.open()
        pump = asyncio.ensure_future(self._pump(call, turn, subscription, episode.id))
        try:
            if turn.cancelled:
                return
            if turn.local is not None and await self._execute_local(episode.id, turn, text):
                return
            started = self.runtime.prompt(episode.id, text)
            turn.runtime_turn_id = started["turn_id"]
            task = self.runtime.turns.get(episode.id)
            if task is not None:
                await asyncio.wait({task})
        finally:
            subscription.close()
            await asyncio.gather(pump, return_exceptions=True)
        record = self.store.turn(turn.runtime_turn_id) if turn.runtime_turn_id else None
        if record is None:
            return
        if record["status"] == "failed":
            self._fail(call, turn, self._error_for(record.get("error") or {}))
        elif record["status"] == "completed":
            self._set_error(call, None)

    async def _execute_local(self, episode_id: str, turn: TurnState, text: str) -> bool:
        """Tier 1: run the picked action through the ordinary Manager tool; True when it succeeded and is recorded.

        A refusal or error returns False with nothing appended, and the caller runs the normal Luna turn.
        """
        action = turn.local
        tools = self.tools
        try:
            if action.action == "answer":
                await tools.answer_question({"handle": action.handle, "question": action.request_id, "answers": [
                    {"question_id": action.question_id, "selected": [action.option_id]}]})
                sentence = f"Answered {action.handle}: {action.label}."
            elif action.action == "decide":
                await tools.decide_approval({"handle": action.handle, "approval": action.request_id,
                                             "allow": bool(action.allow)})
                sentence = f"{'Allowed' if action.allow else 'Denied'} {action.handle} to {action.summary}."
            elif action.action == "relay":
                await tools.send_to_session({"handle": action.handle, "text": turn.heard})
                sentence = f"Sent your words to {action.handle}."
            else:
                return False
        except Exception as exc:  # noqa: BLE001 - the tool already audited it; Luna takes the turn
            log.info("tier-1 action refused: %s", exc)
            return False
        sentence = redact(sentence)
        for role, content in (("user", text), ("assistant", sentence)):
            stored = self.store.append_message(episode_id, Message(role, (Text(content),)))
            self.runtime._publish_message(episode_id, stored)
        return True

    @staticmethod
    def _error_for(error: dict[str, Any]) -> dict[str, str]:
        kind = str(error.get("kind") or "")
        message = str(error.get("message") or "the Manager's model failed")
        if kind == "auth":
            return {"code": "model_unavailable", "message": message,
                    "fix": "Sign in again with nexus login, or choose another model in Settings, Manager."}
        if kind == "provider":
            return {"code": "model_failed", "message": message,
                    "fix": "Try again in a moment, or choose another model in Settings, Manager."}
        return {"code": "model_unavailable", "message": message,
                "fix": "Choose a model in Settings, Manager."}

    def _preview(self, call: Call, text: str, source: str, *, tool: dict[str, Any] | None = None,
                 force: bool = False) -> None:
        """A bounded debug excerpt, never a conversation/history surface."""
        if self.call is not call or not call.active:
            return
        clean = redact(text)
        lines = [part for line in clean.splitlines() for part in textwrap.wrap(line, 100)]
        previous_tool = (call.preview or {}).get("tool")
        call.preview = {"source": source, "lines": lines[-3:], "clipped": len(lines) > 3,
                        "text": clean[-12000:], "details_clipped": len(clean) > 12000,
                        "tool": tool if tool is not None else previous_tool}
        now = self.clock()
        if force or now - call.preview_at >= 0.15:
            call.preview_at = now
            self._publish("manager.preview", {"preview": call.preview})

    async def _pump(self, call: Call, turn: TurnState, subscription: Any, episode_id: str) -> None:
        """Turn the episode's streamed text into ``manager.speech``, one sentence at a time."""
        splitter = SentenceSplitter()
        fed = False
        preview_text = ""
        preview_source = "Response"

        def emit(sentence: str) -> None:
            if turn.muted or not call.active:
                return
            self._set_phase(call, "replying")
            sentence = redact(sentence)
            turn.spoken.append(sentence)
            self._publish("manager.speech", {"turn_id": turn.turn_id, "seq": turn.seq, "text": sentence,
                                             "urgent": False})
            turn.seq += 1

        while (event := await subscription.get()) is not None:
            if event.get("session_id") != episode_id:
                continue
            data = event.get("data") or {}
            kind = event["type"]
            if kind in ("text_delta", "reasoning_delta"):
                source = "Response" if kind == "text_delta" else "Reasoning"
                if source != preview_source:
                    preview_text = ""
                preview_source = source
                preview_text += str(data.get("text") or "")
                self._preview(call, preview_text, source)
            elif kind in ("tool_start", "tool_end"):
                tool_call = data.get("call") or {}
                args = data.get("args", tool_call.get("arguments", {}))
                if isinstance(args, str):
                    try:
                        args = json.loads(args)
                    except ValueError:
                        pass
                arguments = redact(json.dumps(args, ensure_ascii=False, indent=2))
                tool = {"name": tool_call.get("name", "tool"), "arguments": arguments[:4096],
                        "clipped": len(arguments) > 4096, "status": "running" if kind == "tool_start" else "done"}
                if kind == "tool_end":
                    result = data.get("result") or {}
                    tool["status"] = "failed" if result.get("is_error") else "done"
                    self._preview(call, str(result.get("output") or ""), "Tool result", tool=tool, force=True)
                else:
                    self._preview(call, preview_text, preview_source, tool=tool, force=True)
            if kind == "text_delta":
                fed = True
                for sentence in splitter.feed(str(data.get("text") or "")):
                    emit(sentence)
            elif event["type"] == "message.added" and data.get("role") == "assistant":
                if not fed:  # a provider that sent the text whole, without deltas
                    whole = "".join(p.get("text", "") for p in data.get("parts", []) if p.get("type") == "text")
                    for sentence in splitter.feed(whole):
                        emit(sentence)
                for sentence in splitter.flush():
                    emit(sentence)
                fed = False
                self._preview(call, preview_text or "".join(p.get("text", "") for p in data.get("parts", []) if p.get("type") == "text"), preview_source, force=True)

    def _pending_refs(self) -> dict[str, tuple[str, str]]:
        """Pending approvals and questions now, as id -> (kind, handle), for the next turn's delta."""
        runtime, refs = self.runtime, {}

        def add(kind: str, item_id: str, session_id: str) -> None:
            session = self.store.session(session_id)
            if session is None or self.store.is_hidden(session_id) or session.kind == "manager":
                return
            refs[item_id] = (kind, self.retriever.handle_for(session))

        for approval_id, (session_id, _, _) in runtime.approvals.items():
            add("approval", approval_id, session_id)
        for question_id, request in runtime.questions.items():
            add("question", question_id, request.session_id)
        return refs

    def _view_for_turn(self, call: Call) -> str | None:
        """One sentence about the holder's screen, only when it changed since it was last told."""
        view = self.holder_view.current(call.stream_id)
        key = (view.project, view.session, view.panel) if view else None
        if key == self.told_view and self.told_view is not None:
            return None
        if view is None and self.told_view is None:
            self.told_view = None
            return ctx.view_line(None, names={})
        self.told_view = key
        return ctx.view_line(view.as_dict() if view else None, names=self._view_names(view))

    def _view_names(self, view: View | None) -> dict[str, str]:
        names: dict[str, str] = {}
        if view is None:
            return names
        project = self.store.project(view.project) if view.project else None
        if project is not None:
            names["project"] = project.name
        session = self.store.session(view.session) if view.session else None
        if session is not None and session.kind == "user":
            names["session"] = session.title
            names["handle"] = self.retriever.handle_for(session)
        return names

    # -- episodes -------------------------------------------------------------

    def _episode_id(self) -> str | None:
        return self.store.preference(EPISODE_PREF)

    def current_episode(self) -> Session | None:
        sessions = self.episodes()
        return max(sessions, key=lambda session: session.created) if sessions else None

    def episodes(self) -> list[Session]:
        """Every Manager episode, newest first."""
        return self.store.sessions(kind="manager")

    def context_view(self) -> dict[str, Any]:
        """The Manager's context for the clients' read-only debug modal (docs/manager.md)."""
        return ctx.debug_document(self.store, self.current_episode(), self.episodes())

    def _project(self) -> Project:
        path = home() / "manager"
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
        project, _ = self.store.project_for_path(str(path), "Manager", hidden=True)
        return project

    def _mcp_snapshot(self) -> dict[str, Any]:
        """The global MCP servers frozen into a new Manager episode (never project-scoped servers)."""
        mcp = self.runtime.mcp
        names = list(mcp.names())
        if not names:
            return {"servers": [], "unavailable": {}, "off": [], "scopes": {}, "listing": ""}
        full, limit = ConfigFile().mcp_modes()
        connections = getattr(mcp, "connections", {}) or {}
        listing_fn = getattr(mcp, "listing", None)
        if callable(listing_fn):
            listing = listing_fn(names, full=full, max_listed=limit)
        else:
            from ..mcp import bridge
            from ..mcp.manager import McpManager

            connected = {n: connections[n] for n in names
                         if n in connections and getattr(connections[n], "state", None) == "connected"}
            listing = (McpManager.listing_connections(connected, full=full, max_listed=limit) if connected
                       else bridge.fence("\n".join(names), server="mcp", kind="tool-list"))
        unavailable = {n: getattr(connections.get(n), "error", None) or "not connected"
                        for n in names if n not in connections or getattr(connections[n], "state", None) != "connected"}
        return {"servers": names, "unavailable": unavailable, "off": [],
                "scopes": {n: "global" for n in names}, "listing": listing}

    async def _connect_global_mcp(self) -> None:
        """Bring the enabled global MCP servers online before freezing a new episode, as ordinary sessions do."""
        mcp = self.runtime.mcp
        names = mcp.names()
        if not names:
            return
        try:
            await mcp.connect_all(names)
        except asyncio.CancelledError:
            raise
        except Exception as exc:  # noqa: BLE001 - a failing server must not block the episode
            log.warning("manager MCP connect failed: %s", exc)

    def _snapshot(self, ref: str) -> dict[str, Any]:
        from .tools import definitions

        defs = definitions()
        mcp = self._mcp_snapshot()
        if mcp["servers"]:
            from .. import mcp as mcp_files
            from ..runtime import Runtime

            defs = [*defs, *(Runtime._mcp_definition(name, mcp["listing"]) for name in mcp_files.MCP_TOOLS)]
        return {"version": 1, "origin": "manager", "created": time.time(), "kind": "manager",
                "agent": {"name": "manager", "model": ref, "effort": self.settings()["effort"], "steps": MAX_STEPS, "source": "builtin",
                          "path": None, "fingerprint": "builtin"},
                "tools": [d["name"] for d in defs], "tool_definitions": {d["name"]: d for d in defs},
                "mcp": mcp, "system_prompt": self._prompt(), "directory": str(home() / "manager")}

    @staticmethod
    def _prompt() -> str:
        from .prompt import PROMPT

        return PROMPT

    def _new_episode(self, ref: str, *, continued_from: str | None = None) -> Session:
        project = self._project()
        session = self.store.create_session(
            project, title="Manager", agent="manager", model=ref, effort=self.settings()["effort"], permission="allow", kind="manager",
            snapshot=self._snapshot(ref), directory=project.path, continued_from=continued_from)
        self.store.set_preference(EPISODE_PREF, session.id)
        self.baseline = None
        self.pending_baseline = None
        self.bus.publish("session.created", self.session_json(session), session_id=session.id)
        self.bus.publish("manager.session", {"session": self.session_json(session)})
        return session

    async def _admit(self, target_id: str | None = None) -> tuple[Session, bool, str | None]:
        """The episode this turn runs in, whether it is a fresh one, and the recap it starts from."""
        settings = self.settings()
        ref = settings["model"]
        episode = self.store.session(target_id) if target_id is not None else self.current_episode()
        if target_id is not None and (episode is None or episode.kind != "manager" or episode.archived):
            raise ValueError("the selected Manager session is unavailable")
        if episode is None or episode.archived:
            recap = (await self.recap(episode)).text() if episode is not None else None
            continued_from = episode.id if episode is not None else None
            await self._connect_global_mcp()
            return self._new_episode(ref, continued_from=continued_from), True, recap
        if episode.model != ref or episode.effort != settings["effort"]:
            self.store.update_session(episode.id, model=ref, effort=settings["effort"])
            episode = self.store.session(episode.id) or episode
        return episode, False, None

    async def recap(self, episode: Session) -> ctx.Recap:
        """Written before the episode closes: deterministic parts always, a same-model narrative if it works."""
        open_items = [f"{kind} {item_id} was shown and has no answer yet"
                      for item_id, (kind, _) in self._open_presented().items()]
        recap = ctx.build_recap(self.store, episode.id, audit=self.store.audit(limit=200), open_items=open_items)
        material = ctx.narrative_material(self.store, episode.id)
        if material:
            try:
                recap.narrative = (await (self.narrator or self._default_narrator())(material)).strip()
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # noqa: BLE001 - the deterministic parts are enough
                log.warning("manager recap narrative failed: %s", exc)
        return recap

    def _default_narrator(self) -> Narrator:
        from .. import oneshot
        from .. import runtime as runtime_module

        async def write(material: str) -> str:
            provider, model = runtime_module.provider_for(self.settings()["model"])
            request = Request(model=model, instructions=ctx.NARRATIVE_INSTRUCTION,
                              messages=(Message("user", (Text(material),)),), tools=(), reasoning_effort=None,
                              conversation_id="manager-recap")
            return str((await oneshot.ask(provider, request))["text"])

        return write

    def _open_presented(self) -> dict[str, tuple[str, str]]:
        open_items: dict[str, tuple[str, str]] = {}
        for item_id in self.presented:
            if item_id in self.runtime.approvals:
                open_items[item_id] = ("approval", item_id)
            elif item_id in self.runtime.questions:
                open_items[item_id] = ("question", item_id)
        return open_items

    # -- the world: sessions, facts, states ---------------------------------

    def facts(self, sessions: list[Session]) -> dict[str, SessionFacts]:
        """Live facts for each session; roots roll their whole tree up, as the clients' rail counts do.

        Core has no unread source (it is a client-side notion), so ``unread`` is reported as ``False``:
        a settled session is ``idle``, and ``finished_unread`` is never produced here.
        """
        runtime = self.runtime
        approvals = Counter(sid for sid, _, _ in runtime.approvals.values())
        questions = Counter(q.session_id for q in runtime.questions.values())
        escalated = {sid for sid, blocks in runtime.escalations.items() if blocks}
        busy = set(runtime.turns)
        failed = {row["session_id"] for row in self.store.db.execute(
            "select session_id from turn t where status = 'failed'"
            " and started = (select max(started) from turn where session_id = t.session_id)")}
        children: dict[str, list[str]] = {}
        for session in sessions:
            if session.parent_id:
                children.setdefault(session.parent_id, []).append(session.id)

        def tree(session_id: str) -> list[str]:
            out, stack = [], [session_id]
            while stack:
                current = stack.pop()
                out.append(current)
                stack.extend(children.get(current, ()))
            return out

        facts: dict[str, SessionFacts] = {}
        for session in sessions:
            members = tree(session.id) if session.parent_id is None else [session.id]
            facts[session.id] = SessionFacts(
                pending_approvals=sum(approvals[m] for m in members),
                pending_questions=sum(questions[m] for m in members),
                escalations=sum(1 for m in members if m in escalated),
                failed=session.id in failed, busy=any(m in busy for m in members), unread=False)
        return facts

    def states(self, sessions: list[Session]) -> dict[str, str]:
        facts = self.facts(sessions)
        return {s.id: session_state(s, facts[s.id]).state for s in sessions}

    def world(self, project: Project | None = None, *, roots_only: bool = True) -> list[WorldRow]:
        sessions = self.store.sessions(project.id if project else None)
        all_sessions = sessions if project is None else self.store.sessions()
        states = self.states(all_sessions)
        names = {p.id: p.name for p in self.store.projects()}
        rows = []
        for session in sessions:
            if roots_only and session.parent_id is not None:
                continue
            rows.append(WorldRow(
                session_id=session.id, handle=self.retriever.handle_for(session), title=session.title,
                project=names.get(session.project_id, Path(session.directory).name),
                state=states.get(session.id, "unknown"), updated=session.updated, archived=bool(session.archived)))
        return rows

    # -- what Runtime asks of the Manager ------------------------------------------

    def build_agent(self, session: Session, *, refresh: bool = True) -> Agent:
        from .. import runtime as runtime_module

        ref = session.model
        if not ref:
            raise ValueError("no model selected; set [manager] model")
        provider, model = runtime_module.provider_for(ref)  # an unavailable model fails the turn visibly: no fallback
        runtime = self.runtime
        snapshot = self.store.snapshot(session.id) or {}
        frozen = snapshot.get("tool_definitions") or {}
        built = {tool.spec.name: tool
                 for tool in self.tools.build(mcp=bool((snapshot.get("mcp") or {}).get("servers")))}
        if frozen:
            from ..llmhub.types import ToolSpec
            from ..tools.base import Tool

            tools = tuple(Tool(ToolSpec(name, definition["description"], definition["parameters"]), built[name].run)
                          for name, definition in frozen.items() if name in built)
        else:
            tools = tuple(built.values())
        return Agent(
            provider, model=model, workspace=Path(session.directory), tools=tools,
            instructions=snapshot.get("system_prompt", self._prompt()), reasoning_effort=session.effort, max_steps=MAX_STEPS,
            messages=[m.message for m in self.store.messages(session.id)], conversation_id=session.id,
            retry_policy=runtime.retry_policy, model_ref=ref, fallback_models=[],
            render=lambda message: runtime.render_media(message, model))

    def session_json(self, session: Session) -> dict[str, Any]:
        """A minimal description of a Manager episode."""
        return {"id": session.id, "project_id": None, "directory": session.directory,
                "title": session.title, "agent": session.agent, "kind": session.kind, "parent_id": None, "fork": None,
                "model": session.model, "model_source": "session", "effort": session.effort,
                "effort_source": "session" if session.effort else "provider",
                "tools": (self.store.snapshot(session.id) or {}).get("tools", self._tool_names()),
                "disabled_tools": [], "status": "busy" if session.id in self.runtime.turns else "idle",
                "archived": bool(session.archived), "revision": session.revision, "continued_from": session.continued_from,
                "created": session.created, "updated": session.updated,
                "last_user_message_at": session.last_user_message_at,
                "run_started_at": session.run_started_at, "children": []}

    def _tool_names(self) -> list[str]:
        from .tools import definitions

        return [d["name"] for d in definitions()]

    # -- topic lines -----------------------------------------------------------------

    def enable_topics(self) -> None:
        """Write topic lines with the Manager's model. Called once the Manager is on; a test may set ``topics.writer``."""
        if self.topics.writer is None:
            async def write(session: Session, body: str) -> str:
                return await model_writer(self.settings()["model"])(session, body)

            self.topics.writer = write

    def after_turn(self, session_id: str) -> None:
        """A session's turn finished: refresh its topic line if the Manager is on and the topic moved."""
        if not self.settings()["enabled"]:
            return
        self.enable_topics()
        self.topics.schedule([session_id])

    async def shutdown(self) -> None:
        if self.call is not None and self.call.active:
            async with self._lock:
                retired = self._retire(self.call, publish=False) if self.call.active else None
            if retired is not None:
                await self._teardown(retired)
        await self.topics.drain()
