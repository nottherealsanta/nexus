"""Tests for the code lookups (step 16.3)."""
from __future__ import annotations

import asyncio
import contextlib
import json
import os
import sys
from pathlib import Path

import pytest
from test_lsp_manager import _enable_real_rust

from nexus import executables
from nexus.config import ConfigFile
from nexus.lsp import lookup as lookup_module
from nexus.lsp.lookup import lookup
from nexus.lsp.manager import LspManager
from nexus.tools.base import ToolError

FAKE = str(Path(__file__).with_name("lsp_fake_server.py"))

CODE = """\
class Greeter:
    def hello(self):
        return 1


class Other:
    def hello(self):
        return 2


def use():
    Greeter().hello()
"""


@pytest.fixture(autouse=True)
def _isolated(request, monkeypatch, tmp_path):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "nexus-home"))
    if "real" not in request.node.name:
        monkeypatch.setattr("nexus.lsp.servers._rustup_which", lambda rustup: None)


@pytest.fixture
async def make(tmp_path):
    """A workspace with one Python project and a manager running the fake server."""
    managers: list[LspManager] = []

    def build(files: dict[str, str] | None = None, *, env: dict[str, str] | None = None,
              script: dict | None = None, ready: str = "immediate", enabled: bool = True):
        root = tmp_path / "ws"
        root.mkdir(exist_ok=True)
        for name, text in {"pyproject.toml": "", "a.py": CODE, **(files or {})}.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        environment = {"FAKE_LOOKUP": "1", **(env or {})}
        if script is not None:
            (tmp_path / "script.json").write_text(json.dumps(script))
            environment["FAKE_LOOKUP_SCRIPT"] = str(tmp_path / "script.json")
        inline = ", ".join(f"{key} = {json.dumps(value)}" for key, value in environment.items())
        config = tmp_path / "config.toml"
        config.write_text(
            f"[lsp]\nenabled = {'true' if enabled else 'false'}\nmax_memory_mb = 4096\n"
            f"[lsp.servers.python]\ncommand = {json.dumps([sys.executable, FAKE])}\n"
            f"ready = {json.dumps(ready)}\nenv = {{ {inline} }}\n")
        manager = LspManager(ConfigFile(config), tick_seconds=1000.0)
        managers.append(manager)
        return manager, root

    yield build
    for manager in managers:
        await manager.close()


def rules(**by_name: str):
    def read_action(path: Path) -> str:
        assert Path(path).is_absolute()
        return by_name.get(Path(path).stem, "allow")
    return read_action


async def ask(manager, root, read_action=None, **args):
    result = await lookup(manager, root, args, read_action=read_action or rules())
    assert set(result) - {"name", "kind"} == {"status", "server", "items", "total", "note"}
    json.dumps(result)
    return result


def places(result):
    return [(item["path"], item["line"]) for item in result["items"]]


async def server_log(manager, method="test/lookups"):
    (entry,) = manager.entries.values()
    return await entry.client.request(method)


# --- arguments ---------------------------------------------------------------------------------------------------


@pytest.mark.parametrize("args", [
    {}, {"action": "rename"}, {"action": "symbols"}, {"action": "definition", "path": "a.py"},
    {"action": "diagnostics"}, {"action": "symbols", "path": "a.py", "extra": 1},
    {"action": "symbols", "path": 1}, {"action": "symbols", "query": ""},
    {"action": "definition", "symbol": "x", "line": 0}, {"action": "definition", "symbol": "x", "line": "1"},
    {"action": "definition", "symbol": "x", "line": True}, {"action": "symbols", "path": "a.py", "limit": 0},
    {"action": "symbols", "path": "a.py", "limit": 501},
])
async def test_bad_arguments(make, args):
    manager, root = make()
    with pytest.raises(ToolError):
        await lookup(manager, root, args, read_action=rules())
    assert manager.entries == {}


# --- actions and symbol resolution -------------------------------------------------------------------------------


