"""The Nexus extension's channel to Core (plans 62.4 and 62.5).

Only Nexus Chromium loads the extension. At each launch Core writes `config.json` into the copied extension
(`{"core": "http://127.0.0.1:<port>", "token": <random per launch>}`); the extension's service worker keeps a
WebSocket to `/api/browser/ext/connect` (first frame `{"type": "hello", "token": …}`) and posts point-and-comment
messages to `/api/browser/ext/comment` with the token as a bearer. The token is never the main API token and the
main token is never accepted on these routes. Core pushes `{"type": "state", "targets": {<targetId>: {session,
title, working}}, "control": null}`: the owned CDP targets of the Nexus browser (`control` is reserved for 62.6's
take-control banner). The extension maps its own Chrome tab ids to those target ids with `chrome.debugger.getTargets`
(no attach, so no infobar), so a page can neither claim another session's tab nor see the token.
"""
from __future__ import annotations

import asyncio
import contextlib
import hmac
import ipaddress
import json
import math
import re
import secrets
from collections.abc import Callable
from typing import Any
from urllib.parse import urlsplit

PING_SECONDS = 20.0  # the extension pings this often, which keeps its MV3 service worker alive
HELLO_TIMEOUT = 5.0
MAX_PINS = 20
MAX_IMAGE_B64 = 8 * 1024 * 1024 * 4 // 3 + 64
ORIGIN = "browser"  # the message `origin` clients label `via Browser`
IMAGE_MIMES = ("image/png", "image/jpeg", "image/webp")
_SPACE = re.compile(r"\s+")


def is_loopback(host: str | None) -> bool:
    try:
        return ipaddress.ip_address(host or "").is_loopback
    except ValueError:
        return False


def _line(value: Any, limit: int) -> str:
    """One short line of untrusted page text: whitespace collapsed, quotes softened, truncated."""
    text = _SPACE.sub(" ", str(value if value is not None else "")).strip().replace('"', "'")
    return text if len(text) <= limit else text[: limit - 1].rstrip() + "…"


def _number(value: Any) -> int:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or math.isnan(value) or abs(value) > 1e7:
        raise ValueError("pin position and size must be numbers")
    return round(value)


def comment_message(body: Any) -> tuple[str, str, list[dict[str, str]]]:
    """`(target, text, images)` for a point-and-comment post; raises ValueError on a malformed one.

    The text is exactly what the model reads and the timeline shows:
    `Browser comment on <url> ("<title>"):` then one line per pin, `<n>. <selector> — <role> "<text>" at x,y w×h:
    <comment>` (a dragged region has no selector: `<n>. region at x,y w×h: <comment>`)."""
    if not isinstance(body, dict):
        raise TypeError("body must be an object")
    target = body.get("target")
    if not isinstance(target, str) or not target or len(target) > 128:
        raise ValueError("target must be the tab's CDP target id")
    pins = body.get("pins")
    if not isinstance(pins, list) or not 1 <= len(pins) <= MAX_PINS:
        raise ValueError(f"pins must hold 1 to {MAX_PINS} entries")
    lines = []
    for index, pin in enumerate(pins, 1):
        if not isinstance(pin, dict):
            raise TypeError("each pin must be an object")
        x, y, w, h = (_number(pin.get(key)) for key in ("x", "y", "w", "h"))
        comment = _line(pin.get("comment"), 2000)
        selector = _line(pin.get("selector"), 200)
        if pin.get("region") or not selector:
            what = "region"
        else:
            role, name = _line(pin.get("role"), 40), _line(pin.get("name"), 80)
            what = " ".join(part for part in (selector + (f" — {role}" if role else ""), f'"{name}"' if name else "") if part)
        lines.append(f"{index}. {what} at {x},{y} {w}×{h}:" + (f" {comment}" if comment else ""))
    if not any(isinstance(p, dict) and _line(p.get("comment"), 1) for p in pins):
        raise ValueError("write a comment on at least one pin")
    text = f'Browser comment on {_line(body.get("url"), 500)} ("{_line(body.get("title"), 120)}"):\n' + "\n".join(lines)
    images: list[dict[str, str]] = []
    image = body.get("image")
    if image is not None:
        if not isinstance(image, dict) or image.get("mime") not in IMAGE_MIMES or not isinstance(image.get("data"), str) \
                or not image["data"] or len(image["data"]) > MAX_IMAGE_B64:
            raise ValueError("image must be {mime: png|jpeg|webp, data: base64} of at most 8 MiB")
        ext = image["mime"].partition("/")[2].replace("jpeg", "jpg")
        images.append({"name": f"browser-comment.{ext}", "data_url": f"data:{image['mime']};base64,{image['data']}"})
    return target, text, images


