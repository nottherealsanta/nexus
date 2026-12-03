"""The batched sessions list builds exactly what per-session `session_json` builds."""

import json

import pytest

from nexus import runtime as runtime_module
from nexus.server import make_runtime
from nexus.store import Store


class Stub:
    name = "stub"


@pytest.fixture
def rt(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (Stub(), ref.partition("/")[2]))
    (tmp_path / "proj").mkdir()
    return make_runtime(Store(tmp_path / "nexus.db")), tmp_path / "proj"


def dump(value):
    return json.dumps(value, sort_keys=False)


def test_batch_matches_single(rt):
    runtime, workspace = rt
    project = runtime.open_project(str(workspace))
    parent = runtime.create_session(project, title="p", model="scripted/a", permission=None)
    child = runtime.create_session(project, title=None, model=None, permission=None, agent="scout", parent=parent)
    runtime.create_session(project, title="solo", model="scripted/b", permission=None)
    runtime.turns[child.id] = object()  # a busy child makes its parent busy
    sessions = runtime.store.sessions()
    single = [runtime.session_json(s) for s in sessions]
    assert dump(runtime.sessions_json(sessions)) == dump(single)
    assert any(j["children"] for j in single) and any(j["status"] == "busy" for j in single)
    # a changed snapshot is seen on the next batch (cache keyed on stored text)
    snap = runtime.store.snapshot(parent.id)
    snap["directory"] = str(workspace / "elsewhere")
    runtime.store.set_snapshot(parent.id, snap)
    sessions = runtime.store.sessions()
    assert dump(runtime.sessions_json(sessions)) == dump([runtime.session_json(s) for s in sessions])
    assert next(j for j in runtime.sessions_json(sessions) if j["id"] == parent.id)["directory_changed"] is True
