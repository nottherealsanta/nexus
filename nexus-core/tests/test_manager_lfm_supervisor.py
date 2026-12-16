import sys

import pytest

from nexus.manager.lfm.supervisor import Supervisor


@pytest.mark.asyncio
async def test_supervisor_fake_server(tmp_path, monkeypatch):
    project = tmp_path / "voice"
    project.mkdir()
    (project / "pyproject.toml").write_text("")
    executable = tmp_path / "uv"
    executable.write_text(f'''#!{sys.executable}
import asyncio
import json
import sys
from websockets.asyncio.server import serve

async def handler(ws):
    await ws.send(json.dumps({{"type": "ready", "rate": 24000, "trelis": True}}))
    await ws.wait_closed()

async def main():
    async with serve(handler, "127.0.0.1", int(sys.argv[-1])):
        await asyncio.Future()

asyncio.run(main())
''')
    executable.chmod(0o755)
    monkeypatch.setenv("PATH", str(tmp_path))
    supervisor = Supervisor(project, startup_timeout=5)
    await supervisor.start()
    assert supervisor.status() == {"state": "ready", "pid": supervisor.process.pid,
                                   "rate": 24000, "trelis": True, "error": None}
    process = supervisor.process
    await supervisor.stop()
    assert process.returncode is not None
    assert supervisor.status()["state"] == "absent"


@pytest.mark.asyncio
async def test_supervisor_missing_project_and_runtime(tmp_path, monkeypatch):
    supervisor = Supervisor(tmp_path / "missing")
    await supervisor.start()
    assert supervisor.status()["state"] == "absent"
    (tmp_path / "pyproject.toml").write_text("")
    monkeypatch.setenv("PATH", "")
    supervisor = Supervisor(tmp_path)
    await supervisor.start()
    assert supervisor.status()["state"] == "runtime_missing"
