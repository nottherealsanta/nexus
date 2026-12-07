"""The Nexus extension's channel to Core (plans 62.4 and 62.5).

Only Nexus Browser loads the extension. At each launch Core writes `config.json` into the copied extension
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

from .llmhub.types import Text

PING_SECONDS = 20.0  # the extension pings this often, which keeps its MV3 service worker alive
HELLO_TIMEOUT = 5.0
MAX_PINS = 20
MAX_GROUP_ELEMENTS = 20
MAX_IMAGE_B64 = 8 * 1024 * 1024 * 4 // 3 + 64
ORIGIN = "browser"  # the message `origin` clients label `via Browser`
IMAGE_MIMES = ("image/png", "image/jpeg", "image/webp")
_SPACE = re.compile(r"\s+")
_CONTROL = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")


def is_loopback(host: str | None) -> bool:
    try:
        return ipaddress.ip_address(host or "").is_loopback
    except ValueError:
        return False


def _line(value: Any, limit: int) -> str:
    """One short line of untrusted page text: whitespace collapsed, quotes softened, truncated."""
    text = _SPACE.sub(" ", str(value if value is not None else "")).strip().replace('"', "'")
    return text if len(text) <= limit else text[: limit - 1].rstrip() + "…"


def _html(value: Any, limit: int = 400) -> str:
    """One line of untrusted element HTML: whitespace collapsed, control characters dropped, clipped.

    Unlike `_line` it keeps quotes, so the snippet stays readable as HTML; it is still page data, never markup
    Core interprets.
    """
    text = _CONTROL.sub("", _SPACE.sub(" ", str(value if value is not None else "")).strip())
    return text if len(text) <= limit else text[: limit - 1].rstrip() + "…"


def _label(value: str, limit: int = 40) -> str:
    """A chip label, at most about 40 characters."""
    return value if len(value) <= limit else value[: limit - 1].rstrip() + "…"


def _number(value: Any) -> int:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or math.isnan(value) or abs(value) > 1e7:
        raise ValueError("pin position and size must be numbers")
    return round(value)


def comment_message(body: Any, *, owner_title: str | None = None) -> tuple[str, list[Text], list[dict[str, str]]]:
    """`(target, parts, images)` for a point-and-comment post; raises ValueError on a malformed one.

    The parts are what the model reads and the timeline shows, in order: a visible text part per pin with the
    (optional) tab owner and the user's comment, then that pin's collapsed chip holding the element or region
    info. The model reads each chip's `text`; clients show its short `label`. `owner_title` names the tab's owner
    when the message goes to a root session instead, adding `in <owner_title>'s tab`."""
    if not isinstance(body, dict):
        raise TypeError("body must be an object")
    target = body.get("target")
    if not isinstance(target, str) or not target or len(target) > 128:
        raise ValueError("target must be the tab's CDP target id")
    pins = body.get("pins")
    if not isinstance(pins, list) or not 1 <= len(pins) <= MAX_PINS:
        raise ValueError(f"pins must hold 1 to {MAX_PINS} entries")
    where = f" in {_line(owner_title, 80)}'s tab" if owner_title else ""
    header = f'Browser comment on {_line(body.get("url"), 500)} ("{_line(body.get("title"), 120)}"){where}:'
    parts: list[Text] = []
    for index, pin in enumerate(pins, 1):
        if not isinstance(pin, dict):
            raise TypeError("each pin must be an object")
        x, y, w, h = (_number(pin.get(key)) for key in ("x", "y", "w", "h"))
        comment = _line(pin.get("comment"), 2000)
        selector = _line(pin.get("selector"), 200)
        kind = pin.get("kind") or ("region" if pin.get("region") else "element")
        if kind not in ("element", "region", "group", "text"):
            raise ValueError("a pin kind must be element, region, group or text")
        role, name = _line(pin.get("role"), 40), _line(pin.get("name"), 80)
        if kind == "region" or (kind == "element" and not selector):
            label = _label(f"region {x},{y} {w}×{h}")
            chip = f"[region {index}: at {x},{y} {w}×{h}]"
        elif kind == "text":
            selected = _line(pin.get("text"), 2000)
            if not selected:
                raise ValueError("a text pin needs the selected text")
            label = _label(f'text: "{selected}"')
            chip = f'[text {index}: "{selected}" · at {x},{y} {w}×{h}'
            what = " · ".join(part for part in (
                f"selector {selector}" if selector else "",
                f"role {role}" if role else "",
                f'"{name}"' if name else "",
            ) if part)
            if what:
                chip += f"\nin {what}"
            chip += "]"
        elif kind == "group":
            members = pin.get("elements")
            if not isinstance(members, list) or not 1 <= len(members) <= MAX_GROUP_ELEMENTS:
                raise ValueError(f"a group pin needs 1 to {MAX_GROUP_ELEMENTS} elements")
            word = "element" if len(members) == 1 else "elements"
            label = _label(f"group: {len(members)} {word}")
            chip = f"[group {index}: {len(members)} {word} · at {x},{y} {w}×{h}"
            for number, member in enumerate(members, 1):
                if not isinstance(member, dict):
                    raise TypeError("each group element must be an object")
                member_selector = _line(member.get("selector"), 200)
                member_role = _line(member.get("role"), 40)
                member_name = _line(member.get("name"), 80)
                mx, my, mw, mh = (_number(member.get(key)) for key in ("x", "y", "w", "h"))
                clause = "selector " + member_selector if member_selector else "element"
                clause += f" · role {member_role}" if member_role else ""
                clause += f' · "{member_name}"' if member_name else ""
                chip += f"\n{number}. {clause} · at {mx},{my} {mw}×{mh}"
            chip += "]"
        else:
            label = _label(f"element: {selector}")
            what = "selector " + selector + (f" · role {role}" if role else "") + (f' · "{name}"' if name else "")
            chip = f"[element {index}: {what} · at {x},{y} {w}×{h}"
            snippet = _html(pin.get("html"))
            if snippet:
                chip += f"\nhtml: {snippet}"
            chip += "]"
        parts.append(Text((header if index == 1 else "") + f"\n{index}." + (f" {comment}" if comment else "") + " "))
        parts.append(Text(chip, collapsed=True, label=label))
    if not any(isinstance(p, dict) and _line(p.get("comment"), 1) for p in pins):
        raise ValueError("write a comment on at least one pin")
    images: list[dict[str, str]] = []
    image = body.get("image")
    if image is not None:
        if not isinstance(image, dict) or image.get("mime") not in IMAGE_MIMES or not isinstance(image.get("data"), str) \
                or not image["data"] or len(image["data"]) > MAX_IMAGE_B64:
            raise ValueError("image must be {mime: png|jpeg|webp, data: base64} of at most 8 MiB")
        ext = image["mime"].partition("/")[2].replace("jpeg", "jpg")
        images.append({"name": f"browser-comment.{ext}", "data_url": f"data:{image['mime']};base64,{image['data']}"})
    return target, parts, images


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
        self.on_inspect: Callable[[str], Any] = lambda target: None  # the user started point-and-comment on a page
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
                    elif isinstance(message, dict) and message.get("type") == "inspect" and isinstance(message.get("target"), str):
                        result = self.on_inspect(message["target"])
                        if asyncio.iscoroutine(result):
                            await result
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
