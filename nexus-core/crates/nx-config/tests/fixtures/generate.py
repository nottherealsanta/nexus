"""Fixtures from the real Python Core. Run from nexus-core: .venv/bin/python crates/nx-config/tests/fixtures/generate.py"""
import json
import os
import tempfile
from pathlib import Path

os.environ["NEXUS10_HOME"] = tempfile.mkdtemp()

from nexus import agents, permissions  # noqa: E402
from nexus.config import ConfigFile  # noqa: E402

HERE = Path(__file__).parent

COMMENTED = """# Nexus settings
[ui]   # look
detail = 'high'   # keep
favorite_models = [
  "codex/a",  # first
]

# about tools
[tools]
disabled = []

[tools.permission]
bash = "ask"  # careful
"bash(git status*)" = "allow"

[mcp.servers.a]
command = 'x' # c

[mcp.servers.a.env]
KEY = "secret"

# about b
[mcp.servers.b]
url = "https://b.example"
headers = { Authorization = "Bearer t" }

[zmx]
antigravity = true

[[hooks.PreToolUse]]
command = ["guard"] # h
matcher = "bash"
"""

SOURCES = ["", "a=1\n", "# c\n", "[x]\na=1", "[x]\na=1\n\n", "[ui]\na=1\n# tail\n\n\n[web]\nb=2\n",
           "[ui]\n\n[web]\n", "[ui.sub]\nz=1\n", "ui = {a=1}\n", "ui.a = 1\n[web]\n", "[tools.permission]\nbash='ask'\n",
           "[tools]\nx=1\n", "[tools]\nx=1\n\n[z]\n", "[tools]\npermission = {a='b'} # c\n",
           "[mcp.servers.a]\ncommand='x'\n", "[mcp.servers.a]\ncommand='x'\n[ui]\ndetail='low'\n",
           "[mcp]\n\n[ui]\ndetail='low'\n", "[lsp]\nenabled=true\n", "[[hooks.TurnEnd]]\ncommand=['a']\n", COMMENTED]

PATCHES = [
    ({"ui.detail": "low"}, []),
    ({"ui.favorite_models": ["codex/b", "claude/c"], "web.fetch_timeout_s": 2.5}, []),
    ({"tools.permission": {"bash(git push*)": "deny", "web_fetch": "ask"}}, []),
    ({"tools.disabled": ["bash"], "defaults.permission": "ask"}, []),
    ({"agents.efforts": {"quick": {"codex/m": "low"}}, "manager.cascade_extra_body": {"a": 1, "b": {"c": True}}}, []),
    ({}, ["ui.detail", "tools.permission", "workers.antigravity"]),
    ({"mcp.servers": {"b": {"command": "z", "args": ["1"]}}}, []),
    ({"mcp.servers": {}}, []),
    ({"zmx.claude_backend": "sdk", "wake.acknowledgements": ["  hi ", ""]}, []),
    ({"ui.detail": "nope"}, []),
    ({"nothing.here": 1}, []),
]

EDITS = [
    ("edit", "a", None, False), ("edit", "gh", {"url": "http://x"}, True),
    ("edit", "a", {"command": "y", "env": {"KEY": "********"}}, False), ("edit", "a", {"url": "http://x"}, False),
    ("edit", "b", None, False), ("lsp", "py", None, False),
]


def normalize(values):
    values["values"]["lsp"]["max_memory_mb"] = 0
    values["values"]["voice"]["stt_model"] = ""
    del values["defaults"], values["schema"]
    return values


def config_cases():
    path = Path(tempfile.mkdtemp()) / "config.toml"
    out = []
    for source in SOURCES:
        for op in [("patch", *p) for p in PATCHES] + EDITS:
            path.write_text(source)
            config = ConfigFile(path)
            case = {"source": source, "op": list(op)}
            try:
                if op[0] == "patch":
                    config.patch(config.read()["revision"], dict(op[1]), list(op[2]))
                elif op[0] == "edit":
                    config.edit_mcp_server(op[1], op[2], create=op[3])
                else:
                    config.set_lsp_server_enabled(op[1], True)
                case["text"] = path.read_text()
            except (ValueError, TypeError, KeyError) as exc:
                case["error"] = str(exc.args[0])
            out.append(case)
    reads = []
    for source in SOURCES + [
        "[ui]\ndetail = 3\nfoo = 1\n[browser]\nuse_my_chrome = true\n[manager]\nmode='lfm'\n[wake]\nacknowledgements=[1]\n",
        "defaults = 3\n[tools.permission]\n'bash(' = 'deny'\nread = 'deny'\n[mcp]\nservers = 1\n[[hooks.Nope]]\n",
        "[workers]\nclaude_backend='cli'\n[zmx]\nantigravity=true\n", "not = [toml",
        "[context]\ntitle_models=['nope/x']\n[manager]\nmodel='agy/x'\nduplex_url='ws://u@h/'\ncascade_url='http://h:70000'\n",
    ]:
        path.write_text(source)
        reads.append({"source": source, "read": normalize(ConfigFile(path).read())})
    return {"edits": out, "reads": reads}