async def test_symbols_outline_and_project_search(make):
    manager, root = make()
    outline = await ask(manager, root, action="symbols", path="a.py")
    assert outline["status"] == "ok" and outline["server"] == "fake-lsp" and outline["total"] == 5
    assert outline["items"][1] == {"path": "a.py", "line": 2, "end_line": 3, "name": "hello", "kind": "method",
                                   "text": "def hello(self):"}
    search = await ask(manager, root, action="symbols", query="greet")
    assert places(search) == [("a.py", 1)] and "Searched projects: python at the workspace root" in search["note"]
    assert (await ask(manager, root, action="symbols", query="nothing"))["status"] == "not_found"


async def test_outside_workspace_path_is_absolute(make, tmp_path):
    manager, root = make()
    outside = tmp_path / "out" / "o.py"
    outside.parent.mkdir()
    outside.write_text("def far():\n    pass\n")
    result = await ask(manager, root, action="symbols", path=str(outside))
    assert places(result) == [(str(outside.resolve()), 1)]


async def test_definition_by_line_class_method_and_first_use(make):
    manager, root = make()
    by_line = await ask(manager, root, action="definition", path="a.py", symbol="Greeter", line=12)
    assert by_line["status"] == "ok" and places(by_line) == [("a.py", 1)]
    assert by_line["items"][0]["kind"] == "definition"
    method = await ask(manager, root, action="hover", path="a.py", symbol="Other.hello")
    assert places(method) == [("a.py", 7)] and method["items"][0]["text"] == "type of hello"
    pathless_method = await ask(manager, root, action="hover", symbol="Other.hello")
    assert places(pathless_method) == [("a.py", 7)]
    (root / "b.py").write_text("x = Greeter\n")
    first = await ask(manager, root, action="hover", path="b.py", symbol="Greeter")
    assert places(first) == [("b.py", 1)]
    assert (await ask(manager, root, action="definition", path="a.py", symbol="Greeter", line=2))["status"] \
        == "not_found"
    assert (await ask(manager, root, action="definition", path="a.py", symbol="Nope"))["status"] == "not_found"


async def test_references_implementations_and_empty_results(make):
    manager, root = make({"b.py": "from a import Greeter\nlonely = 1\n"})
    references = await ask(manager, root, action="references", symbol="Greeter")
    assert references["status"] == "ok" and places(references) == [("a.py", 12), ("b.py", 1)]
    implementations = await ask(manager, root, action="implementations", path="b.py", symbol="Greeter")
    # Not on the declaration, so the class itself is the implementation.
    assert implementations["status"] == "ok" and places(implementations) == [("a.py", 1)]
    assert (await ask(manager, root, action="references", path="b.py", symbol="lonely"))["status"] == "ok"
    assert (await ask(manager, root, action="definition", path="b.py", symbol="lonely"))["status"] == "not_found"


async def test_ambiguous_and_not_found(make):
    manager, root = make()
    pathless = await ask(manager, root, action="definition", symbol="hello")
    assert pathless["status"] == "ambiguous" and places(pathless) == [("a.py", 2), ("a.py", 7)]
    in_file = await ask(manager, root, action="references", path="a.py", symbol="hello")
    assert in_file["status"] == "ambiguous" and in_file["total"] == 2
    assert (await ask(manager, root, action="definition", symbol="Gree"))["status"] == "not_found"


async def test_diagnostics(make):
    manager, root = make()
    result = await ask(manager, root, action="diagnostics", path="a.py")
    (item,) = result["items"]
    assert item["severity"] == "error" and item["text"].startswith("pulled ") and item["line"] == 1
    empty_manager, _ = make(env={"FAKE_MISSING": "diagnosticProvider"})
    assert (await ask(empty_manager, root, action="diagnostics", path="a.py"))["status"] == "unsupported"


async def test_push_only_diagnostics(make):
    manager, root = make(env={"FAKE_MISSING": "diagnosticProvider", "FAKE_PUSH_DIAGNOSTICS": "1"})
    result = await ask(manager, root, action="diagnostics", path="a.py")
    assert result["status"] == "ok"
    assert result["items"] == [{"path": "a.py", "line": 2, "name": "", "kind": "diagnostic",
                                "severity": "warning", "text": "pushed on open"}]


