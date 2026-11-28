import pytest

from nexus import agents


def _write(directory, name, text):
    directory.mkdir(parents=True, exist_ok=True)
    (directory / f"{name}.md").write_text(text)


def test_builtins_parse_with_their_modes():
    found = agents.load(None)
    assert not found.problems
    assert {a.name: a.mode for a in found.agents.values()} == {
        "build": "all", "orchestrate": "primary", "plan": "subagent", "quick": "subagent", "scout": "subagent"}
    assert [a.name for a in found.allowed(child=False)] == ["build", "orchestrate"]
    assert [a.name for a in found.allowed(child=True)] == ["build", "plan", "quick", "scout"]
    # Only orchestrate can start sessions, and build can only fork; both manage automations; scout is read-only.
    assert {a.name: a.control for a in found.agents.values() if a.control} == {
        "orchestrate": ("session", "automation"), "build": ("fork", "automation")}
    assert found.get("scout").tools == ("read", "grep", "glob", "ls", "code") and found.get("build").tools is None


def test_mode_is_enforced():
    found = agents.load(None)
    with pytest.raises(ValueError, match="cannot run as a root session; allowed: build, orchestrate"):
        found.get("scout", child=False)
    with pytest.raises(ValueError, match="cannot run as a sub agent"):
        found.get("orchestrate", child=True)
    assert found.get("build", child=True).name == "build"


def test_project_overrides_global_overrides_builtin(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    _write(tmp_path / "home" / "agents", "build", "---\ndescription: global build\n---\nGlobal.")
    project = tmp_path / "proj"
    _write(project / ".agents" / "agents", "build", "---\ndescription: project build\nsteps: 5\n---\nProject.")
    build = agents.load(str(project)).get("build")
    assert (build.description, build.source, build.prompt, build.steps) == ("project build", "project", "Project.", 5)
    assert agents.load(None).get("build").source == "global"


@pytest.mark.parametrize("text, error", [
    ("Just text", "missing frontmatter"),
    ("---\nmodel: x/y\n---\nBody", "description is required"),
    ("---\ndescription: d\ntools: read\n---\nBody", "tools must be a list"),
    ("---\ndescription: d\ncolour: red\n---\nBody", "unknown frontmatter keys: colour"),
    ("---\ndescription: d\n---\n", "body (system prompt) is empty"),
    ("---\ndescription: d\nsteps: 0\n---\nBody", "steps must be"),
    ("---\ndescription: d\nmode: child\n---\nBody", "mode must be one of"),
])
def test_bad_files_are_reported_not_skipped(tmp_path, monkeypatch, text, error):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    _write(tmp_path / "home" / "agents", "bad", text)
    found = agents.load(None)
    assert "bad" not in found.agents
    assert error in found.problems[0]["error"]


def test_unknown_agent_names_the_options():
    with pytest.raises(ValueError, match="available: build, orchestrate, plan, quick, scout"):
        agents.load(None).get("nope")


def test_missing_builtin_install_is_reported(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    missing = tmp_path / "moved-install" / "builtin_agents"
    monkeypatch.setattr(agents, "BUILTIN_DIR", missing)
    found = agents.load(None)
    assert not found.agents
    assert found.problems == [{"path": str(missing), "error": "built-in agents folder is missing"}]


@pytest.mark.parametrize("body", ["Before\n\n{{tools}}\n\nAfter", "Before\n\nAfter"])
def test_render_prompt_does_not_list_tools(tmp_path, body):
    from dataclasses import replace

    agent = replace(agents.load(None).get("build"), prompt=body)
    rendered = agents.render_prompt(agent, ["read"], tmp_path)
    assert "{{tools}}" not in rendered and "# Tools" not in rendered
    assert rendered.startswith("Before\n\nAfter\n\n# Environment\n")
    assert f"Workspace: {tmp_path}" in rendered
    assert "No tools are available" not in rendered
    assert "No tools are available" in agents.render_prompt(agent, [], tmp_path)


def test_builtin_bodies_do_not_describe_tools():
    for agent in agents.load(None).agents.values():
        assert "{{tools}}" not in agent.prompt
        for name in ("read", "bash", "bash_output", "bash_kill", "edit", "write", "ask", "code", "session"):
            assert f"`{name}`" not in agent.prompt


@pytest.mark.parametrize("name, fragments", [
    ("orchestrate", (
        "not as a mandatory pipeline",
        "# Focus the scout",
        "# Plan only when needed",
        "Keep the planner assignment minimal",
        "Do not add instructions about Nexus or the orchestration process",
        "specific, unique path under `/tmp`",
        "# Assign bounded builds",
        "**Owned files / boundaries**",
        "disjoint edit ownership",
        "Check the actual diff and evidence against each acceptance criterion",
        "Do not silently change the model or provider",
    )),
    ("scout", (
        "not an exhaustive repository survey",
        "A tool budget is a ceiling, not a target",
        "**Validation**",
        "suggested commands are not executed tests",
        "**Open questions and next step**",
    )),
    ("plan", (
        "do not repeat broad discovery",
        "owned files / boundaries",
        "acceptance criteria",
        "without overlapping edits",
        "Stop when the plan is actionable; do not implement it",
    )),
    ("build", (
        "# Delegated assignments",
        "inspect the current edit targets",
        "Do not edit another worker's files",
        "report it to the parent early",
        "Suggested checks are not completed checks",
    )),
])
def test_builtin_workflow_contracts(name, fragments):
    agent = agents.parse(agents.BUILTIN_DIR / f"{name}.md", "builtin")
    for fragment in fragments:
        assert fragment in agent.prompt
