"""Plan 71: source fingerprint scans and the voice platform probe run off the event loop."""
import asyncio
import threading

import httpx
import pytest

from nexus import agents, extensions, server, skills
from nexus.bus import Bus
from nexus.runtime import Runtime
from nexus.store import Store
from nexus.voice import status as voice_status

TOKEN = "t"


@pytest.fixture
def runtime(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    store = Store(tmp_path / "nexus.db")
    runtime = Runtime(store, Bus())
    runtime.bus.attach(store)
    yield runtime
    store.close()


def client(app):
    return httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                             headers={"authorization": f"Bearer {TOKEN}"})


def recording(threads, result):
    def probe(*args, **kwargs):
        threads.append(threading.current_thread())
        return result
    return probe


async def test_info_reads_the_source_fingerprint_off_the_loop(runtime, monkeypatch):
    app = server.build_app(runtime, token=TOKEN, url="http://test")
    threads = []
    monkeypatch.setattr(server, "source_fingerprint", recording(threads, "abc"))
    async with client(app) as http:
        assert (await http.get("/api/info")).json()["code_disk"] == "abc"
    assert threads and threading.current_thread() not in threads


async def test_voice_status_is_probed_off_the_loop(runtime, monkeypatch):
    app = server.build_app(runtime, token=TOKEN, url="http://test")
    threads = []
    monkeypatch.setattr(voice_status, "status", recording(threads, {"stt": {}, "tts": {}}))
    async with client(app) as http:
        assert (await http.get("/api/voice")).status_code == 200
    assert threads and threading.current_thread() not in threads


async def test_config_watcher_scans_off_the_loop_after_its_baseline(runtime, monkeypatch):
    real_sleep = asyncio.sleep

    async def fast(delay, *args, **kwargs):
        await real_sleep(0.01)

    monkeypatch.setattr("nexus.server.asyncio.sleep", fast)
    threads = []
    for module in (agents, extensions, skills):
        monkeypatch.setattr(module, "fingerprint", recording(threads, "same"))
    app = server.build_app(runtime, token=TOKEN, url="http://test")
    loop_thread = threading.current_thread()
    async with app.router.lifespan_context(app):
        for _ in range(200):
            if any(thread is not loop_thread for thread in threads):
                break
            await real_sleep(0.01)
    assert any(thread is not loop_thread for thread in threads)
