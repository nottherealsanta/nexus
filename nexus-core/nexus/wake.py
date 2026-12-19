"""In-memory wake-word listener lease and global speech playback state (plan 83, Core side).

The wake listener is a small sibling of the recorder's capture lease: one client at a time may hold
it, bound to a connected event stream and a bearer token that Core stores only as a SHA-256 hash.
Latest acquire wins (the client that just gained focus), so a takeover replaces the previous holder.
Leases expire after 20 s without a heartbeat (nominal every 5 s); a detached stream gets the
recorder's 20 s rebind grace before expiry. Nothing here is persisted across a Core restart.

All events are global and live-only (`durable=False`): `wake.listener`, `wake.detected` and
`voice.playback`. Public state and events never contain the lease token or the bound stream id.
"""
from __future__ import annotations

import asyncio
import hashlib
import hmac
import json
import logging
import math
import random
import re
import secrets
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from .runtime import Conflict

log = logging.getLogger(__name__)

LEASE_TTL_SECONDS = 20.0
DETACH_GRACE_SECONDS = 20.0
HEARTBEAT_SECONDS = 5.0
SWEEP_INTERVAL_SECONDS = 0.5
MAX_WAKE_JSON = 64 * 1024
MAX_AT_LENGTH = 128
PHRASES = frozenset({"nexus", "hey_nexus"})

_IDENTIFIER = re.compile(r"[\x21-\x7e]{1,128}")
_TOKEN = re.compile(r"[\x21-\x7e]{16,512}")


def _hash_token(token: str) -> str:
    return hashlib.sha256(token.encode("utf-8")).hexdigest()


def _matches(token: Any, digest: str | None) -> bool:
    if not isinstance(token, str) or not isinstance(digest, str):
        return False
    return hmac.compare_digest(_hash_token(token), digest)


def _identifier(value: Any, name: str) -> str:
    if not isinstance(value, str) or not _IDENTIFIER.fullmatch(value):
        raise ValueError(f"{name} must be 1-128 printable ASCII characters")
    return value


def _token(value: Any) -> str:
    if not isinstance(value, str) or not _TOKEN.fullmatch(value):
        raise ValueError("token must be a valid wake listener token")
    return value


@dataclass
class _Listener:
    client_id: str
    stream_id: str
    token_hash: str
    acquired_at: float
    last_heartbeat: float
    expires_at: float
    detached_at: float | None = None

    def deadline(self) -> float:
        if self.detached_at is not None:
            return self.detached_at + DETACH_GRACE_SECONDS
        return self.expires_at


