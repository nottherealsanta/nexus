"""Core no longer starts the LFM voice server or exposes its routes; duplex/live use /api/manager/live/*."""
from __future__ import annotations

from manager_support import Harness


async def test_lfm_routes_and_startup_are_gone(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch, mode="lfm")  # migrated to duplex on read
    try:
        assert h.manager.settings()["mode"] == "duplex"
        assert not hasattr(h.app.state, "lfm")
        h.open_stream()
        result = await h.start()
        assert result["mode"] == "duplex"
        assert (await h.client.get("/api/manager/lfm")).status_code == 404
        assert (await h.client.post("/api/manager/lfm/turn-check",
                                    params={"stream_id": h.stream.stream_id}, content=b"samples")).status_code == 404
    finally:
        await h.close()
