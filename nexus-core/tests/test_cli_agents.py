from nexus.cli import _agent_list, _agents_reinit, _chat_line


def test_agents_reinit_removes_builtin_copies_only(tmp_path, monkeypatch, capsys):
    home = tmp_path / "home"
    monkeypatch.setenv("NEXUS10_HOME", str(home))
    agents = home / "agents"
    agents.mkdir(parents=True)
    (agents / "orchestrate.md").write_text("stale copy")
    (agents / "custom.md").write_text("mine")
    _agents_reinit()
    assert not (agents / "orchestrate.md").exists()
    assert (agents / "custom.md").read_text() == "mine"
    [backup] = (home / "backups").iterdir()
    assert (backup / "orchestrate.md").read_text() == "stale copy"
    assert "orchestrate" in capsys.readouterr().out
    _agents_reinit()  # nothing left to remove; never copies built-ins in
    assert sorted(p.name for p in agents.iterdir()) == ["custom.md"]


class AgentClient:
    async def call(self, method, path, *args, **kwargs):
        assert (method, path) == ("GET", "/api/agent")
        return {"agents": [
            {"name": name, "mode": mode, "source": "project", "model": None,
             "effort": None, "steps": None, "tools": None, "description": ""}
            for name, mode in [("build", "all"), ("orchestrate", "primary"),
                               ("scout", "subagent"), ("custom", "primary")]
        ], "problems": []}


async def test_agent_list_keeps_full_catalog_by_default(capsys):
    await _agent_list(AgentClient(), "/work")
    output = capsys.readouterr().out
    assert all(name in output for name in ("build", "orchestrate", "scout", "custom"))


async def test_chat_agent_list_follows_session_context(capsys):
    session = {"id": "s", "directory": "/work", "agent": "build", "model": "m",
               "model_source": "session", "effort": None, "disabled_tools": []}
    for parent, included, excluded in [
        (None, ("build", "orchestrate", "custom"), "scout"),
        ("parent", ("build", "scout"), "orchestrate"),
    ]:
        await _chat_line(AgentClient(), {**session, "parent_id": parent}, "/agent", None)
        output = capsys.readouterr().out
        assert all(name in output for name in included)
        assert excluded not in output
        if parent:
            assert "custom" not in output
