"""Wrong answers found by the functional test of `lsp` against real servers (25/16)."""
# ruff: noqa: F811 - pytest fixtures imported from the lookup tests
from __future__ import annotations

import asyncio

import pytest
from test_lsp_lookup import (  # noqa: F401 - fixtures
    _isolated,
    ask,
    make,
    places,
    real_manager,
    server_log,
)
from test_lsp_manager import _enable_real_rust

from nexus import executables

needs_ty = pytest.mark.skipif(executables.find("ty") is None, reason="ty is not installed")


def python_project(root, files):
    root.mkdir(parents=True, exist_ok=True)
    for name, text in {"pyproject.toml": '[project]\nname = "x"\nversion = "0"\n', **files}.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    return root


def rust_project(root, files):
    python_project(root, {})
    (root / "pyproject.toml").unlink()
    base = {"Cargo.toml": '[package]\nname = "x"\nversion = "0.1.0"\nedition = "2021"\n',
            "Cargo.lock": 'version = 3\n\n[[package]]\nname = "x"\nversion = "0.1.0"\n'}
    for name, text in {**base, **files}.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    return root


async def until_ready(manager, root, **args):
    for _ in range(60):
        result = await ask(manager, root, **args)
        if result["status"] != "indexing":
            return result
        await asyncio.sleep(1)
    return result


# --- references and implementations ------------------------------------------------------------------------------


async def test_python_references_include_imports_and_call_site_implementations(make):
    manager, root = make({"b.py": "def only():\n    pass\n", "c.py": "from b import only\nonly()\n"})
    references = await ask(manager, root, action="references", path="b.py", symbol="only")
    assert places(references) == [("c.py", 1), ("c.py", 2)], references
    implementations = await ask(manager, root, action="implementations", path="c.py", symbol="only", line=2)
    assert places(implementations) == [("b.py", 1)], implementations


@needs_ty
async def test_real_ty_import_lines_and_call_site_implementations(tmp_path):
    root = python_project(tmp_path / "py", {
        "lib.py": "class Base:\n    def must(self) -> int:\n        return 1\n",
        "use.py": "from lib import Base\n\nBase().must()\n"})
    manager = real_manager(tmp_path)
    try:
        references = await ask(manager, root, action="references", path="lib.py", symbol="Base")
        assert places(references) == [("use.py", 1), ("use.py", 3)], references
        found = await ask(manager, root, action="implementations", path="use.py", symbol="must", line=3)
        assert places(found) == [("lib.py", 2)], found
    finally:
        await manager.close()


# --- changes on disk ---------------------------------------------------------------------------------------------


async def test_disk_changes_reach_the_server_as_created_changed_deleted(make):
    manager, root = make({"old.py": "x = 1\n", "gone.py": "y = 1\n"})
    await ask(manager, root, action="symbols", path="a.py")
    (root / "old.py").write_text("x = 222\n")
    (root / "gone.py").rename(root / "moved.py")
    await ask(manager, root, action="symbols", path="a.py")
    watched = await server_log(manager, "test/watched")
    assert {(item["uri"].rsplit("/", 1)[1], item["type"]) for item in watched} == {
        ("old.py", 2), ("gone.py", 3), ("moved.py", 1)}


@needs_ty
async def test_real_ty_sees_new_renamed_deleted_and_rewritten_files(tmp_path):
    root = python_project(tmp_path / "py", {"lib.py": "def target():\n    pass\n",
                                            "one.py": "from lib import target\ntarget()\n"})
    manager = real_manager(tmp_path)

    async def callers():
        result = await ask(manager, root, action="references", path="lib.py", symbol="target")
        assert result["status"] == "ok", result
        return [place for place in places(result) if place[0] != "lib.py"]

    try:
        assert ("one.py", 2) in await callers()
        (root / "two.py").write_text("from lib import target\n\ntarget()\n")
        assert ("two.py", 3) in await callers()
        (root / "two.py").rename(root / "three.py")
        found = await callers()
        assert ("three.py", 3) in found and not [p for p in found if p[0] == "two.py"], found
        (root / "one.py").write_text("from lib import target\n\n\n\ntarget()\n")
        assert ("one.py", 5) in await callers()
        (root / "three.py").unlink()
        assert not [p for p in await callers() if p[0] == "three.py"]
    finally:
        await manager.close()


async def test_real_rust_sees_a_rewritten_and_a_new_caller(tmp_path, monkeypatch):
    if not _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    root = rust_project(tmp_path / "rs", {"src/lib.rs": "pub mod other;\npub fn hello() {}\n",
                                          "src/other.rs": "pub fn call() {\n    crate::hello()\n}\n"})
    manager = real_manager(tmp_path)
    args = {"action": "references", "path": "src/lib.rs", "symbol": "hello"}
    try:
        assert places(await until_ready(manager, root, **args)) == [("src/other.rs", 2)]
        (root / "src" / "other.rs").write_text("pub fn call() {\n\n\n    crate::hello()\n}\n")
        assert places(await until_ready(manager, root, **args)) == [("src/other.rs", 4)]
        (root / "src" / "more.rs").write_text("pub fn again() {\n    crate::hello()\n}\n")
        (root / "src" / "lib.rs").write_text("pub mod other;\npub fn hello() {}\npub mod more;\n")
        result = await until_ready(manager, root, **args)
        assert result["status"] == "ok" and places(result) == [("src/more.rs", 2), ("src/other.rs", 4)], result
    finally:
        await manager.close()