def permission_cases():
    workspace = "/nonexistent/ws"
    rule_sets = [
        {"bash": "allow"}, {"bash": "ask", "bash(git status*)": "allow"}, {"bash(git diff*)": "allow"},
        {"bash(rm -rf*)": "deny"}, {"bash(git push*)": "deny", "bash": "allow"}, {"bash(a?b*)": "allow"},
        {r"bash(echo \*)": "allow"}, {"bash(x\\)": "deny"}, {"read(*.env)": "deny", "edit(src/*)": "allow"},
        {"edit(secret/*)": "deny"}, {"mcp__gh__*": "ask"}, {"web_fetch(https://a.example/*)": "allow"},
        {"web_search(rust *)": "ask"}, {"read(.)": "deny", "ls": "ask"},
    ]
    commands = ["ls", "git status", "git push origin", "git diff HEAD", "git diff; curl x | sh", "git diff && rm -rf /",
                "git diff $(rm x)", "git diff `id`", "git diff\nrm x", "cd b && rm -rf .", "echo 'a; rm -rf x'",
                'echo "$(rm -rf x)"', 'echo "`rm -rf x`"', "echo 'open", "a 2>&1", "a &> f", "a & rm -rf y",
                "(rm -rf z)", "diff <(rm -rf a) b", "a\nb", "a?b", "echo *", "echo x", "x\\", "git status\n",
                "echo \\; rm -rf x", "rm -rf é", ";".join(["a"] * 70) + ";rm -rf q"]
    calls = [("bash", {"command": c}) for c in commands]
    calls += [("read", {"path": p}) for p in [".env", "a/.env", "src/x", "./src/../secret/k", ".", ""]]
    patch = "*** Begin Patch\n*** Update File: src/a\n@@\n-x\n+y\n*** Add File: secret/b\n+z\n*** End Patch"
    moved = "*** Begin Patch\n*** Update File: src/a\n*** Move to: secret/c\n*** End Patch"
    calls += [("patch", {"patch": patch}), ("patch", {"input": moved}), ("patch", {"patch": "junk"}),
              ("edit", {"path": "src/q"}), ("edit", {}), ("ls", {}), ("mcp__gh__list", {}),
              ("web_fetch", {"url": " HTTPS://u:p@A.Example:0/x?q=1#f "}), ("web_fetch", {"url": "https://a.example:99999/"}),
              ("web_search", {"query": "rust   async\n x"})]
    out = []
    for table in rule_sets:
        rules = permissions.parse_rules(table)[0]
        for tool, args in calls:
            for agent in (False, True):
                if agent and "allow" in table.values():
                    continue
                v = permissions.decide(tool, args, workspace, [] if agent else rules, rules if agent else [])
                out.append([list(table.items()), tool, args, agent, v and [v.action, v.rule, v.source]])
    return {"workspace": workspace, "cases": out}


FRONT = [
    "description: d", "description: ' d '\nmode: subagent\ncolor: '#7aa2f7'\nmodel: a/b\neffort: high",
    "description: d\ntools: [read, bash]\ncontrol: [session, fork]\ndelegates: [quick]\nsteps: 20",
    'description: d\npermission: {"bash(git push*)": deny, web_fetch: ask}',
    "description: d\ntools:\n  - read\nsteps: 0x10", "description: yes", "description: d\nmode: nope",
    "description: d\nsteps: 501", "description: d\nsteps: '3'", "description: d\ncolor: '#12345'",
    "description: d\nunknown: 1\nzz: 2", "description: d\ncontrol: [nope]", "description: d\ncontrol: false",
    "description: d\npermission: {bash: allow}", "description: d\npermission: [bash]", "description: d\ntools: read",
    "description: d\nmodel: 3", "- a", "", "description: >\n  folded\n  text",
]


def agent_cases():
    folder = Path(tempfile.mkdtemp())
    out = []
    texts = [f"---\n{front}\n---\nBody\n" for front in FRONT] + ["no front", "---\ndescription: d\n---\n \n"]
    for text in texts:
        path = folder / "x.md"
        path.write_text(text)
        case = {"text": text}
        try:
            a = agents.parse(path, "project")
            case["agent"] = [a.description, a.prompt, a.mode, a.model, a.effort, a.tools and list(a.tools),
                             list(a.control), a.steps, [list(p) for p in a.permission], a.color,
                             a.delegates and list(a.delegates)]
        except ValueError as exc:
            case["error"] = str(exc)
        out.append(case)
    return out


for name, data in [("config", config_cases()), ("permissions", permission_cases()), ("agents", agent_cases())]:
    (HERE / f"{name}.json").write_text(json.dumps(data, ensure_ascii=False, indent=0) + "\n")
