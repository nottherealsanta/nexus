"""Batch workspace path existence for linkification."""
from test_server import setup as setup  # noqa: PLC0414


async def test_project_files_exists_reports_file_dir_and_missing(setup, tmp_path):
    _, client, _, workspace = setup
    (workspace / "src").mkdir()
    (workspace / "src" / "ui.rs").write_text("fn main() {}\n")
    (workspace / "plans").mkdir()
    (workspace / "plans" / "25-release").mkdir()
    (workspace / "escape").symlink_to(tmp_path, target_is_directory=True)
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}/files/exists"

    paths = ["plans/25-release", "src/ui.rs", "missing", "../x", "/etc/passwd", "~/x",
             "escape", "escape/nexus.db", "/absolute/link"]
    response = await client.post(base, json={"paths": paths})
    assert response.status_code == 200, response.text
    assert response.json() == {"paths": {
        "plans/25-release": "dir",
        "src/ui.rs": "file",
        "missing": "missing",
        "../x": "missing",
        "/etc/passwd": "missing",
        "~/x": "missing",
        "escape": "missing",
        "escape/nexus.db": "missing",
        "/absolute/link": "missing",
    }}

    empty = await client.post(base, json={"paths": []})
    assert empty.status_code == 200 and empty.json() == {"paths": {}}

    too_many = await client.post(base, json={"paths": ["x"] * 501})
    assert too_many.status_code == 400
    capped = await client.post(base, json={"paths": ["x"] * 500})
    assert capped.status_code == 200 and len(capped.json()["paths"]) == 1

    bad = await client.post(base, content=b"{", headers={"content-type": "application/json"})
    assert bad.status_code == 400
    assert (await client.post(f"/api/project/nope/files/exists", json={"paths": []})).status_code == 404


async def test_project_files_exists_uses_session_directory(setup, tmp_path):
    rt, client, _, workspace = setup
    (workspace / "root.txt").write_text("root")
    sub = workspace / "sub"
    sub.mkdir()
    (sub / "inside.txt").write_text("inside")
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    sid = (await client.post("/api/session", json={"project": project["id"]})).json()["id"]
    rt.store.update_session(sid, directory=str(sub))

    base = f"/api/project/{project['id']}/files/exists"
    response = await client.post(base, json={"paths": ["inside.txt", "root.txt", "../root.txt"], "session": sid})
    assert response.status_code == 200, response.text
    assert response.json() == {"paths": {"inside.txt": "file", "root.txt": "missing", "../root.txt": "missing"}}
    root_only = await client.post(base, json={"paths": ["inside.txt", "root.txt"]})
    assert root_only.status_code == 200
    assert root_only.json() == {"paths": {"inside.txt": "missing", "root.txt": "file"}}

    other = tmp_path / "other"
    other.mkdir()
    other_project = (await client.post("/api/project", json={"path": str(other)})).json()
    other_sid = (await client.post("/api/session", json={"project": other_project["id"]})).json()["id"]
    wrong = await client.post(base, json={"paths": ["root.txt"], "session": other_sid})
    assert wrong.status_code == 400
