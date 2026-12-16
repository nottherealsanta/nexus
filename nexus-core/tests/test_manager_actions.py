import pytest
from manager_support import Harness

from nexus.manager.turn import TurnState
from nexus.tools.base import ToolError


@pytest.fixture
async def h(tmp_path, monkeypatch):
    harness = Harness(tmp_path, monkeypatch)
    harness.manager.turn = TurnState("turn", "typed", "open it", 1)
    yield harness
    await harness.close()


async def test_client_events_and_audit(h):
    h.open_stream()
    await h.manager.tools.open_website({"url": "https://huggingface.co/path"})
    await h.manager.tools.start_recording({})
    await h.flush()
    assert h.of("open_url")[-1]["data"] == {"url": "https://huggingface.co/path"}
    assert h.of("start_recording")[-1]["data"] == {}
    assert {row['tool'] for row in h.store.audit()} >= {'open_website', 'start_recording'}
    assert h.manager.turn.acted


@pytest.mark.parametrize("url", ["file:///tmp/a", "http://localhost", "http://foo.localhost", "http://127.0.0.1",
                                 "https://[::1]/", "http://192.168.1.1", "https://foo.local", "https://example.com@127.0.0.1",
                                 "https://example.com bad", "https://example.com:99999"])
async def test_reject_non_public_urls(h, url):
    with pytest.raises(ToolError):
        await h.manager.tools.open_website({"url": url})
    assert not h.store.audit()[0]['ok']


async def test_tools_require_authority_and_rate_limit(h):
    h.manager.turn.source = 'wake'
    with pytest.raises(ToolError):
        await h.manager.tools.start_recording({})
    assert not h.store.audit()[0]['ok']
    h.manager.turn.source = 'typed'
    h.manager.turn.counts['other'] = h.manager.limiter.TURN_TOTAL
    with pytest.raises(ToolError):
        await h.manager.tools.start_recording({})


async def test_open_project_fuzzy_and_session_rank(h, monkeypatch):
    import time

    from manager_seed import seed

    project = h.project('nexus')
    session = seed(h.store, project, title='Fix broken sidebar', user='fix sidebar', answer='done', now=time.time())
    calls = []

    async def navigate(args):
        calls.append(args)
        return 'opened'

    monkeypatch.setattr(h.manager.tools, 'navigate', navigate)
    assert await h.manager.tools.open_project({'name': 'nexu'}) == 'opened'
    assert calls[-1] == {'project': project.id}
    assert await h.manager.tools.open_session({'topic': 'Fix broken sidebar'}) == 'opened'
    assert calls[-1] == {'handle': h.manager.retriever.handle_for(session)}
    with pytest.raises(ToolError):
        await h.manager.tools.open_session({'topic': 'unrelated astronomic quantum neutron'})
    assert {'open_project', 'open_session'} <= {row['tool'] for row in h.store.audit()}
