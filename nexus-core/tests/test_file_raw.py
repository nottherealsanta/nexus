"""Raw workspace file serving and the informative text-route rejection."""
from test_server import setup as setup  # noqa: PLC0414


async def test_project_file_raw_serves_bytes_with_hardening_and_ranges(setup, tmp_path):
    _, client, _, workspace = setup
    payload = b"\x89PNG\r\n\x1a\n" + bytes(range(32))
    (workspace / "pic.png").write_bytes(payload)
    (workspace / "notes.bin").write_bytes(b"a\0b")
    (workspace / "dir").mkdir()
    (workspace / "escape").symlink_to(tmp_path, target_is_directory=True)
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}/file/raw"

    whole = await client.get(base, params={"path": "pic.png"})
    assert whole.status_code == 200 and whole.content == payload
    assert whole.headers["content-type"] == "image/png"
    assert whole.headers["content-disposition"] == 'inline; filename="pic.png"'
    assert whole.headers["x-content-type-options"] == "nosniff"
    assert whole.headers["content-security-policy"] == "sandbox"
    assert whole.headers["cache-control"] == "no-cache"
    assert whole.headers["accept-ranges"] == "bytes"
    assert whole.headers["content-length"] == str(len(payload))
    assert whole.headers["etag"] and whole.headers["last-modified"]

    ranged = await client.get(base, params={"path": "pic.png"}, headers={"range": "bytes=2-5"})
    assert ranged.status_code == 206 and ranged.content == payload[2:6]
    assert ranged.headers["content-range"] == f"bytes 2-5/{len(payload)}"
    assert ranged.headers["content-length"] == "4"
    tail = await client.get(base, params={"path": "pic.png"}, headers={"range": "bytes=-3"})
    assert tail.status_code == 206 and tail.content == payload[-3:]
    assert (await client.get(base, params={"path": "pic.png"},
                             headers={"range": "bytes=999-"})).status_code == 416

    unmapped = await client.get(base, params={"path": "notes.bin"})
    assert unmapped.status_code == 200 and unmapped.headers["content-type"] == "application/octet-stream"

    assert (await client.get(base, params={"path": "dir"})).status_code == 400
    assert (await client.get(base, params={"path": "missing.png"})).status_code == 404
    for path in ("../nexus.db", "escape/nexus.db", "/etc/passwd"):
        assert (await client.get(base, params={"path": path})).status_code == 400


async def test_project_file_rejection_reports_mime_size_and_reason(setup):
    _, client, _, workspace = setup
    (workspace / "binary.bin").write_bytes(b"a\0b")
    (workspace / "big.txt").write_bytes(b"x" * (1024 * 1024 + 1))
    project = (await client.post("/api/project", json={"path": str(workspace)})).json()
    base = f"/api/project/{project['id']}/file"

    binary = await client.get(base, params={"path": "binary.bin"})
    assert binary.status_code == 415
    assert binary.json() == {"error": "file is binary", "code": "not_text", "mime": "application/octet-stream",
                             "size": 3, "reason": "binary"}

    large = await client.get(base, params={"path": "big.txt"})
    assert large.status_code == 415
    assert large.json() == {"error": f"file exceeds {1024 * 1024} bytes", "code": "not_text",
                            "mime": "text/plain", "size": 1024 * 1024 + 1, "reason": "too_large"}
