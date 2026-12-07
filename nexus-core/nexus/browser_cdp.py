"""A small async CDP client for the browser Core launches itself.

Only what the launch recipe needs: send a method and await its result, and react to
`Target.attachedToTarget` for new pages (so focus emulation is enabled on every page).
browser-use keeps its own connection; this one never drives the agent's tabs.
"""
from __future__ import annotations

import asyncio
import contextlib
import json
from typing import Any

from websockets.asyncio.client import connect


class CDPError(Exception):
    """A CDP method returned an error, or the connection closed."""


class CDP:
    def __init__(self, ws: Any) -> None:
        self.ws = ws
        self._id = 0
        self._pending: dict[int, asyncio.Future[Any]] = {}
        self._reader_task: asyncio.Task[None] | None = None
        self._event_tasks: set[asyncio.Task[None]] = set()
        self.listeners: list[Any] = []  # called with each event message (method, params, sessionId)

    @classmethod
    async def connect(cls, url: str, *, timeout: float = 20.0) -> CDP:
        ws = await connect(url, max_size=64 * 1024 * 1024, open_timeout=timeout, close_timeout=5)
        client = cls(ws)
        client._reader_task = asyncio.create_task(client._read(), name="browser-cdp")
        return client

    async def _read(self) -> None:
        try:
            async for raw in self.ws:
                message = json.loads(raw)
                if "id" in message:
                    future = self._pending.pop(message["id"], None)
                    if future is not None and not future.done():
                        if "error" in message:
                            future.set_exception(CDPError(f"{message.get('method', 'CDP')}: {message['error']}"))
                        else:
                            future.set_result(message.get("result", {}))
                elif message.get("method"):
                    for listener in list(self.listeners):
                        listener(message)
                    if message["method"] != "Target.attachedToTarget":
                        continue
                    params = message.get("params", {})
                    if params.get("targetInfo", {}).get("type") == "page" and params.get("sessionId"):
                        task = asyncio.create_task(self._focus(params["sessionId"]))
                        self._event_tasks.add(task)
                        task.add_done_callback(self._event_tasks.discard)
        except Exception as exc:  # noqa: BLE001 - a closed connection is reported to pending callers
            error: BaseException = CDPError(f"CDP connection closed: {exc}")
        else:
            error = CDPError("CDP connection closed")
        for future in self._pending.values():
            if not future.done():
                future.set_exception(error)
        self._pending.clear()

    async def send(self, method: str, params: dict[str, Any] | None = None, *,
                   session_id: str | None = None, timeout: float = 20.0) -> Any:
        self._id += 1
        request_id = self._id
        message: dict[str, Any] = {"id": request_id, "method": method, "params": params or {}}
        if session_id is not None:
            message["sessionId"] = session_id
        future: asyncio.Future[Any] = asyncio.get_running_loop().create_future()
        self._pending[request_id] = future
        try:
            await self.ws.send(json.dumps(message))
            return await asyncio.wait_for(future, timeout)
        finally:
            self._pending.pop(request_id, None)

    async def _focus(self, session_id: str) -> None:
        with contextlib.suppress(Exception):
            await self.send("Emulation.setFocusEmulationEnabled", {"enabled": True}, session_id=session_id)

    async def focus(self, target_id: str) -> None:
        """Enable focus emulation on one page, attaching it if it is not attached already."""
        try:
            session_id = (await self.send("Target.attachToTarget",
                                          {"targetId": target_id, "flatten": True}))["sessionId"]
        except Exception:  # noqa: BLE001 - auto-attach already enabled it
            return
        await self._focus(session_id)

    async def enable_focus_on_new_pages(self) -> None:
        await self.send("Target.setAutoAttach",
                        {"autoAttach": True, "waitForDebuggerOnStart": False, "flatten": True})

    async def close(self) -> None:
        if self._reader_task is not None:
            self._reader_task.cancel()
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await self._reader_task
            self._reader_task = None
        for task in list(self._event_tasks):
            task.cancel()
        with contextlib.suppress(Exception):
            await self.ws.close()
