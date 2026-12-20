import pytest

from nexus import agents


def _write(directory, name, text):
    directory.mkdir(parents=True, exist_ok=True)
    (directory / f"{name}.md").write_text(text)


def test_builtins_parse_with_their_modes():
    found = agents.load(None)
    assert not found.problems
    assert {a.name: a.mode for a in found.agents.values()} == {
        "build": "all", "orchestrate": "primary", "quick": "subagent", "scout": "subagent"}
    assert [a.name for a in found.allowed(child=False)] == ["build", "orchestrate"]
    assert [a.name for a in found.allowed(child=True)] == ["build", "quick", "scout"]
    # Orchestrate and build start sessions (build only quick or scout) and build forks; both manage automations; scout is read-only.
    assert {a.name: a.control for a in found.agents.values() if a.control} == {
        "orchestrate": ("session", "automation"), "build": ("fork", "session", "automation")}
    assert found.get("scout").tools == (
        "read", "grep", "glob", "bash", "web_search", "web_fetch", "firecrawl", "code", "browser_exec", "browser_screenshot",
    ) and found.get("build").tools is None


def test_unset_delegates_inherit_the_parent_model(tmp_path, monkeypatch):
    found = agents.load(None)
    orchestrate = found.get("orchestrate")
    assert found.delegates(orchestrate) == ["scout", "quick", "build"] and found.delegates(found.get("build")) == ["quick", "scout"] and found.delegates(found.get("quick")) == []
    assert found.unset_delegates(orchestrate, {}) == ["scout", "quick", "build"]
    assert found.unset_delegates(orchestrate, {"scout": ["a/x"], "quick": [], "plan": ["b/y"]}) == ["quick", "build"]
    # A model in the agent file counts as set.
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    _write(tmp_path / "agents", "quick", "---\ndescription: q\nmode: subagent\nmodel: a/small\n---\nBody.\n")
    found = agents.load(None)
    assert found.unset_delegates(found.get("orchestrate"), {"scout": ["a/x"]}) == ["build"]


def test_doctor_reports_unset_delegates_and_stale_pools(tmp_path, monkeypatch):
    from nexus import doctor
    from nexus.config import ConfigFile

    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    row = doctor.check_agents()
    assert row["status"] == "warn" and "orchestrate: scout, quick, build have no model" in row["detail"]
    config = ConfigFile()
    pools = {"scout": ["codex/x"], "quick": ["codex/x"], "build": ["codex/y"], "plan": ["codex/z"]}
    config.patch(config.read()["revision"], {"agents.models": pools}, [])
    row = doctor.check_agents()
    assert row == {"name": "agents", "status": "warn",
                   "detail": "[agents] lists unknown agent plan (ignored unless a project defines it)"}
    config.patch(config.read()["revision"], {"agents.models": {k: v for k, v in pools.items() if k != "plan"}}, [])
    assert doctor.check_agents()["status"] == "ok"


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
    with pytest.raises(ValueError, match="available: build, orchestrate, quick, scout"):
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
            # Build guidance (plan 89 W3) points parallel code cells at its kernel.
            if name == "code" and agent.name == "build":
                continue
            assert f"`{name}`" not in agent.prompt


@pytest.mark.parametrize("name, fragments", [
    ("orchestrate", (
        "not as a mandatory pipeline for every request",
        "start with a focused scout before assigning any build",
        "You own the plan, important decisions, and final result",
        "# Focus the scout",
        "Use quick for a small, self-contained task",
        "Use build for bounded implementation, debugging, or technically deep investigation",
        "# Own the plan",
        "it is not permission to build",
        "# Assign bounded builds",
        "Prefer several small, precise tasks run in parallel",
        "Decide before delegating",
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
    ("build", (
        "# Delegated assignments",
        "the deliverable is the change",
        "inspect the current edit targets",
        "Do not edit another worker's files",
        "report it to the agent that launched you early",
        "Suggested checks are not completed checks",
    )),
])
def test_builtin_workflow_contracts(name, fragments):
    agent = agents.parse(agents.BUILTIN_DIR / f"{name}.md", "builtin")
    for fragment in fragments:
        assert fragment in agent.prompt


def test_model_facing_text_never_says_child_or_parent():
    import json
    import re

    from nexus import browser as browser_control
    from nexus import runtime as runtime_module
    from nexus import workspace as workspace_control
    from nexus.tools import BASH_JOB_TOOLS, DEFAULT_TOOLS

    word = re.compile(r"\b(child|children|parent)\b", re.IGNORECASE)
    found = agents.load(None)
    texts = {f"agent:{agent.name}": agent.prompt + "\n" + agent.description for agent in found.agents.values()}
    registry = {t.spec.name: t for t in (*DEFAULT_TOOLS, *BASH_JOB_TOOLS, *browser_control.TOOLS)}
    runtime = object.__new__(runtime_module.Runtime)
    child_agents = [{"name": a.name, "description": a.description} for a in found.allowed(child=True)]
    names = [*registry, "session", "fork", "message_session", "list_session", "inspect_session", "escalate",
             "automation", "notify", "skill", "mcp_tool_search", "mcp_call", *workspace_control.CONTROL_NAMES]
    for name in names:
        definition = runtime_module.Runtime._definition(runtime, name, registry, child_agents, {}, {})
        texts[f"tool:{name}"] = json.dumps(definition, ensure_ascii=False)
    offenders = {key: word.findall(text) for key, text in texts.items() if word.search(text)}
    assert offenders == {}, offenders
    assert {"tool:session", "tool:message_session", "tool:code", "agent:orchestrate", "agent:build"} <= set(texts)


def test_delegates_key_parse_default_and_unknown(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    found = agents.load(None)
    assert found.get("build").delegates == ("quick", "scout") and found.get("orchestrate").delegates is None
    assert found.delegates(found.get("orchestrate")) == list(agents.DELEGATES)
    _write(tmp_path / "agents", "lead", "---\ndescription: l\ncontrol: [session]\ndelegates: [scout]\n---\nBody.\n")
    _write(tmp_path / "agents", "bad", "---\ndescription: b\ncontrol: [session]\ndelegates: [nobody]\n---\nBody.\n")
    _write(tmp_path / "agents", "worse", "---\ndescription: b\ndelegates: scout\n---\nBody.\n")
    found = agents.load(None)
    assert found.delegates(found.get("lead")) == ["scout"] and "bad" not in found.agents
    errors = {p["path"].rsplit("/", 1)[1]: p["error"] for p in found.problems}
    assert "unknown agents: nobody" in errors["bad.md"] and "delegates must be a list" in errors["worse.md"]
