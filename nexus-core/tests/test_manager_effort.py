from manager_support import Harness

from nexus.config import ConfigFile


async def test_manager_effort_is_applied_on_each_admission(tmp_path, monkeypatch):
    h = Harness(tmp_path, monkeypatch)
    try:
        episode, _, _ = await h.manager._admit()
        assert episode.effort == "medium"
        assert h.manager.build_agent(episode).reasoning_effort == "medium"
        config = ConfigFile()
        revision = config.read()["revision"]
        config.patch(revision, {"manager.effort": "high"}, [])
        episode, _, _ = await h.manager._admit()
        assert episode.effort == "high"
        assert h.manager.build_agent(episode).reasoning_effort == "high"
    finally:
        await h.close()