@pytest.mark.parametrize("name,expected", [("m.rs", [("m.rs", 1)]), ("m.py", [])])
async def test_implementations_keeps_the_definition_only_in_rust(make, tmp_path, name, expected):
    uri = (tmp_path / "ws" / name).resolve().as_uri()
    found = {"result": [{"uri": uri, "range": {"start": {"line": 0, "character": 3},
                                               "end": {"line": 0, "character": 6}}}]}
    manager, root = make({name: "def run(): run()\n"}, script={
        "textDocument/implementation": found, "textDocument/definition": found})
    config = tmp_path / "config.toml"
    text = config.read_text()
    python = text[text.index("[lsp.servers.python]"):]
    config.write_text(text + python.replace("servers.python", "servers.rust"))
    result = await ask(manager, root, action="implementations", path=name, symbol="run", line=1)
    assert result["status"] == "ok" and places(result) == expected


@pytest.mark.parametrize("args", [
    {"action": "symbols", "path": "big.py", "limit": 500},
    {"action": "references", "path": "big.py", "symbol": "f0", "line": 1, "limit": 500},
])
async def test_large_files_are_split_once(make, monkeypatch, args):
    text = "".join(f"def f{index}():\n    return f0\n" for index in range(600))
    manager, root = make({"big.py": text})
    calls = {"_line_offsets": 0, "position_from_offset": 0}

    def counting(name, original):
        def counted(*a, **kw):
            calls[name] += 1
            return original(*a, **kw)
        return counted

    for function in calls:
        monkeypatch.setattr(lookup_module, function, counting(function, getattr(lookup_module, function)))
    result = await ask(manager, root, **args)
    assert len(result["items"]) == 500
    assert calls["_line_offsets"] == 1 and calls["position_from_offset"] <= 1


async def test_unsupported(make):
    manager, root = make(env={"FAKE_MISSING": "referencesProvider,workspaceSymbolProvider"})
    result = await ask(manager, root, action="references", path="a.py", symbol="use")
    assert result["status"] == "unsupported"
    assert (await ask(manager, root, action="symbols", query="use"))["status"] == "unsupported"


async def test_unavailable(make):
    manager, root = make({"x.zzz": "x"}, enabled=False)
    result = await ask(manager, root, action="symbols", path="a.py")
    assert result["status"] == "unavailable" and "disabled" in result["note"] and "grep" in result["note"]
    assert (await ask(manager, root, action="symbols", query="x"))["status"] == "unavailable"
    enabled, _ = make()
    assert (await ask(enabled, root, action="symbols", path="x.zzz"))["status"] == "unavailable"
    assert (await ask(enabled, root, action="symbols", query="x", language="cobol"))["status"] == "unavailable"


@pytest.mark.parametrize("args", [
    {"action": "references", "path": "a.py", "symbol": "use"},
    {"action": "implementations", "path": "a.py", "symbol": "use"},
    {"action": "definition", "symbol": "absent"},
    {"action": "symbols", "query": "absent"},
])
async def test_indexing_is_never_ok(make, monkeypatch, args):
    monkeypatch.setattr(lookup_module, "ACQUIRE_WAIT", 0.3)
    manager, root = make(env={"FAKE_NEVER_READY": "1"}, ready="server_status")
    result = await ask(manager, root, **args)
    assert result["status"] == "indexing" and result["items"] == []


@pytest.mark.parametrize("negotiated", ["utf-8", "utf-16"])
async def test_non_ascii_positions(make, negotiated):
    text = 'def target():\n    pass\n\nx = "é😀漢"; target()\n'
    manager, root = make({"u.py": text}, env={"FAKE_POSITION_ENCODING": negotiated})
    result = await ask(manager, root, action="definition", path="u.py", symbol="target", line=4)
    assert places(result) == [("u.py", 1)]
    sent = [entry for entry in await server_log(manager) if entry["method"] == "textDocument/definition"]
    prefix = 'x = "é😀漢"; '
    expected = len(prefix.encode("utf-8")) if negotiated == "utf-8" else len(prefix.encode("utf-16-le")) // 2
    assert sent[-1]["params"]["position"] == {"line": 3, "character": expected}


