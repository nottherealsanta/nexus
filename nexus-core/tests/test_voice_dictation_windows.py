from __future__ import annotations

import asyncio
import struct

import pytest

from nexus.voice.audio import SAMPLE_RATE, dictation_windows, parse_wav, pcm_wav, silence
from nexus.voice.manager import VoiceManager
from nexus.voice.model import VoiceError
from nexus.voice.worker import _MAX_AUDIO_BYTES


class Engine:
    def __init__(self):
        self.calls = []

    async def transcribe(self, wav):
        self.calls.append(wav)
        return f" word{len(self.calls)} "

    async def close(self):
        pass


@pytest.mark.asyncio
@pytest.mark.parametrize("seconds", [120, 600])
async def test_long_audio_is_joined_in_order(seconds):
    engine = Engine()
    manager = VoiceManager(idle_unload_seconds=0)
    manager._engine = engine
    # Distinct samples prevent identical windows from sharing a cache entry.
    pcm = await asyncio.to_thread(lambda: b"".join(struct.pack("<h", i) * SAMPLE_RATE for i in range(seconds)))
    result = await manager.transcribe(pcm_wav(pcm))
    assert result.text == " ".join(f"word{i}" for i in range(1, len(engine.calls) + 1))
    assert len(engine.calls) > 1
    joined = await asyncio.to_thread(lambda: b"".join(parse_wav(call).pcm for call in engine.calls))
    assert joined == pcm
    assert all(len(call) < _MAX_AUDIO_BYTES for call in engine.calls)
    await manager.close()


@pytest.mark.asyncio
async def test_preview_reuses_complete_prefix_and_short_audio_is_unchanged():
    engine = Engine()
    manager = VoiceManager(idle_unload_seconds=0)
    manager._engine = engine
    short = pcm_wav(struct.pack("<h", 1) * (SAMPLE_RATE * 60))
    await manager.transcribe(short)
    assert engine.calls == [short]
    pcm = struct.pack("<h", 2) * (SAMPLE_RATE * 70)
    await manager.transcribe(pcm_wav(pcm), partial=True)
    count = len(engine.calls)
    await manager.transcribe(pcm_wav(pcm + struct.pack("<h", 3) * SAMPLE_RATE), partial=True)
    assert len(engine.calls) == count + 1
    await manager.close()


def test_cut_at_silent_frame():
    pcm = bytearray(struct.pack("<h", 1000) * (SAMPLE_RATE * 61))
    gap = 52 * SAMPLE_RATE * 2
    pcm[gap:gap + 640] = bytes(640)
    windows = list(dictation_windows(bytes(pcm)))
    assert len(windows[0]) == gap + 640
    assert b"".join(windows) == pcm


@pytest.mark.asyncio
async def test_hour_plus_one_second_rejected():
    manager = VoiceManager()
    with pytest.raises(VoiceError) as error:
        await manager.transcribe(pcm_wav(bytes(3601 * SAMPLE_RATE * 2)))
    assert error.value.code == "voice_too_long"
    await manager.close()


def test_hour_is_accepted():
    assert parse_wav(silence(3600)).duration_s == 3600
