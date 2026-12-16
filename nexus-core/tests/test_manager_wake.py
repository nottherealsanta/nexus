from manager_support import Harness

from nexus.config import ConfigFile


async def test_wake_enables_manager_and_starts_call(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch, mode="pipeline")
    config = ConfigFile()
    current = config.read()
    config.patch(current["revision"], {"manager.enabled": False}, [])
    h.open_stream()
    body = {"stream_id": h.stream.stream_id, "client_id": "tui"}
    try:
        response = await h.client.post("/api/manager/wake", json=body)
        assert response.status_code == 200, response.text
        assert response.json()["enabled_now"] is True
        assert response.json()["mode"] == "pipeline"
        assert response.json()["call_id"] == h.manager.call.call_id
        assert ConfigFile().read()["values"]["manager"]["enabled"] is True
        again = await h.client.post("/api/manager/wake", json=body)
        assert again.json()["enabled_now"] is False
        assert again.json()["call_id"] == response.json()["call_id"]
    finally:
        await h.close()
