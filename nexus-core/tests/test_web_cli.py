from pathlib import Path

import pytest

from nexus import web


def make_bundle(path: Path) -> None:
    (path / "Nexus").mkdir(parents=True)
    (path / "Nexus/index.html").write_text("ok")
    (path / "serve.mjs").write_text("host")


def make_node(path: Path, version: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/sh\necho v{version}\n")
    path.chmod(0o755)


def test_bundle_prefix_and_override(tmp_path, monkeypatch):
    bundle = tmp_path / "share/nexus/web"
    make_bundle(bundle)
    monkeypatch.setenv("PREFIX", str(tmp_path))
    monkeypatch.delenv("NEXUS_WEB_DIR", raising=False)
    assert web.bundle_path() == bundle
    monkeypatch.setenv("NEXUS_WEB_DIR", str(tmp_path / "missing"))
    with pytest.raises(ValueError, match="web bundle not found.*NEXUS_WEB_DIR"):
        web.bundle_path()


def test_node_falls_back_to_newest_nvm(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("NVM_DIR", str(tmp_path / "nvm"))
    monkeypatch.setenv("PATH", str(tmp_path / "bin"))
    make_node(tmp_path / "bin/node", "20.0.0")
    make_node(tmp_path / "nvm/versions/node/v22.1.0/bin/node", "22.1.0")
    newest = tmp_path / "nvm/versions/node/v24.0.0/bin/node"
    make_node(newest, "24.0.0")
    assert web.node_path() == str(newest)


def test_missing_node_message(tmp_path, monkeypatch):
    make_bundle(tmp_path / "web")
    monkeypatch.setenv("NEXUS_WEB_DIR", str(tmp_path / "web"))
    monkeypatch.setattr(web, "node_path", lambda: None)
    with pytest.raises(ValueError, match="Node.js 22 or newer.*nodejs.org"):
        web.run(None, [], False)