class ExtensionHub:
    """The token, the connected service workers and the state pushed to them. `state()` computes the current
    `targets` (called from the push loop and on `poke()`); nothing is pushed unless it changed."""

    def __init__(self, state: Callable[[], dict[str, Any]], interval: float = 1.0) -> None:
        self.state = state
        self.interval = interval
        self.token: str | None = None
        self.core_url = ""  # the daemon's URL; the extension always gets its loopback form
        self.sockets: set[Any] = set()
        self.on_input: Callable[[str], None] = lambda target: None  # the user did something in a controlled page
        self._last: str | None = None
        self._task: asyncio.Task[None] | None = None

    def loopback_url(self) -> str:
        port = urlsplit(self.core_url).port
        return f"http://127.0.0.1:{port}" if port else ""

    def new_launch(self) -> dict[str, str]:
        """A fresh token for a new browser launch (the old one stops working) and the `config.json` to write."""
        self.token = secrets.token_urlsafe(32)
        return {"core": self.loopback_url(), "token": self.token}

    def revoke(self) -> None:
        """The browser is gone: its token stops working and its sockets close."""
        self.token = None
        sockets, self.sockets = list(self.sockets), set()
        self._last = None
        if _running():
            for ws in sockets:
                task = asyncio.get_running_loop().create_task(self._close(ws))
                task.add_done_callback(lambda t: t.exception() if not t.cancelled() else None)

    @staticmethod
    async def _close(ws: Any) -> None:
        with contextlib.suppress(Exception):
            await ws.close(code=4401)

    def authorized(self, given: str | None) -> bool:
        return bool(self.token) and isinstance(given, str) and hmac.compare_digest(given, self.token or "")

    @property
    def connected(self) -> bool:
        return bool(self.sockets)

    def snapshot(self) -> dict[str, Any]:
        return {"type": "state", "control": None, **self.state()}

    async def serve(self, ws: Any) -> None:
        """One service-worker connection: hello with the token, then state out, pings in."""
        client = getattr(ws, "client", None)
        if not is_loopback(getattr(client, "host", None)):
            await ws.close(code=4403)
            return
        await ws.accept()
        try:
            hello = await asyncio.wait_for(ws.receive_json(), HELLO_TIMEOUT)
        except Exception:  # noqa: BLE001 - no frame, not JSON, or the peer left
            with contextlib.suppress(Exception):
                await ws.close(code=4401)
            return
        if not isinstance(hello, dict) or hello.get("type") != "hello" or not self.authorized(hello.get("token")):
            await ws.close(code=4401)
            return
        self.sockets.add(ws)
        self._ensure_task()
        try:
            with contextlib.suppress(Exception):  # a disconnect: the worker reconnects
                await ws.send_json(self.snapshot())
                while True:
                    message = await ws.receive_json()
                    if isinstance(message, dict) and message.get("type") == "ping":
                        await ws.send_json({"type": "pong"})
                    elif isinstance(message, dict) and message.get("type") == "input" and isinstance(message.get("target"), str):
                        self.on_input(message["target"])
        finally:
            self.sockets.discard(ws)

    def _ensure_task(self) -> None:
        if self._task is None or self._task.done():
            self._task = asyncio.get_running_loop().create_task(self._loop(), name="browser-ext-push")

    async def _loop(self) -> None:
        while self.sockets:
            with contextlib.suppress(Exception):
                await self.push()
            await asyncio.sleep(self.interval)

    async def push(self, force: bool = False) -> None:
        if not self.sockets:
            return
        payload = self.snapshot()
        encoded = json.dumps(payload, sort_keys=True)
        if encoded == self._last and not force:
            return
        self._last = encoded
        for ws in list(self.sockets):
            try:
                await ws.send_json(payload)
            except Exception:  # noqa: BLE001
                self.sockets.discard(ws)

    def poke(self) -> None:
        """Something that changes the state happened: push now rather than at the next tick."""
        if self.sockets and _running():
            task = asyncio.get_running_loop().create_task(self.push())
            task.add_done_callback(lambda t: t.exception() if not t.cancelled() else None)

    async def close(self) -> None:
        task, self._task = self._task, None
        if task is not None:
            task.cancel()
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await task
        for ws in list(self.sockets):
            await self._close(ws)
        self.sockets.clear()


def _running() -> bool:
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        return False
    return True
