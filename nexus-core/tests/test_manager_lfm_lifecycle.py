import asyncio
from types import SimpleNamespace

from manager_support import until

from nexus.manager.lfm.lifecycle import Lifecycle


async def test_warm_and_idle_lifecycle():
    settings = {"lfm_warm": True}
    manager = SimpleNamespace(settings=lambda: settings, call=None)

    class FakeSupervisor:
        state = "absent"
        starts = 0
        stops = 0

        def status(self):
            return {"state": self.state}

        async def start(self):
            self.starts += 1
            self.state = "ready"

        async def stop(self):
            self.stops += 1
            self.state = "absent"

    supervisor = FakeSupervisor()
    lifecycle = Lifecycle(supervisor, manager, idle_seconds=0.03, interval=0.005)
    task = asyncio.create_task(lifecycle.run())
    try:
        await until(lambda: supervisor.state == "ready")
        manager.call = SimpleNamespace(active=True)
        settings["lfm_warm"] = False
        await asyncio.sleep(0.06)
        assert supervisor.state == "ready"
        manager.call.active = False
        await until(lambda: supervisor.state == "absent")
        settings["lfm_warm"] = True
        await until(lambda: supervisor.starts == 2)
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
    assert supervisor.state == "absent"
