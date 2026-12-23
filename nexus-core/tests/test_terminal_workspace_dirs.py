"""Terminal creation accepts existing subdirectories inside the allowed root after resolving symlinks."""
import httpx
import pytest

from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "secret"
URL = "http://127.0.0.1:4747"
AUTH = {"authorization": f"Bearer {TOKEN}"}


@pytest.fixture
def terminal_env(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.setenv("SHELL", "/bin/sh")
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    runtime = make_runtime(Store(tmp_path / "db.sqlite"))
    project = runtime.open_project(str(workspace))
    session_dir = tmp_path / "session"
    session_dir.mkdir()
    session = runtime.create_session(project, title=None, model=None, permission=None, directory=str(session_dir))
    app = build_app(runtime, token=TOKEN, url=URL)
    return runtime, app, project, session, workspace, tmp_path


def _client(app):
    return httpx.AsyncClient(transport=httpx.ASGITransport(app=app, client=("127.0.0.1", 40000)),
                             base_url=URL, headers=AUTH, timeout=5)


async def _create(client, project_id, workspace, session_id=None):
    body = {"project_id": project_id, "workspace": str(workspace), "client_id": "one"}
    if session_id is not None:
        body["session_id"] = session_id
    response = await client.post("/api/terminal", json=body)
    if response.status_code == 201:
        await client.delete(f"/api/terminal/{response.json()['id']}")
    return response


async def test_terminal_accepts_project_subfolders_and_symlinks_inside(terminal_env):
    _, app, project, _session, workspace, tmp_path = terminal_env
    sub = workspace / "sub"
    sub.mkdir()
    nested = sub / "nested"
    nested.mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    (workspace / "escape").symlink_to(outside, target_is_directory=True)
    (workspace / "inside-link").symlink_to(nested, target_is_directory=True)
    (workspace / "plain.txt").write_text("x", encoding="utf-8")
    async with _client(app) as client:
        accepted = await _create(client, project.id, sub)
        assert accepted.status_code == 201, accepted.text
        assert accepted.json()["workspace"] == str(sub.resolve())
        linked = await _create(client, project.id, workspace / "inside-link")
        assert linked.status_code == 201, linked.text
        assert linked.json()["workspace"] == str(nested.resolve())
        for bad in (outside, workspace / "escape", workspace / "plain.txt", workspace / "missing"):
            rejected = await _create(client, project.id, bad)
            assert rejected.status_code == 400, (bad, rejected.text)


async def test_terminal_session_subfolders_refuse_project_siblings_and_escaping_symlinks(terminal_env):
    _, app, project, session, workspace, tmp_path = terminal_env
    session_dir = tmp_path / "session"
    child = session_dir / "child"
    child.mkdir()
    nested = child / "nested"
    nested.mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    project_sub = workspace / "project-sub"
    project_sub.mkdir()
    (session_dir / "escape").symlink_to(outside, target_is_directory=True)
    (session_dir / "inside-link").symlink_to(child, target_is_directory=True)
    async with _client(app) as client:
        accepted = await _create(client, project.id, child, session.id)
        assert accepted.status_code == 201, accepted.text
        assert accepted.json()["session_id"] == session.id
        linked = await _create(client, project.id, session_dir / "inside-link", session.id)
        assert linked.status_code == 201, linked.text
        assert linked.json()["workspace"] == str(child.resolve())
        for bad in (project_sub, workspace, session_dir / "escape", outside, session_dir / "missing"):
            rejected = await _create(client, project.id, bad, session.id)
            assert rejected.status_code == 400, (bad, rejected.text)
        without_session = await _create(client, project.id, project_sub)
        assert without_session.status_code == 201, without_session.text
        session_outside_project = await _create(client, project.id, child)
        assert session_outside_project.status_code == 400
