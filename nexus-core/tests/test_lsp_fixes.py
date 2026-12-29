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
from nexus.lsp import lookup as lookup_module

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


# --- output shape ------------------------------------------------------------------------------------------------


async def test_total_counts_every_reference_and_rows_are_trimmed(make):
    manager, root = make({"b.py": "def two():\n    pass\n", "c.py": "two(); two()\n"})
    result = await ask(manager, root, action="references", path="b.py", symbol="two")
    assert result["total"] == 2 and result["items"] == [
        {"path": "c.py", "line": 1, "count": 2, "text": "two(); two()"}], result
    assert (result["name"], result["kind"]) == ("two", "reference")


@needs_ty
async def test_real_ty_two_references_on_a_line(tmp_path):
    root = python_project(tmp_path / "py", {"a.py": "def two():\n    pass\ntwo(); two()\n"})
    manager = real_manager(tmp_path)
    try:
        result = await ask(manager, root, action="references", path="a.py", symbol="two")
        assert result["total"] == 2 and result["items"][0]["count"] == 2, result
    finally:
        await manager.close()


# --- a language that is not the file's ---------------------------------------------------------------------------


async def test_language_that_is_not_the_files_is_unsupported_and_starts_nothing(make):
    manager, root = make()
    result = await ask(manager, root, action="symbols", path="a.py", language="rust")
    assert result["status"] == "unsupported" and "not a rust file" in result["note"], result
    assert manager.entries == {}


async def test_real_python_file_asked_as_rust_starts_no_server(tmp_path, monkeypatch):
    if not await _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    root = python_project(tmp_path / "py", {"a.py": "x = 1\n"})
    manager = real_manager(tmp_path)
    try:
        result = await ask(manager, root, action="hover", path="a.py", symbol="x", language="rust")
        assert result["status"] == "unsupported" and manager.entries == {}, result
    finally:
        await manager.close()


# --- Rust diagnostics --------------------------------------------------------------------------------------------


async def test_real_rust_diagnostics_do_not_read_as_no_errors(tmp_path, monkeypatch):
    if not await _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    root = rust_project(tmp_path / "rs", {"src/lib.rs": (
        "pub fn take(_s: String) {}\npub fn go() {\n    let s = String::new();\n    take(s);\n    take(s);\n}\n")})
    manager = real_manager(tmp_path)
    try:
        result = await until_ready(manager, root, action="diagnostics", path="src/lib.rs")
        assert result["status"] == "partial" and "cargo check" in result["note"], (result["status"], result["note"])
    finally:
        await manager.close()


async def test_fake_rust_diagnostics_are_partial(make, tmp_path):
    manager, root = make({"m.rs": "fn run() {}\n"})
    config = tmp_path / "config.toml"
    text = config.read_text()
    python = text[text.index("[lsp.servers.python]"):]
    config.write_text(text + python.replace("servers.python", "servers.rust"))
    result = await ask(manager, root, action="diagnostics", path="m.rs")
    assert result["status"] == "partial" and "cargo check" in result["note"], result


async def test_timeout_while_the_server_is_loading_is_indexing(make, monkeypatch):
    monkeypatch.setattr(lookup_module, "TIME_LIMIT", 1.0)
    manager, root = make(env={"FAKE_NEVER_READY": "1"}, ready="server_status",
                         script={"textDocument/documentSymbol": {"hang": True}})
    result = await ask(manager, root, action="symbols", path="a.py")
    assert result["status"] == "indexing" and "timed out" in result["note"], result


@needs_ty
async def test_real_ty_reference_through_an_untyped_value_is_not_ok(tmp_path):
    root = python_project(tmp_path / "py", {
        "a.py": "class Service:\n    def publish(self):\n        pass\n\n\nService().publish()\n",
        "b.py": "def run(service):\n    service.publish()\n"})
    manager = real_manager(tmp_path)
    try:
        args = {"action": "references", "path": "a.py", "symbol": "Service.publish"}
        result = await ask(manager, root, **args)
        assert result["status"] == "partial" and "1 other line(s) use `.publish`" in result["note"], result
        (root / "b.py").write_text("from a import Service\n\n\ndef run(service: Service):\n    service.publish()\n")
        result = await ask(manager, root, **args)
        assert result["status"] == "ok" and result["total"] == 2, result
    finally:
        await manager.close()


async def test_server_cancelled_is_retried(make):
    manager, root = make(script={"textDocument/references": {
        "error": {"code": -32802, "message": "server cancelled the request"}, "times": 1}})
    result = await ask(manager, root, action="references", path="a.py", symbol="use")
    assert result["status"] == "ok", result


# --- names -------------------------------------------------------------------------------------------------------


@needs_ty
async def test_real_ty_inherited_module_and_qualified_names(tmp_path):
    root = python_project(tmp_path / "py", {
        "pkg/__init__.py": "from .mod import CONSTANT\n",
        "pkg/mod.py": "CONSTANT = 42\n\nclass Base:\n    def inherited(self):\n        return 1\n\n"
                      "class Greeter(Base):\n    pass\n",
        "use.py": "from pkg.mod import Greeter\n\nGreeter().inherited()\n"})
    manager = real_manager(tmp_path)
    try:
        for path in ({}, {"path": "pkg/mod.py"}):
            found = await ask(manager, root, action="definition", symbol="Greeter.inherited", **path)
            assert places(found) == [("pkg/mod.py", 4)], found
            found = await ask(manager, root, action="references", symbol="Greeter.inherited", **path)
            assert places(found) == [("use.py", 3)], found
        constant = await ask(manager, root, action="definition", symbol="pkg.mod.CONSTANT")
        assert places(constant) == [("pkg/mod.py", 1)], constant
        outline = await ask(manager, root, action="symbols", path="pkg/mod.py", query="Base.inherited")
        assert places(outline) == [("pkg/mod.py", 4)], outline
        missing = await ask(manager, root, action="definition", symbol="Greeter.nothing")
        assert missing["status"] == "not_found" and "Try symbols" in missing["note"], missing
    finally:
        await manager.close()


async def test_real_rust_fields_reexports_and_trait_defaults(tmp_path, monkeypatch):
    if not await _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    root = rust_project(tmp_path / "rs", {
        "src/lib.rs": "pub mod sub;\npub use sub::sub_fn;\npub struct Point {\n    pub x: u32,\n}\n"
                      "pub trait Greet {\n    fn hi(&self) {}\n}\npub struct En;\nimpl Greet for En {}\n",
        "src/sub.rs": "pub fn sub_fn() {}\n"})
    manager = real_manager(tmp_path)
    try:
        for symbol, place in (("sub_fn", ("src/sub.rs", 1)), ("Point.x", ("src/lib.rs", 4)),
                              ("En.hi", ("src/lib.rs", 7))):
            found = await until_ready(manager, root, action="definition", symbol=symbol)
            assert found["status"] == "ok" and places(found) == [place], (symbol, found)
    finally:
        await manager.close()


async def test_qualified_query_and_not_found_hint(make):
    manager, root = make()
    outline = await ask(manager, root, action="symbols", path="a.py", query="Other.hello")
    assert places(outline) == [("a.py", 7)], outline
    missing = await ask(manager, root, action="definition", symbol="Greeter.nothing")
    assert missing["status"] == "not_found" and "Try symbols" in missing["note"], missing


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
    if not await _enable_real_rust(monkeypatch):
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
