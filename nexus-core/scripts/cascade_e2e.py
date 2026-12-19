"""Real-pieces cascade voice check (opt-in, not part of pytest).

Drives `CascadeVoice` with a fake client socket fed from a recorded room call, using the real turn models, Cohere
STT, the remote Loyal LLM and Phonon, and a fake Manager that answers delegations after 8 s.

    cd nexus-core && NEXUS_CASCADE_E2E=1 uv run python scripts/cascade_e2e.py [input.wav]

Env: NEXUS_CASCADE_URL, NEXUS_CASCADE_MODEL, NEXUS_CASCADE_E2E_SPEED (default 2.0).
"""
from __future__ import annotations

import asyncio
import os
import sys
import time
import wave
from pathlib import Path
from typing import Any

from nexus.manager.live.cascade import CASCADE_MODEL_DEFAULT, CASCADE_URL_DEFAULT, CascadeVoice
from nexus.voice.speech import SpeechService

DEFAULT_WAV = "/Users/santa/.nexus/manager-recordings/20261219-123127-live/input.wav"


class Socket:
    def __init__(self) -> None:
        self.inbox: asyncio.Queue[dict[str, Any]] = asyncio.Queue()
        self.sent_bytes = 0
        self.sent_text: list[str] = []

    async def receive(self) -> dict[str, Any]:
        return await self.inbox.get()

    async def send_bytes(self, data: bytes) -> None:
        self.sent_bytes += len(data)

    async def send_text(self, text: str) -> None:
        self.sent_text.append(text)

    async def close(self, code: int = 1000) -> None:
        pass


class Call:
    active = True
    listening = False
    speaking = False


async def main() -> None:
    if os.environ.get("NEXUS_CASCADE_E2E") != "1":
        raise SystemExit("set NEXUS_CASCADE_E2E=1 to run the real-pieces cascade check")
    recording = Path(sys.argv[1] if len(sys.argv) > 1 else DEFAULT_WAV)
    speed = float(os.environ.get("NEXUS_CASCADE_E2E_SPEED", "2.0"))
    with wave.open(str(recording), "rb") as handle:
        assert handle.getframerate() == 24000 and handle.getnchannels() == 1
        pcm = handle.readframes(handle.getnframes())

    pending: dict[str, asyncio.Task[Any]] = {}

    class Svc:
        turns = 0

        def settings(self) -> dict[str, Any]:
            return {"record_calls": False}

        def voice_transcript(self, call: Any, text: str) -> None:
            self.turns += 1
            print(f"[caption #{self.turns}] {text}", flush=True)

        def live_utterance(self, call: Any, text: str, delegation_id: str) -> None:
            print(f"[delegate {delegation_id}] {text}", flush=True)

            async def finish() -> None:
                await asyncio.sleep(8.0)
                voice.speak(f"Canned result for {text}.", delegation_id)
                voice.turn_done(delegation_id, True, None)

            pending[delegation_id] = asyncio.ensure_future(finish())

    voice = CascadeVoice(
        Svc(), Call(),
        url=os.environ.get("NEXUS_CASCADE_URL", CASCADE_URL_DEFAULT),
        model=os.environ.get("NEXUS_CASCADE_MODEL", CASCADE_MODEL_DEFAULT),
        speech=SpeechService("gradium/phonon-40m-en"),
    )
    await voice.open()
    deadline = time.monotonic() + 120
    while voice._detector is None and time.monotonic() < deadline:
        await asyncio.sleep(0.1)
    # Let the brain warm, STT load and the ack clips finish so the timings are steady-state.
    while len(voice._ack_clips) < 4 and time.monotonic() < deadline:
        await asyncio.sleep(0.2)
    socket = Socket()
    client = asyncio.ensure_future(voice.attach_client(socket))
    frame, delay = 960 * 2, 0.02 / speed
    for offset in range(0, len(pcm), frame):
        socket.inbox.put_nowait({"type": "websocket.receive", "bytes": pcm[offset:offset + frame]})
        await asyncio.sleep(delay)
    end = time.monotonic() + 30
    while time.monotonic() < end:
        if pending and all(t.done() for t in pending.values()) and voice._output_task is None:
            await asyncio.sleep(1.5)
            if voice._output_task is None:
                break
        await asyncio.sleep(0.1)
    print(f"\n{'#':>2}  {'caption':<34} {'stt':>6} {'token':>6} {'audio':>6} {'pn':>4} {'prefill':>7} {'wait':>6}  reply")
    for i, t in enumerate(voice.turn_timings, 1):
        print(f"{i:>2}  {t['caption'][:34]:<34} {t['stt_s']!s:>6} {t['first_token_s']!s:>6} "
              f"{t['first_audio_s']!s:>6} {t.get('prompt_n')!s:>4} {t.get('prefill_ms')!s:>7} "
              f"{t.get('waited_for_prefill_ms')!s:>6}  {t['reply'][:60]}")
    print(f"captions={len(voice.captions)} replies={len(voice.replies)} audio_bytes={socket.sent_bytes} stats={dict(voice.stats)}")
    for task in pending.values():
        task.cancel()
    socket.inbox.put_nowait({"type": "websocket.disconnect"})
    await asyncio.wait_for(client, 3)
    await voice.close("e2e")


if __name__ == "__main__":
    asyncio.run(main())
