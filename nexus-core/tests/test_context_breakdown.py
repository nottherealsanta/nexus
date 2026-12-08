"""Context popover breakdown for an existing session: parts, counts, start and cost (API `/context`)."""
import httpx
import pytest
from conftest import remembering
from waiting import until

from nexus import runtime as runtime_module
from nexus.counting import budget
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
        messages = [{"role": m.role, "content": "".join(getattr(p, "text", "") for p in m.parts if isinstance(p, Text))}
                    for m in req.messages]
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
    assert set(parts) <= {"instructions", "instruction_file", "tools", "skills", "mcp", "messages"}
    for key in ("instructions", "instruction_file", "tools", "messages"):
        assert parts[key] > 0, key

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
    assert abs(sum(parts.values()) - estimate) <= max(1, estimate // 100)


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
