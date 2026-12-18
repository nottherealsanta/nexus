"""LFM socket bridge and Manager delegation adapter."""
from __future__ import annotations

import asyncio
import contextlib
import json
from typing import Any

import websockets
from starlette.websockets import WebSocketDisconnect

from ..digest import DigestWatcher
from ..redact import redact


class LfmVoice:
    tier1 = True  # Core may run a clear action itself (nexus/manager/menu.py)

    def __init__(self, svc: Any, call: Any, upstream: Any) -> None:
        self.svc, self.call, self.upstream = svc, call, upstream
        self.pending: dict[str, list[str]] = {}
        self.tasks: set[asyncio.Task[Any]] = set()
        self.ending = False
        self.accepting_input = True
        self.reply_done = asyncio.Event()

    def info(self) -> dict[str, Any]:
        return {"mode": "lfm", "connected": not self.ending}

    def _send(self, turn: str, text: str) -> None:
        if self.ending:
            return
        task = asyncio.create_task(self.upstream.send(json.dumps({"type": "speak", "turn": int(turn), "text": text})))
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    def delegate(self, event: dict[str, Any]) -> None:
        turn, heard = event.get("turn"), event.get("heard")
        if not isinstance(turn, int) or isinstance(turn, bool) or not isinstance(heard, str):
            return
        key = str(turn)
        heard = heard.strip()
        if not heard:
            self._send(key, "Nothing was heard. Please repeat your request.")
            return
        if len(heard) > 4000:
            heard = "[earlier speech omitted] " + heard[-4000:]
        self.pending[key] = []
        self.svc.live_utterance(self.call, heard, key)

    def transcript(self, event: dict[str, Any]) -> None:
        heard = event.get("text")
        if isinstance(heard, str) and heard.strip():
            self.svc.voice_transcript(self.call, heard)

    def stop_input(self) -> None:
        """A spoken farewell ended the call: stop forwarding microphone audio to the voice model."""
        self.accepting_input = False

    async def wait_farewell(self) -> None:
        """Wait for the farewell reply's turn to finish."""
        await self.reply_done.wait()

    def speak(self, text: str, delegation_id: str | None) -> None:
        if delegation_id in self.pending and text.strip():
            self.pending[delegation_id].append(redact(text))

    def note(self, text: str, delegation_id: str | None = None) -> None:
        pass

    def turn_done(self, delegation_id: str | None, spoke: bool, error: str | None) -> None:
        if delegation_id not in self.pending:
            return
        parts = self.pending.pop(delegation_id)
        text = " ".join(parts) or (f"The Manager could not finish this request: {error}" if error
                                   else "The Manager has nothing to add to this request.")
        self._send(delegation_id, text)

    async def stop_speaking(self) -> None:
        """Barge-in keeps pending answers; the LFM server decides when to deliver them."""

    async def close(self, reason: str = "done") -> None:
        self.ending = True
        self.reply_done.set()
        self.pending.clear()
        for task in self.tasks:
            task.cancel()
        await asyncio.gather(*self.tasks, return_exceptions=True)
        await self.upstream.close()


async def bridge(websocket: Any, supervisor: Any, svc: Any, call: Any) -> None:
    async with websockets.connect(supervisor.url.replace("http://", "ws://") + "/voice",
                                  origin=supervisor.url, max_size=None) as upstream:
        voice = LfmVoice(svc, call, upstream)
        async with svc._lock:
            if svc.call is not call or not call.active or svc.live is not None:
                await websocket.close(code=4409)
                return
            svc.live = voice
        await websocket.accept()

        async def send_status(text: str, pending: int) -> None:
            await upstream.send(json.dumps({"type": "status", "text": text, "pending": pending}))

        watcher = DigestWatcher(svc, send_status, pending=True)
        async def from_client() -> None:
            while True:
                message = await websocket.receive()
                if message["type"] == "websocket.disconnect":
                    return
                if not voice.accepting_input:
                    continue
                data = message.get("bytes") if message.get("bytes") is not None else message.get("text")
                if data is not None:
                    await upstream.send(data)

        async def from_server() -> None:
            async for data in upstream:
                if isinstance(data, bytes):
                    await websocket.send_bytes(data)
                    continue
                try:
                    event = json.loads(data)
                except (ValueError, TypeError):
                    event = None
                if isinstance(event, dict) and event.get("type") == "delegate":
                    voice.delegate(event)
                elif isinstance(event, dict) and event.get("type") == "transcript":
                    voice.transcript(event)
                elif isinstance(event, dict) and event.get("type") == "forget_pending":
                    voice.pending.clear()
                else:
                    await websocket.send_text(data)
                if isinstance(event, dict) and event.get("type") in ("done", "error"):
                    voice.reply_done.set()

        tasks = [asyncio.create_task(from_client()), asyncio.create_task(from_server())]
        watcher.start()
        try:
            _, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            for task in pending:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
        except WebSocketDisconnect:
            pass
        finally:
            await watcher.stop()
            async with svc._lock:
                if svc.live is voice:
                    svc.live = None
            await voice.close()
            with contextlib.suppress(Exception):
                await websocket.close()