class WakeService:
    """One in-memory wake listener lease and the set of clients playing Nexus speech."""

    def __init__(
        self,
        bus: Any = None,
        streams: Any = None,
        *,
        clock: Callable[[], float] = time.time,
        monotonic: Callable[[], float] | None = None,
    ) -> None:
        self.bus = bus
        self.streams = streams
        self.clock = clock
        self.monotonic = monotonic if monotonic is not None else (
            time.monotonic if clock is time.time else clock)
        self._lock = threading.RLock()
        self._listener: _Listener | None = None
        self._on_hold: Callable[[bool], None] | None = None
        self._last_ack: str | None = None
        # stream_id -> client_id for streams currently playing Nexus speech
        self._playback: dict[str, str] = {}
        if streams is not None and hasattr(streams, "on_detach"):
            streams.on_detach(self.on_stream_detached)

    # -- public operations --------------------------------------------------------------------------------

    def listener_state(self) -> dict[str, Any]:
        with self._lock:
            self._sweep_locked(self.monotonic())
            return self._listener_state_locked()

    def set_hold_callback(self, callback: Callable[[bool], None] | None) -> None:
        """Called when a listener lease is acquired (True) or released/expires (False)."""
        with self._lock:
            self._on_hold = callback

    def acquire(self, client_id: str, stream_id: str) -> dict[str, Any]:
        client_id = _identifier(client_id, "client_id")
        stream_id = _identifier(stream_id, "stream_id")
        with self._lock:
            registry_client = self._registry_client(stream_id)
            if registry_client is not None:
                if registry_client != client_id:
                    raise Conflict("the event stream reports a different client label",
                                   code="client_mismatch")
                client_id = registry_client
            now = self.monotonic()
            self._sweep_locked(now)
            was_held = self._listener is not None
            token = secrets.token_urlsafe(32)
            self._listener = _Listener(
                client_id=client_id,
                stream_id=stream_id,
                token_hash=_hash_token(token),
                acquired_at=self.clock(),
                last_heartbeat=now,
                expires_at=now + LEASE_TTL_SECONDS,
            )
            self._publish_listener_locked()
            if not was_held:
                self._notify_hold(True)
            return {
                "token": token,
                "lease_seconds": LEASE_TTL_SECONDS,
                "heartbeat_seconds": HEARTBEAT_SECONDS,
            }

    def heartbeat(self, token: Any) -> dict[str, Any]:
        token = _token(token)
        with self._lock:
            now = self.monotonic()
            self._sweep_locked(now)
            listener = self._listener
            if listener is None or not _matches(token, listener.token_hash):
                raise Conflict("this client is not the current wake listener holder", code="not_holder")
            if listener.detached_at is not None:
                raise Conflict("the listener stream detached; acquire the listener again",
                               code="stream_detached")
            listener.last_heartbeat = now
            listener.expires_at = now + LEASE_TTL_SECONDS
            return self._listener_state_locked()

    def release(self, token: Any) -> None:
        token = _token(token)
        with self._lock:
            self._sweep_locked(self.monotonic())
            listener = self._listener
            if listener is not None and _matches(token, listener.token_hash):
                self._listener = None
                self._publish_listener_locked()
                self._notify_hold(False)

    def require_holder(self, token: Any) -> None:
        token = _token(token)
        with self._lock:
            self._sweep_locked(self.monotonic())
            listener = self._listener
            if listener is None or not _matches(token, listener.token_hash):
                raise Conflict("this client is not the current wake listener holder", code="not_holder")

    def pick_acknowledgement(self, phrases: list[str]) -> str:
        """Pick a random phrase, avoiding the previous one when more than one is configured."""
        with self._lock:
            choices = phrases
            if len(phrases) > 1 and self._last_ack is not None:
                choices = [phrase for phrase in phrases if phrase != self._last_ack] or phrases
            chosen = random.choice(choices)
            self._last_ack = chosen
            return chosen

    def detect(self, token: Any, phrase: Any, score: Any, at: Any) -> None:
        token = _token(token)
        if phrase not in PHRASES:
            raise ValueError("phrase must be 'nexus' or 'hey_nexus'")
        if isinstance(score, bool) or not isinstance(score, (int, float)):
            raise TypeError("score must be a number between 0 and 1")
        score = float(score)
        if not math.isfinite(score) or not 0.0 <= score <= 1.0:
            raise ValueError("score must be a number between 0 and 1")
        if isinstance(at, bool):
            raise TypeError("at must be a client timestamp string or number")
        if isinstance(at, (int, float)):
            if not math.isfinite(float(at)):
                raise ValueError("at must be a finite timestamp")
        elif isinstance(at, str):
            if not 1 <= len(at) <= MAX_AT_LENGTH:
                raise ValueError(f"at must be 1-{MAX_AT_LENGTH} characters")
        else:
            raise TypeError("at must be a client timestamp string or number")
        with self._lock:
            self._sweep_locked(self.monotonic())
            listener = self._listener
            if listener is None or not _matches(token, listener.token_hash):
                raise Conflict("only the current wake listener holder may report a detection",
                               code="not_holder")
            client_id = listener.client_id
        data = {"client_id": client_id, "phrase": phrase, "score": score, "at": at}
        self._publish("wake.detected", data)
        log.info("wake detection phrase=%s score=%.4f at=%s", phrase, score, at)

    def playback_state(self) -> dict[str, Any]:
        with self._lock:
            self._sweep_locked(self.monotonic())
            return self._playback_state_locked()

    def set_playback(self, client_id: str, stream_id: str, playing: bool) -> dict[str, Any]:
        client_id = _identifier(client_id, "client_id")
        stream_id = _identifier(stream_id, "stream_id")
        if not isinstance(playing, bool):
            raise TypeError("playing must be a boolean")
        with self._lock:
            registry_client = self._registry_client(stream_id)
            if registry_client is not None:
                if registry_client != client_id:
                    raise Conflict("the event stream reports a different client label",
                                   code="client_mismatch")
                client_id = registry_client
            self._sweep_locked(self.monotonic())
            before = self._playback_state_locked()
            if playing:
                self._playback[stream_id] = client_id
            else:
                self._playback.pop(stream_id, None)
            after = self._playback_state_locked()
            if after != before:
                self._publish("voice.playback", after)
            return after

    def sweep(self) -> None:
        with self._lock:
            self._sweep_locked(self.monotonic())

    def on_stream_detached(self, stream_id: str) -> None:
        if not isinstance(stream_id, str):
            return
        with self._lock:
            now = self.monotonic()
            listener = self._listener
            if listener is not None and listener.stream_id == stream_id and listener.detached_at is None:
                listener.detached_at = now
            if self._playback.pop(stream_id, None) is not None:
                self._publish("voice.playback", self._playback_state_locked())

    async def run(self) -> None:
        while True:
            await asyncio.sleep(SWEEP_INTERVAL_SECONDS)
            self.sweep()

    # -- internals ----------------------------------------------------------------------------------------

    def _sweep_locked(self, now: float) -> None:
        listener = self._listener
        if listener is not None and now >= listener.deadline():
            self._listener = None
            self._publish_listener_locked()
            self._notify_hold(False)
        if self.streams is not None and hasattr(self.streams, "has_stream"):
            changed = False
            for stream_id in list(self._playback):
                if not self.streams.has_stream(stream_id):
                    del self._playback[stream_id]
                    changed = True
            if changed:
                self._publish("voice.playback", self._playback_state_locked())

    def _listener_state_locked(self) -> dict[str, Any]:
        listener = self._listener
        if listener is None:
            return {"holder_client_id": None, "since": None}
        return {"holder_client_id": listener.client_id, "since": listener.acquired_at}

    def _playback_state_locked(self) -> dict[str, Any]:
        client_ids = sorted(set(self._playback.values()))
        return {"playing": bool(client_ids), "client_ids": client_ids}

    def _publish_listener_locked(self) -> None:
        self._publish("wake.listener", self._listener_state_locked())

    def _publish(self, type_: str, data: dict[str, Any]) -> None:
        if self.bus is None:
            return
        try:
            self.bus.publish(type_, data, session_id=None, durable=False)
        except Exception:
            log.warning("wake event publish failed for %s", type_, exc_info=True)

    def _notify_hold(self, held: bool) -> None:
        callback = self._on_hold
        if callback is None:
            return
        try:
            callback(held)
        except Exception:
            log.warning("wake hold callback failed", exc_info=True)

    def _registry_client(self, stream_id: str) -> str | None:
        if self.streams is None:
            return None
        if hasattr(self.streams, "has_stream") and not self.streams.has_stream(stream_id):
            raise Conflict("the event stream is not connected; reconnect first", code="stream_closed")
        if hasattr(self.streams, "view_for"):
            view = self.streams.view_for(stream_id)
            if not isinstance(view, dict):
                raise Conflict("the event stream has no reported client label; report its view and retry",
                               code="stream_unbound")
            client_id = view.get("client_id")
            if not isinstance(client_id, str) or not _IDENTIFIER.fullmatch(client_id):
                raise Conflict("the event stream's client label is invalid", code="stream_unbound")
            return client_id
        return None