async def test_limit_total_dedupe_and_read_once(make, monkeypatch):
    manager, root = make({"b.py": "use(); use()\n" + "use()\n" * 9})
    reads: list[str] = []
    original = Path.read_text

    def read_text(self, *args, **kwargs):
        reads.append(self.name)
        return original(self, *args, **kwargs)

    await ask(manager, root, action="symbols", path="b.py")
    monkeypatch.setattr(Path, "read_text", read_text)
    result = await ask(manager, root, action="references", path="a.py", symbol="use", line=11, limit=3)
    assert result["total"] == 11 and places(result) == [("b.py", 1), ("b.py", 2), ("b.py", 3)]
    assert reads.count("b.py") <= 2  # once here, once by the manager's sync
    monkeypatch.setattr(lookup_module, "MAX_FILE_BYTES", 10)
    big = await ask(manager, root, action="symbols", path="a.py")
    assert big["items"] and all("text" not in item for item in big["items"])


async def test_long_lines_and_hover_are_clipped(make):
    manager, root = make(
        {"b.py": "def long():  # " + "y" * 500 + "\n    pass\n"},
        script={"textDocument/hover": {"result": {"contents": "h" * 5000}}})
    assert len((await ask(manager, root, action="symbols", path="b.py"))["items"][0]["text"]) == 200
    hover = await ask(manager, root, action="hover", path="b.py", symbol="long")
    assert len(hover["items"][0]["text"]) == 4000 and "clipped" in hover["note"]


# --- permissions -------------------------------------------------------------------------------------------------


async def test_permissions_on_results(make, monkeypatch):
    read: set[str] = set()
    original = lookup_module._Lookup.text

    async def text(self, path):
        read.add(path.stem)
        return await original(self, path)

    monkeypatch.setattr(lookup_module._Lookup, "text", text)
    manager, root = make({"secret.py": "use()\n", "careful.py": "use()\n", "open.py": "use()\n"})
    result = await ask(manager, root, rules(secret="deny", careful="ask"), action="references", path="a.py",
                       symbol="use", line=11)
    assert places(result) == [("careful.py", 1), ("open.py", 1)] and result["total"] == 2
    assert "text" not in result["items"][0] and result["items"][1]["text"] == "use()"
    assert "1 result(s) hidden" in result["note"] and "secret" not in result["note"]
    assert read == {"a", "open"}


async def test_permissions_on_path_argument(make):
    manager, root = make()
    with pytest.raises(ToolError, match="denied"):
        await ask(manager, root, rules(a="deny"), action="symbols", path="a.py")
    result = await ask(manager, root, rules(a="ask"), action="symbols", path="a.py")
    assert result["items"] and all("text" not in item for item in result["items"])
    diagnostics = await ask(manager, root, rules(a="ask"), action="diagnostics", path="a.py")
    assert "text" not in diagnostics["items"][0]


@pytest.mark.parametrize("args", [
    {"action": "definition", "symbol": "twin"}, {"action": "symbols", "query": "twin"},
])
async def test_permissions_on_ambiguous_and_workspace_symbols(make, args):
    manager, root = make({name: "def twin():\n    pass\n" for name in ("secret.py", "careful.py", "open.py")})
    result = await ask(manager, root, rules(secret="deny", careful="ask"), **args)
    assert places(result) == [("careful.py", 1), ("open.py", 1)]
    assert "text" not in result["items"][0] and result["items"][1]["text"] == "def twin():"
    assert "1 result(s) hidden" in result["note"] and "secret" not in result["note"]


@pytest.mark.parametrize("action,hidden,has_text", [("deny", True, False), ("ask", False, False),
                                                    ("allow", False, True)])
