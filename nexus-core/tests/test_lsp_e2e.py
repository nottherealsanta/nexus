"""`lsp(...)` through a real `code` cell into the real lookup and manager (plans/complete/25-release/16-lsp-kernel.md, 16.3)."""
import asyncio
import json
import os
import sys
from pathlib import Path

import pytest
from test_lsp_kernel import cell, env, nested, session  # noqa: F401  (env is a fixture)
from test_lsp_lookup import CODE, FAKE
from test_lsp_manager import _enable_real_rust

from nexus import executables
from nexus.config import ConfigFile
from nexus.lsp import lookup as real_lookup
from nexus.lsp import servers

RUSTUP_WHICH = servers._rustup_which
REFERENCES = 'r = await lsp(action="references", path="a.py", symbol="Greeter")\nprint(type(r).__name__, r["status"])'


@pytest.fixture
def live(env, monkeypatch, tmp_path):  # noqa: F811
    monkeypatch.setitem(sys.modules, "nexus.lsp.lookup", real_lookup)  # undo the stub `env` installs
    monkeypatch.setattr("nexus.lsp.servers._rustup_which", lambda rustup: None)
    (env.workspace / "pyproject.toml").write_text('[project]\nname = "x"\nversion = "0"\n')

    def configure(*, enabled=True, script=None, fake=True, rules=None):
        text = f"[lsp]\nenabled = {'true' if enabled else 'false'}\nmax_memory_mb = 8192\n"
        if fake:
            environment = {"FAKE_LOOKUP": "1"}
            if script is not None:
                (tmp_path / "script.json").write_text(json.dumps(script))
                environment["FAKE_LOOKUP_SCRIPT"] = str(tmp_path / "script.json")
            inline = ", ".join(f"{key} = {json.dumps(value)}" for key, value in environment.items())
            text += (f"[lsp.servers.python]\ncommand = {json.dumps([sys.executable, FAKE])}\n"
                     f"ready = \"immediate\"\nenv = {{ {inline} }}\n")
        if rules:
            text += "[tools.permission]\n" + "".join(f"{json.dumps(k)} = {json.dumps(v)}\n" for k, v in rules.items())
        path = ConfigFile().path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    env.configure = configure
    return env


def results(env):  # noqa: F811
    return [json.loads(call["output"]) for call in nested(env) if call["tool"] == "lsp"]


def places(result):
    return [(item["path"], item["line"]) for item in result["items"]]


def pids(env):  # noqa: F811
    return [entry.client.pid for entry in env.rt.lsp.entries.values()]


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


async def test_fake_references_dict_and_gather_shares_one_server(live):
    live.configure()
    (live.workspace / "a.py").write_text(CODE)
    sid = await session(live)
    out, asked = await cell(live, sid, 'import asyncio\nrs = await asyncio.gather(*[lsp(action="references", '
                                       'path="a.py", symbol="Greeter") for _ in range(3)])\n'
                                       'print([(type(r).__name__, r["status"], r["total"]) for r in rs])')
    assert str([("dict", "ok", 1)] * 3) in out and not asked, out
    assert [places(r) for r in results(live)] == [[("a.py", 12)]] * 3
    assert len(pids(live)) == 1
    (entry,) = live.rt.lsp.entries.values()
    assert await entry.client.request("test/initialize_count") == 1


async def test_fake_cancelled_cell_keeps_the_server(live):
    live.configure(script={"textDocument/references": {"hang": True, "times": 1}})
    (live.workspace / "a.py").write_text(CODE)
    sid = await session(live)
    await cell(live, sid, 'await lsp(action="symbols", path="a.py")')
    [pid] = pids(live)
    out, _ = await cell(live, sid, REFERENCES, timeout_s=3)
    assert "timed out" in out, out
    (entry,) = live.rt.lsp.entries.values()
    assert await entry.client.request("test/cancel_log"), "the request was cancelled at the server"
    assert alive(pid) and entry.active == 0
    out, _ = await cell(live, sid, REFERENCES)
    assert "dict ok" in out and pids(live) == [pid], out


async def test_fake_nested_edit_is_seen_by_the_next_lookup(live):
    live.configure()
    (live.workspace / "a.py").write_text(CODE)
    sid = await session(live)
    await cell(live, sid, REFERENCES)
    out, _ = await cell(live, sid, 'await edit(path="a.py", old_string="def use():", '
                                   'new_string="# moved\\n# down\\ndef use():")\n' + REFERENCES)
    assert "dict ok" in out, out
    before, after = results(live)
    assert places(before) == [("a.py", 12)]
    assert [line + 2 for _, line in places(before)] == [line for _, line in places(after)], (before, after)
    assert len(pids(live)) == 1


