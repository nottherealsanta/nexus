"""Repeated identical reads return a short line (plan 89 W1.4)."""
import json

import pytest
from test_fork import Scripted, _call, _idle, _outputs, _parent  # noqa: F401
from test_fork import env as fork_env  # noqa: F401

from nexus import read_repeat
from nexus.llmhub.types import Message, Text, ToolCall, ToolResult


@pytest.fixture
def env(fork_env):  # noqa: F811
    return fork_env


async def _run(env, replies, text="go"):
    rt, client, provider, workspace, _ = env
    provider.replies = replies
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": text})
    await _idle(rt)
    return parent


def _read(call_id, **args):
    return _call(call_id, "read", path="README.md", **args)


async def test_same_read_twice_returns_the_short_line(env):
    rt, *_ = env
    parent = await _run(env, [[_read("c1")], [_read("c2")], [Text("done")]])
    first, second = _outputs(rt, parent["id"])
    assert first.startswith("[version ") and "hello" in first
    version = first[len("[version "):][:6]
    assert second == f"[version {version}] unchanged since your read at call c1; content omitted (same lines 1–1 of 1)"


async def test_edited_file_gives_full_content(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [[_read("c1")], [Text("a")], [_read("c2")], [Text("b")]]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    (workspace / "README.md").write_text("changed\n")
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "again"})
    await _idle(rt)
    assert "changed" in _outputs(rt, parent["id"])[1]


async def test_other_range_gives_full_content(env):
    rt, _, _, workspace, _ = env
    (workspace / "README.md").write_text("".join(f"line {n}\n" for n in range(1, 11)))
    parent = await _run(env, [[_read("c1")], [_read("c2", offset=3, limit=2)], [_read("c3", offset=1, limit=2000)],
                              [Text("done")]])
    first, second, third = _outputs(rt, parent["id"])
    assert "line 3" in second and "unchanged" not in second
    assert "unchanged since your read at call c1" in third  # offset 1 / limit 2000 is the default range
    assert "line 1" in first


async def test_error_and_image_and_directory_are_never_shortened(env):
    rt, *_, workspace, _ = (*env[:4], env[4])
    (workspace / "pic.png").write_bytes(b"not an image")
    parent = await _run(env, [[_call("c1", "read", path="missing.txt")], [_call("c2", "read", path="missing.txt")],
                              [_call("c3", "read", path=".")], [_call("c4", "read", path=".")], [Text("done")]])
    outputs = _outputs(rt, parent["id"])
    assert all("unchanged" not in o for o in outputs)
    assert outputs[0] == outputs[1] and outputs[2] == outputs[3]


def _full(version="abc123"):
    return f"[version {version}]\n     1\thello"


def _calls(*pairs):
    messages = []
    for call_id, args, output, error in pairs:
        messages.append(Message("assistant", (ToolCall(call_id, "read", json.dumps(args)),)))
        messages.append(Message("tool", (ToolResult(call_id, output, is_error=error),)))
    return messages


def test_clipped_and_error_earlier_results_are_not_matched(tmp_path):
    (tmp_path / "f").write_text("hello\n")
    args = {"path": "f"}
    clipped = "[version abc123]\n     1\thello" + " [… line clipped at 2000 of 3000 characters; read cannot show the rest]"
    for earlier, error in ((clipped, False), (_full(), True)):
        messages = _calls(("a", args, earlier, error), ("b", args, "", False))
        assert read_repeat.unchanged_read_line(messages, "b", args, _full(), tmp_path) is None
    truncated = "[version abc123]\n     1\ta\n[lines 1–1 of 5; continue at offset=2]"
    messages = _calls(("a", args, truncated, False), ("b", args, "", False))
    assert read_repeat.unchanged_read_line(messages, "b", args, truncated, tmp_path) is None
    messages = _calls(("a", args, _full(), False), ("b", args, "", False))
    assert read_repeat.unchanged_read_line(messages, "b", args, _full(), tmp_path).startswith("[version abc123] unchanged")
    assert read_repeat.unchanged_read_line(messages, "b", args, _full("ffffff"), tmp_path) is None


async def test_fork_after_parent_read_gets_the_short_line(env):
    rt, client, provider, workspace, _ = env
    provider.replies = [[_read("c0")], [_call("c1", agent="fork", prompt="look")], [_read("f1")], [Text("report")],
                        [Text("done")]]
    parent = await _parent(client, workspace)
    await client.post(f"/api/session/{parent['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    [child] = rt.store.children(parent["id"])
    [result] = [p for m in rt.store.messages(child.id) if m.message.role == "tool"
                for p in m.message.parts if p.call_id == "f1"]
    assert "unchanged since your read at call c0" in result.output


async def test_new_session_after_handoff_gets_full_content(env):
    rt, client, provider, workspace, _ = env
    parent = await _run(env, [[_read("c1")], [Text("done")]])
    other = await _parent(client, workspace)
    provider.replies = [[_read("c2")], [Text("done")]]
    await client.post(f"/api/session/{other['id']}/prompt", json={"text": "go"})
    await _idle(rt)
    assert "hello" in _outputs(rt, other["id"])[0]
    assert parent["id"] != other["id"]


async def test_code_kernel_reads_are_unaffected(env):
    rt, *_ = env
    code = "print(await read(path='README.md'))" if False else "print(read(path='README.md'))"
    parent = await _run(env, [[_read("c1")], [_call("c2", "code", code=code)], [Text("done")]])
    first, second = _outputs(rt, parent["id"])
    assert "unchanged" not in second