async def test_hover_checks_the_definition(make, action, hidden, has_text):
    manager, root = make({"secret.py": "def hidden():\n    pass\n", "b.py": "hidden()\n"})
    result = await ask(manager, root, rules(secret=action), action="hover", path="b.py", symbol="hidden")
    assert bool(result["items"]) is not hidden
    assert ("text" in (result["items"] or [{}])[0]) is has_text
    assert ("1 result(s) hidden" in result["note"]) is hidden and "secret" not in result["note"]


# --- failures ----------------------------------------------------------------------------------------------------
# (directory and missing paths first)


@pytest.mark.parametrize("args,expected", [
    ({"action": "references", "symbol": "Needle"}, [("z/use.py", 1)]),
    ({"action": "definition", "symbol": "Needle"}, [("z/m.py", 1)]),
    ({"action": "implementations", "symbol": "Needle"}, []),
    ({"action": "hover", "symbol": "Needle"}, [("z/m.py", 1)]),
    ({"action": "symbols", "query": "needl"}, [("z/m.py", 1)]),
])
async def test_directory_path_looks_up_in_its_project(make, args, expected):
    files = projects(z="def Needle():\n    pass\n", other="def Needle():\n    pass\n")
    files["z/use.py"] = "Needle()\n"
    manager, root = make(files)
    result = await ask(manager, root, path="z", **args)
    assert result["status"] == "ok", result
    # The fake server reads every file below its root, which here is the project.
    assert places(result) == expected and roots(manager, root) == {"z"}


async def test_directory_inside_a_project_takes_the_containing_one(make):
    files = projects(p="x = 1\n", q="def Needle():\n    pass\n")
    files |= {"p/lib.py": "def Needle():\n    pass\n", "p/sub/use.py": "Needle()\n"}
    manager, root = make(files)
    result = await ask(manager, root, action="definition", path="p/sub", symbol="Needle")
    assert result["status"] == "ok" and places(result) == [("p/lib.py", 1)], result
    assert roots(manager, root) == {"p"}


async def test_directory_with_several_definitions_is_ambiguous(make):
    manager, root = make(projects(**{"d/one": "def twin():\n    pass\n", "d/two": "def twin():\n    pass\n",
                                     "out": "def twin():\n    pass\n"}))
    result = await ask(manager, root, action="references", path="d", symbol="twin")
    assert result["status"] == "ambiguous", result
    assert places(result) == [("d/one/m.py", 1), ("d/two/m.py", 1)] and roots(manager, root) == {"d/one", "d/two"}


@pytest.mark.parametrize("args,status", [
    ({"action": "symbols", "path": "."}, "unsupported"),
    ({"action": "diagnostics", "path": "."}, "unsupported"),
    ({"action": "symbols", "path": "missing.py"}, "not_found"),
    ({"action": "references", "path": "nowhere", "symbol": "use"}, "not_found"),
])
async def test_directory_or_missing_path_that_cannot_be_used(make, args, status):
    manager, root = make()
    result = await ask(manager, root, **args)
    assert result["status"] == status and ("file" in result["note"]) and result["items"] == []
    assert manager.entries == {}


async def test_denied_directory_is_refused(make):
    manager, root = make(projects(secret="def use():\n    pass\n"))
    with pytest.raises(ToolError, match="denied"):
        await ask(manager, root, rules(secret="deny"), action="definition", path="secret", symbol="use")
    assert manager.entries == {}


async def test_cancellation_leaves_the_server_usable(make):
    manager, root = make(script={"textDocument/references": {"hang": True}})
    args = {"action": "references", "path": "a.py", "symbol": "use"}
    task = asyncio.create_task(lookup(manager, root, args, read_action=rules()))
    for _ in range(200):
        await asyncio.sleep(0.02)
        if any(entry.client is not None and entry.client._pending for entry in manager.entries.values()) \
                and any(e["method"] == "textDocument/references" for e in await server_log(manager)):
            break
    (entry,) = manager.entries.values()
    pid = entry.client.pid
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    await asyncio.sleep(0.05)
    assert await server_log(manager, "test/cancel_log")
    assert entry.active == 0 and entry.client.pid == pid and entry.client.returncode is None
    assert (await ask(manager, root, action="symbols", path="a.py"))["status"] == "ok"


