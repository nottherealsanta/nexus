"""Context popover breakdown for an existing session: parts, counts, start and cost (API `/context`)."""
import httpx
import pytest
from conftest import remembering
from waiting import until

from nexus import runtime as runtime_module
from nexus.counting import budget, tool_history_tokens
from nexus.llmhub import catalog
from nexus.llmhub.responses import ResponsesQuirks, input_items
from nexus.llmhub.types import Done, PartDone, Text, ToolCall, Usage
from nexus.server import build_app, make_runtime
from nexus.store import Store

TOKEN = "t0ken"


class Scripted:
    """A provider whose body keeps the request's real text, so the estimate has production-shaped content."""

    name = "fake"

    def __init__(self):
        self.replies: list[list] = []
        self.requests = []

    def body(self, req):
        messages = input_items(req.messages, origin="fake", quirks=ResponsesQuirks())
        return {"model": req.model, "instructions": req.instructions, "input": messages,
                "tools": [{"name": t.name, "description": t.description, "parameters": t.parameters}
                          for t in req.tools]}

    async def stream(self, req):
        self.requests.append(req)
        parts = self.replies.pop(0)
        for part in parts:
            yield PartDone(part)
        yield Usage(input_tokens=4321, output_tokens=5)
        yield Done("tool_calls" if any(isinstance(p, ToolCall) for p in parts) else "end_turn")


@pytest.fixture
def setup(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    provider = Scripted()
    monkeypatch.setattr(runtime_module, "provider_for", lambda ref: (provider, ref.partition("/")[2]))
    rt = make_runtime(remembering(Store(tmp_path / "nexus.db"), "fake/m"))
    app = build_app(rt, token=TOKEN, url="http://test")
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test",
                               headers={"authorization": f"Bearer {TOKEN}"})
    workspace = tmp_path / "proj"
    workspace.mkdir()
    (workspace / "AGENTS.md").write_text("# House rules\n\nAlways run the focused tests.\n")
    (workspace / "note.txt").write_text("hello\n")
    return rt, client, provider, workspace


@pytest.fixture
async def env(setup):
    yield setup
    rt, client, _provider, _workspace = setup
    await client.aclose()
    await rt.shutdown()


async def _prompt(rt, client, sid, text):
    response = await client.post(f"/api/session/{sid}/prompt", json={"text": text})
    assert response.status_code == 202, response.text
    await until(lambda: sid not in rt.turns, f"turn {sid} to finish")


async def test_breakdown_returns_estimated_parts_and_session_stats(env):
    rt, client, provider, workspace = env
    provider.replies = [[ToolCall("c1", "read", '{"path": "note.txt"}')], [Text("done")], [Text("again")]]
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    await _prompt(rt, client, sid, "read the note")
    await _prompt(rt, client, sid, "one more")

    response = await client.get(f"/api/session/{sid}/context?summary=1&breakdown=1")
    assert response.status_code == 200, response.text
    data = response.json()
    assert data["exact"] is True and data["used"] == 4321 and "window" in data
    assert data["parts_exact"] is False
    parts = data["parts"]
    assert set(parts) <= {"instructions", "instruction_file", "tools", "skills", "mcp", "messages",
                          "conversation", "tool_history"}
    for key in ("instructions", "instruction_file", "tools", "conversation", "tool_history"):
        assert parts[key] > 0, key
    assert parts["messages"] == parts["conversation"] + parts["tool_history"]

    stats = data["stats"]
    assert stats["turns"] == 2 and stats["tool_calls"] == 1 and stats["requests"] == 3
    assert stats["model"] == "fake/m"
    assert stats["usage_since"] is not None
    session = (await client.get(f"/api/session/{sid}")).json()
    assert stats["created"] == session["created"] and stats["model"] == session["model"]
    assert stats["cost"] is None  # the fake provider has no models.dev price

    # The parts partition the request body's character estimate (the exact `used` is the provider's number).
    full = (await client.get(f"/api/session/{sid}/context")).json()
    body = {k: v for k, v in full.items() if k not in ("used", "window", "exact", "context_complete")}
    estimate = budget(body, None)["used"]
    assert abs(sum(parts.values()) - parts["messages"] - estimate) <= max(1, estimate // 100)


def test_tool_history_distinguishes_chat_and_anthropic_tool_traffic():
    result = "output " * 100
    chat = {"messages": [{"role": "assistant", "content": "narration", "tool_calls": [{"id": "1"}]},
                         {"role": "tool", "content": result}]}
    anthropic = {"messages": [{"role": "user", "content": [{"type": "text", "text": "hello"},
                                                           {"type": "tool_result", "content": result}]}]}
    for body in (chat, anthropic):
        assert tool_history_tokens(body) > 175
        body["messages"].append({"role": "user", "content": "more prose " * 1000})
        assert 175 < tool_history_tokens(body) < 250
    image = {"type": "image", "source": {"type": "base64", "data": "A" * 100_000}}
    anthropic["messages"][0]["content"][1]["content"] = [image]
    assert 1000 <= tool_history_tokens(anthropic) < 1100


async def test_subagent_usage_only_reports_descendants_and_measured_values(env, monkeypatch):
    from types import SimpleNamespace

    rt, client, _, workspace = env

    async def load():
        return {}, "test"

    monkeypatch.setattr(catalog, "load", load)
    model = SimpleNamespace(id="m", context=20000, input_cost=2.0, output_cost=8.0, cache_read_cost=0.5)
    monkeypatch.setattr(catalog, "models_for", lambda data, provider: [model])
    monkeypatch.setattr("nexus.llmhub.hub.split_ref", lambda ref: tuple(ref.split("/", 1)))

    async def create(**fields):
        response = await client.post("/api/session", json={"directory": str(workspace), **fields})
        assert response.status_code == 200, response.text
        return response.json()["id"]

    root = await create()
    child = await create(parent=root)
    grandchild = await create(parent=child)
    unrelated = await create()
    turn = rt.store.start_turn(child)
    req = rt.store.start_request(turn["id"], child, 1, model="fake/m")
    rt.store.record_usage(req["id"], None, Usage(input_tokens=1000, output_tokens=100))
    rt.store.mark_tool_started(turn["id"], child, ToolCall("x", "read", '{}'))
    result = await client.get(f"/api/session/{root}/subagent-usage")
    assert result.status_code == 200, result.text
    assert result.json() == {
        child: {"used": 1000, "window": 20000, "tool_calls": 1, "cost": pytest.approx(0.0028)},
        grandchild: {"used": None, "window": None, "tool_calls": 0, "cost": None},
    }
    assert (await client.get(f"/api/session/{unrelated}/subagent-usage")).json() == {}


async def test_context_without_breakdown_is_unchanged(env):
    rt, client, provider, workspace = env
    provider.replies = [[Text("done")]]
    sid = (await client.post("/api/session", json={"directory": str(workspace)})).json()["id"]
    await _prompt(rt, client, sid, "hello")

    summary = (await client.get(f"/api/session/{sid}/context?summary=1")).json()
    assert "parts" not in summary and "stats" not in summary and summary["totals"]
    assert set(summary) == {"used", "window", "exact", "totals"}
    full = (await client.get(f"/api/session/{sid}/context")).json()
    assert "parts" not in full and "stats" not in full and full["input"]
