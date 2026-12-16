import types

from nexus.manager.lfm import cli


def test_init_runs_online_sync_and_download(tmp_path, monkeypatch):
    (tmp_path / "pyproject.toml").write_text("")
    monkeypatch.setattr(cli, "voice_dir", lambda: tmp_path)
    monkeypatch.setenv("HF_HUB_OFFLINE", "1")
    calls = []

    def run(args, **kwargs):
        calls.append((args, kwargs))
        return types.SimpleNamespace(returncode=0)

    monkeypatch.setattr(cli.subprocess, "run", run)
    assert cli.init() == 0
    assert [x[0] for x in calls] == [["uv", "sync"], ["uv", "run", "python", "-m", "lfm_voice", "download"]]
    assert all(x[1]["cwd"] == tmp_path and "HF_HUB_OFFLINE" not in x[1]["env"] for x in calls)


async def test_status_queries_running_core(monkeypatch, capsys):
    monkeypatch.setattr(cli.daemon, "discover", lambda: {"url": "http://core", "token": "secret"})

    class FakeClient:
        def __init__(self, url, token):
            assert (url, token) == ("http://core", "secret")

        async def call(self, method, path):
            assert (method, path) == ("GET", "/api/manager/lfm")
            return {"state": "ready"}

        async def close(self):
            pass

    monkeypatch.setattr(cli, "Client", FakeClient)
    assert await cli.status() == 0
    assert '"state": "ready"' in capsys.readouterr().out