@pytest.mark.parametrize("script,limit", [({"crash": True}, 30.0), ({"hang": True}, 1.0)])
async def test_crash_and_timeout_mid_request(make, monkeypatch, script, limit):
    monkeypatch.setattr(lookup_module, "TIME_LIMIT", limit)
    manager, root = make(script={"textDocument/references": script})
    result = await ask(manager, root, action="references", path="a.py", symbol="use")
    assert result["status"] == "unavailable" and "grep" in result["note"]
    if "crash" in script:
        assert "exit code 3" in result["note"] and any(
            word in result["note"] for word in ("exited", "closed its output")
        ), result["note"]
    else:
        assert "timed out" in result["note"]
    with contextlib.suppress(ValueError):
        assert all(entry.active == 0 for entry in manager.entries.values())


async def test_content_modified_is_retried(make, monkeypatch):
    error = {"code": -32801, "message": "content modified"}
    manager, root = make(script={"textDocument/definition": {"error": error, "times": 2}})
    result = await ask(manager, root, action="definition", path="a.py", symbol="Greeter", line=12)
    assert result["status"] == "ok" and places(result) == [("a.py", 1)]
    monkeypatch.setattr(lookup_module, "TIME_LIMIT", 1.0)
    stuck, _ = make(script={"textDocument/definition": {"error": error}})
    assert (await ask(stuck, root, action="definition", path="a.py", symbol="Greeter", line=12))["status"] \
        == "indexing"


# --- choosing projects -------------------------------------------------------------------------------------------


async def test_pathless_project_choice_and_cap(make):
    files = {f"p{index}/pyproject.toml": "" for index in range(5)}
    files |= {f"p{index}/m.py": f"def only{index}():\n    pass\n" for index in range(5)}
    files |= {name: "" for name in (".hidden/pyproject.toml", "node_modules/x/pyproject.toml",
                                    "target/pyproject.toml", "deep/er/est/pyproject.toml")}
    manager, root = make(files)
    result = await ask(manager, root, action="symbols", query="ONLY")
    assert places(result) == [(f"p{index}/m.py", 1) for index in range(4)]
    assert "python at p3" in result["note"] and "python at p4" not in result["note"]
    assert "1 more were skipped" in result["note"]
    assert not any(part in result["note"] for part in (".hidden", "node_modules", "target", "est"))
    assert len(manager.entries) == 4


async def test_running_root_is_a_candidate_and_no_candidates(make, tmp_path):
    manager, root = make({"x/y/z/pyproject.toml": "", "x/y/z/m.py": "def deep():\n    pass\n"})
    await ask(manager, root, action="symbols", path="x/y/z/m.py")
    result = await ask(manager, root, action="symbols", query="deep", language="python")
    assert "python at x/y/z" in result["note"]
    empty = tmp_path / "empty"
    empty.mkdir()
    assert (await ask(manager, empty, action="symbols", query="deep"))["status"] == "unavailable"


# --- narrowing projects by text ----------------------------------------------------------------------------------


def projects(**contents: str) -> dict[str, str]:
    files: dict[str, str] = {}
    for name, text in contents.items():
        files |= {f"{name}/pyproject.toml": "", f"{name}/m.py": text}
    return files


def roots(manager, root) -> set[str]:
    return {entry.root.relative_to(root.resolve()).as_posix() for entry in manager.entries.values()}


async def test_only_the_project_with_the_name_is_started(make):
    files = projects(**{f"p{index}": "x = 1\n" for index in range(6)}, z="def Needle():\n    pass\n")
    manager, root = make(files)
    result = await ask(manager, root, action="definition", symbol="Needle")
    assert result["status"] == "ok" and places(result) == [("z/m.py", 1)]
    assert roots(manager, root) == {"z"} and "python at z." in result["note"] and "skipped" not in result["note"]


