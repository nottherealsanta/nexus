import asyncio

from manager_support import Harness, until
from test_manager_live import FakePeer, FakeTransport

from nexus.config import ConfigFile


async def test_prepared_peer_is_adopted_and_replaced(tmp_path, monkeypatch):
    FakePeer.instances.clear()
    FakeTransport.instances.clear()
    h = Harness(tmp_path, monkeypatch, mode="live", live_warm=True)
    h.manager.peer_factory = FakePeer
    h.manager.live_factory = FakeTransport
    h.manager.consent.set("codex/gpt-live", True)
    pool = h.manager.live_warm_pool
    pool.interval = 0.005
    task = asyncio.create_task(pool.run())
    try:
        await until(lambda: pool.ready is not None)
        peer = pool.ready[0]
        assert not FakeTransport.instances
        assert not peer.pushed
        h.open_stream()
        await h.start()
        response = await h.client.post("/api/manager/live/start", json={"stream_id": h.stream.stream_id})
        assert response.status_code == 200, response.text
        assert h.manager.live.peer is peer
        assert FakeTransport.instances[0].offer == "v=0 core offer"
        await h.client.post("/api/manager/stop", json={"stream_id": h.stream.stream_id})
        assert peer.closed
        await until(lambda: pool.ready is not None)
        next_peer = pool.ready[0]
        config = ConfigFile()
        current = config.read()
        config.patch(current["revision"], {"manager.live_warm": False}, [])
        await until(lambda: next_peer.closed)
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await h.close()