async def test_fake_denied_result_file_appears_nowhere(live):
    live.configure(rules={"read(*hidden*)": "deny"})
    (live.workspace / "a.py").write_text(CODE)
    (live.workspace / "hidden_zq.py").write_text("use()  # TOPSECRET\n")
    (live.workspace / "open.py").write_text("use()\n")
    sid = await session(live)
    out, asked = await cell(live, sid, 'print(await lsp(action="references", path="a.py", symbol="use", line=11))')
    assert "open.py" in out and "1 result(s) hidden" in out and not asked, out
    for seen in (out, json.dumps(nested(live))):
        assert "hidden_zq" not in seen and "TOPSECRET" not in seen


async def test_fake_ask_rule_returns_location_without_text(live):
    live.configure(rules={"read(careful*)": "ask"})
    (live.workspace / "a.py").write_text(CODE)
    (live.workspace / "careful.py").write_text("use()  # TOPSECRET\n")
    sid = await session(live, permission="ask")
    out, asked = await cell(live, sid, 'print(await lsp(action="references", path="a.py", symbol="use", line=11))')
    [result] = results(live)
    [item] = [item for item in result["items"] if item["path"] == "careful.py"]
    assert item["line"] == 1 and "text" not in item and "TOPSECRET" not in out + json.dumps(nested(live))
    assert not asked and not [k for k, _ in live.events if k == "permission.asked"]


async def test_fake_disabled_is_unavailable_and_starts_nothing(live, monkeypatch):
    live.configure(enabled=False)
    (live.workspace / "a.py").write_text(CODE)
    spawned = []
    spawn = asyncio.create_subprocess_exec

    async def record(*command, **kwargs):
        spawned.append(command)
        return await spawn(*command, **kwargs)

    monkeypatch.setattr(asyncio, "create_subprocess_exec", record)
    sid = await session(live)
    out, _ = await cell(live, sid, REFERENCES)
    assert "dict unavailable" in out and pids(live) == [], out
    assert not [command for command in spawned if FAKE in command]


async def test_fake_shutdown_leaves_no_server(live):
    live.configure()
    (live.workspace / "a.py").write_text(CODE)
    sid = await session(live)
    await cell(live, sid, REFERENCES)
    [pid] = pids(live)
    assert alive(pid)
    await live.rt.shutdown()
    assert not alive(pid)


@pytest.mark.skipif(executables.find("ty") is None, reason="ty is not installed")
async def test_real_ty_definition_and_references(live):
    live.configure(fake=False)
    (live.workspace / "lib.py").write_text("class Greeter:\n    def hello(self) -> str:\n        return 'é😀'\n")
    (live.workspace / "main.py").write_text("from lib import Greeter\n\ns = 'é😀'; Greeter().hello()\n")
    sid = await session(live)
    out, _ = await cell(live, sid,
                        'd = await lsp(action="definition", path="main.py", symbol="hello", line=3)\n'
                        'r = await lsp(action="references", symbol="Greeter.hello")\n'
                        'print(d["status"], r["status"])')
    assert "ok ok" in out, (out, results(live))
    definition, references = results(live)
    assert places(definition) == [("lib.py", 2)] and places(references) == [("main.py", 3)]
    [pid] = pids(live)
    await live.rt.shutdown()
    assert not alive(pid)


async def test_real_rust_references(live, monkeypatch, tmp_path):
    monkeypatch.setattr("nexus.lsp.servers._rustup_which", RUSTUP_WHICH)
    if not await _enable_real_rust(monkeypatch):
        pytest.skip("rust-analyzer/cargo are not installed")
    live.configure(fake=False)
    root = tmp_path / "rs"
    (root / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text('[package]\nname = "x"\nversion = "0.1.0"\nedition = "2021"\n[dependencies]\n')
    lock = 'version = 3\n\n[[package]]\nname = "x"\nversion = "0.1.0"\n'
    (root / "Cargo.lock").write_text(lock)
    (root / "src" / "lib.rs").write_text("pub mod other;\n\npub fn hello() -> u32 {\n    1\n}\n")
    (root / "src" / "other.rs").write_text("pub fn call() -> u32 {\n    crate::hello()\n}\n")
    sid = await session(live, directory=str(root))
    code = 'r = await lsp(action="references", path="src/lib.rs", symbol="hello")\nprint(r["status"], r["total"])'
    for _ in range(90):
        await cell(live, sid, code)
        result = results(live)[-1]
        assert not (result["status"] == "ok" and not result["items"]), result
        if result["status"] != "indexing":
            break
        await asyncio.sleep(1)
    assert result["status"] == "ok" and places(result) == [("src/other.rs", 2)], result
    assert (Path(root) / "Cargo.lock").read_text() == lock
    [pid] = pids(live)
    await live.rt.shutdown()
    assert not alive(pid)