async def test_nested_root_owns_its_files(make):
    manager, root = make(projects(**{"outer": "x = 1\n", "outer/inner": "def nested():\n    pass\n"}))
    await ask(manager, root, action="definition", symbol="nested")
    assert roots(manager, root) == {"outer/inner"}


@pytest.mark.parametrize("args", [{"action": "definition", "symbol": "Absent"}, {"action": "symbols", "query": "zz"}])
async def test_no_match_starts_nothing(make, args):
    manager, root = make(projects(p="absent = 1\n"))  # the symbol search is case-sensitive
    result = await ask(manager, root, **args)
    assert result["status"] == "not_found" and "no project file contains the name" in result["note"]
    assert manager.entries == {}


async def test_running_first_then_file_count(make):
    files = projects(a1="def other():\n    pass\n", many="thing = 1\n", few="thing = 1\n", run="thing = 1\n")
    files |= {"many/n.py": "thing = 2\n", "many/o.py": "things = 2\n"}
    manager, root = make(files)
    await ask(manager, root, action="symbols", path="run/m.py")
    result = await ask(manager, root, action="definition", symbol="thing")
    assert "python at run, python at many, python at few." in result["note"]


async def test_cap_counts_matching_projects(make):
    files = projects(**{f"p{index}": "needle = 1\n" for index in range(6)}, q="x = 1\n")
    manager, root = make(files)
    result = await ask(manager, root, action="definition", symbol="needle")
    assert "2 more were skipped" in result["note"] and len(manager.entries) == 4


@pytest.mark.parametrize("query", ["-x", "a.*(", "--files", "$(touch pwned)"])
async def test_search_text_is_literal(make, query):
    manager, root = make(projects(p=f"# {query}\ndef f():\n    pass\n", other="axxx = 1\n"))
    result = await ask(manager, root, action="symbols", query=query)
    assert "python at p." in result["note"] and "not narrowed" not in result["note"]
    assert roots(manager, root) == {"p"} and not (root / "pwned").exists()


def fake_rg(monkeypatch, path: str | None) -> None:
    original = lookup_module.executables.find
    monkeypatch.setattr(lookup_module.executables, "find",
                        lambda name, *a, **kw: path if name == "rg" else original(name, *a, **kw))


def sleeping_rg(tmp_path: Path) -> Path:
    script = tmp_path / "slow-rg"
    script.write_text(f"#!{sys.executable}\nimport os, time\n"
                      f"open({str(tmp_path / 'rg.pid')!r}, 'w').write(str(os.getpid()))\ntime.sleep(60)\n")
    script.chmod(0o755)
    return script


async def wait_for_pid(tmp_path: Path) -> int:
    for _ in range(500):
        with contextlib.suppress(OSError, ValueError):
            return int((tmp_path / "rg.pid").read_text())
        await asyncio.sleep(0.01)
    raise AssertionError("the search did not start")


@pytest.mark.parametrize("broken", ["missing", "timeout", "failing"])
async def test_search_fallback(make, monkeypatch, tmp_path, broken):
    manager, root = make(projects(p="def needle():\n    pass\n"))
    if broken == "timeout":
        monkeypatch.setattr(lookup_module, "TEXT_SEARCH_TIMEOUT", 4.0)  # the fake needs time to start under load
        fake_rg(monkeypatch, str(sleeping_rg(tmp_path)))
    else:
        fake_rg(monkeypatch, None if broken == "missing" else str(tmp_path / "no-such-rg"))
    result = await ask(manager, root, action="definition", symbol="needle")
    assert result["status"] == "ok" and "not narrowed" in result["note"]
    assert roots(manager, root) == {".", "p"}
    if broken == "timeout":
        with pytest.raises(ProcessLookupError):
            os.kill(await wait_for_pid(tmp_path), 0)