def _json(value: Any, *, status: int = 200) -> JSONResponse:
    return JSONResponse(value, status_code=status, headers={"cache-control": "no-store"})


async def _body(request: Request) -> dict[str, Any]:
    raw = await request.body()
    if len(raw) > MAX_WAKE_JSON:
        raise ValueError("request body too large")
    if not raw:
        return {}
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise TypeError("request body must be a JSON object")
    return data


def _text(data: dict[str, Any], name: str) -> str:
    value = data.get(name)
    if not isinstance(value, str):
        raise TypeError(f"{name} must be a string")
    return value


def routes(
    service: WakeService,
    wrap: Callable[[Callable[..., Any]], Callable[..., Any]],
    acknowledge: Callable[[], Any] | None = None,
) -> list[Route]:
    """The wake listener and speech playback HTTP surface."""

    async def listener(request: Request) -> Response:
        if request.method == "GET":
            return _json(service.listener_state())
        body = await _body(request)
        return _json(service.acquire(_text(body, "client_id"), _text(body, "stream_id")))

    async def heartbeat(request: Request) -> Response:
        body = await _body(request)
        return _json(service.heartbeat(body.get("token")))

    async def release(request: Request) -> Response:
        body = await _body(request)
        service.release(body.get("token"))
        return Response(status_code=204)

    async def detect(request: Request) -> Response:
        body = await _body(request)
        service.detect(body.get("token"), body.get("phrase"), body.get("score"), body.get("at"))
        return _json({"accepted": True}, status=202)

    async def acknowledge_route(request: Request) -> Response:
        body = await _body(request)
        if "token" in body:
            service.require_holder(body.get("token"))
        if acknowledge is None:
            return Response(status_code=204)
        return await acknowledge()

    async def playback(request: Request) -> Response:
        if request.method == "GET":
            return _json(service.playback_state())
        body = await _body(request)
        playing = body.get("playing")
        if not isinstance(playing, bool):
            raise TypeError("playing must be a boolean")
        return _json(service.set_playback(
            _text(body, "client_id"), _text(body, "stream_id"), playing))

    return [
        Route("/api/wake/listener", wrap(listener), methods=["GET", "POST"]),
        Route("/api/wake/listener/heartbeat", wrap(heartbeat), methods=["POST"]),
        Route("/api/wake/listener/release", wrap(release), methods=["POST"]),
        Route("/api/wake", wrap(detect), methods=["POST"]),
        Route("/api/wake/acknowledge", wrap(acknowledge_route), methods=["POST"]),
        Route("/api/voice/playback", wrap(playback), methods=["GET", "POST"]),
    ]