async def test_cancellation_kills_the_search(make, monkeypatch, tmp_path):
    manager, root = make(projects(p="x = 1\n"))
    fake_rg(monkeypatch, str(sleeping_rg(tmp_path)))
    task = asyncio.create_task(lookup(manager, root, {"action": "definition", "symbol": "x"}, read_action=rules()))
    pid = await wait_for_pid(tmp_path)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)
    assert manager.entries == {}


# --- real servers ------------------------------------------------------------------------------------------------


def real_manager(tmp_path: Path) -> LspManager:
    config = tmp_path / "config.toml"
    config.write_text("[lsp]\nenabled = true\nmax_memory_mb = 8192\n")
    return LspManager(ConfigFile(config))


@pytest.mark.skipif(executables.find("ty") is None, reason="ty is not installed")
async def test_real_ty(tmp_path):
    root = tmp_path / "py"
    root.mkdir()
    (root / "pyproject.toml").write_text('[project]\nname = "x"\nversion = "0"\n')
    (root / "lib.py").write_text("class Greeter:\n    def hello(self) -> str:\n        return 'é😀'\n")
    (root / "main.py").write_text(
        "from lib import Greeter\n\ns = 'é😀'; Greeter().hello()\nbad: int = 'x'\n")
    manager = real_manager(tmp_path)
    try:
        definition = await ask(manager, root, action="definition", path="main.py", symbol="hello", line=3)
        assert definition["status"] == "ok" and places(definition) == [("lib.py", 2)], definition
        references = await ask(manager, root, action="references", symbol="Greeter.hello")
        print("REAL ty references:", references)
        assert references["status"] == "ok" and places(references) == [("main.py", 3)], references
        hover = await ask(manager, root, action="hover", path="main.py", symbol="hello")
        assert hover["status"] == "ok" and "str" in hover["items"][0]["text"], hover
        implementations = await ask(manager, root, action="implementations", path="lib.py", symbol="Greeter.hello")
        assert ("lib.py", 2) not in places(implementations), implementations
        outline = await ask(manager, root, action="symbols", path="lib.py")
        assert [item["name"] for item in outline["items"]] == ["Greeter", "hello"]
        diagnostics = await ask(manager, root, action="diagnostics", path="main.py")
        assert diagnostics["status"] == "ok" and places(diagnostics) == [("main.py", 4)], diagnostics
    finally:
        await manager.close()


async def test_real_rust(tmp_path, monkeypatch):
    if not await _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    manager = real_manager(tmp_path)
    root = tmp_path / "rs"
    (root / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text('[package]\nname = "x"\nversion = "0.1.0"\nedition = "2021"\n[dependencies]\n')
    (root / "Cargo.lock").write_text('version = 3\n\n[[package]]\nname = "x"\nversion = "0.1.0"\n')
    (root / "src" / "lib.rs").write_text(
        "pub mod other;\n\n/// Says hello.\npub fn hello() -> u32 {\n    1\n}\n")
    (root / "src" / "other.rs").write_text("pub fn call() -> u32 {\n    crate::hello()\n}\n")
    try:
        definition = await ask(manager, root, action="definition", path="src/other.rs", symbol="hello", line=2)
        assert definition["status"] in ("ok", "indexing"), definition
        if definition["status"] == "indexing":
            for _ in range(60):
                await asyncio.sleep(1)
                definition = await ask(manager, root, action="definition", path="src/other.rs", symbol="hello", line=2)
                if definition["status"] != "indexing":
                    break
        assert definition["status"] == "ok" and places(definition) == [("src/lib.rs", 4)], definition
        references = await ask(manager, root, action="references", symbol="hello")
        print("REAL rust references:", references)
        assert references["status"] == "ok" and places(references) == [("src/other.rs", 2)], references
        assert "Cargo workspace" in references["note"] and "proc macros are off" in references["note"]
        by_directory = await ask(manager, root.parent, action="references", path="rs", symbol="hello")
        print("REAL rust directory references:", by_directory)
        assert by_directory["status"] == "ok" and places(by_directory) == [("rs/src/other.rs", 2)], by_directory
    finally:
        await manager.close()
