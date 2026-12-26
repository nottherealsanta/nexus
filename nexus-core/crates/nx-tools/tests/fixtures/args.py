"""Wrong and missing arguments for every tool, run through the real Python.

Run: `cd nexus-core && NEXUS10_HOME=$(mktemp -d) uv run python crates/nx-tools/tests/fixtures/args.py`.
"""
import asyncio
import json
import os
import tempfile
from pathlib import Path

from nexus import skills
from nexus.config import ConfigFile
from nexus.kernels import Kernels
from nexus.tools import DEFAULT_TOOLS, ToolContext, ToolError, firecrawl
from nexus.tools.bash import read_job

HERE = Path(__file__).parent
TOOLS = {tool.spec.name: tool for tool in DEFAULT_TOOLS}
MTIME = 1_700_000_000
VALUES = [None, True, False, 0, 1, -1, 1.5, 2.0, 100_000, "", "1", " 2 ", "+2", "1_0", "no", "abc", [], ["a"], [1], {}, {"a": 1}]

FILES = {"a.txt": "alpha\nbeta\nalpha\n", ".hidden/h.txt": "alpha\n", "sub/b.py": "x = 1\n",
         "skill/SKILL.md": "---\nname: skill\ndescription: d\n---\nBody\n", "skill/references/r.md": "ref\n"}

# tool -> (a valid call, every other key worth trying)
BASES = {
    "read": ({"path": "a.txt"}, ["offset", "limit", "max_dim", "bogus"]),
    "write": ({"path": "new.txt", "content": "x\n"}, ["file_text", "bogus"]),
    "edit": ({"path": "a.txt", "old_string": "beta", "new_string": "BETA"},
             ["replace_all", "version", "lines", "edits", "new_str", "patch", "bogus"]),
    "patch": ({"patch": "*** Begin Patch\n*** Add File: n.txt\n+x\n*** End Patch"}, ["bogus"]),
    "grep": ({"pattern": "alpha"},
             ["path", "glob", "regex", "case_insensitive", "include_hidden", "max_matches", "output", "bogus"]),
    "glob": ({"pattern": "**/*.txt"}, ["path", "include_hidden", "bogus"]),
    "bash": ({"command": "echo hi"}, ["background", "capture", "timeout", "timeout_s", "bogus"]),
    "web_search": ({"query": "x"}, ["limit", "page", "bogus"]),
    "web_fetch": ({"url": "http://127.0.0.1:1/x"}, ["offset", "limit", "timeout_s", "bogus"]),
    "firecrawl": ({"action": "scrape", "url": "https://example.com/"},
                  ["offset", "limit", "full_page", "search", "max_depth", "include_paths", "exclude_paths",
                   "entire_domain", "bogus"]),
    "bash_output": ({}, ["offset", "limit", "wait", "timeout_s", "capture"]),
    "code": ({"code": ""}, ["kernel_id", "timeout_s"]),
    "skill": ({"name": "skill"}, ["resource"]),
}

NESTED = [
    ("edit", {"path": "a.txt", "edits": [{"old_string": "beta", "new_string": "B"}]}, "edits",
     ["old_string", "new_string", "replace_all", "new_str", "bogus"]),
    ("edit", {"path": "a.txt", "version": "VERSION", "lines": [{"start": 1, "end": 1, "text": "z"}]}, "lines",
     ["start", "end", "text", "bogus"]),
]

FIRECRAWL_ACTIONS = [{"action": "map", "url": "https://example.com/"}, {"action": "crawl", "url": "https://example.com/"}]


def variants(base, keys):
    yield base
    for key in [*base, *[k for k in keys if k not in base]]:
        if key in base:
            yield {k: v for k, v in base.items() if k != key}
        for value in VALUES:
            yield {**base, key: value}


def cases():
    for name, (base, keys) in BASES.items():
        for args in variants(base, keys):
            # The daemon validates the skill tool's arguments; `invoke` takes a string or nothing.
            if name != "skill" or isinstance(args.get("resource"), str | None) and args.get("name") == "skill":
                yield name, args
    for name, base, field, keys in NESTED:
        for item in variants(base[field][0], keys):
            yield name, {**base, field: [item]}
    for base in FIRECRAWL_ACTIONS:
        for args in variants(base, ["search", "limit", "max_depth", "include_paths", "exclude_paths", "entire_domain"]):
            yield "firecrawl", args


class Job:
    """A finished job, as the registry hands it to `read_job`."""
    id, root, session_id, command, directory = "job_1", "s", "s", "true", "/"
    exit_code, error, hidden, pipestatus, status = 0, None, "", "0", "done"
    output, size, dropped, started, finished = "hello\n", 6, 0, 0.0, 1.0

    timeout, process = None, None

    def __init__(self):
        self.cursors = {}

    def json(self, *, output=True):
        return {"duration_s": 1.0}

    async def wait(self, offset, seconds):
        return


def workspace(root):
    for name, text in FILES.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    for path in [*root.rglob("*"), root]:
        os.utime(path, (MTIME, MTIME))


async def one(name, args, kernels):
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder).resolve()
        workspace(root)
        ctx = ToolContext(root)
        sent = json.loads(json.dumps(args))
        for item in sent.get("lines", []) if isinstance(sent.get("lines"), list) else []:
            if sent.get("version") == "VERSION":
                import hashlib
                sent["version"] = hashlib.sha256((root / "a.txt").read_bytes()).hexdigest()[:6]
        try:
            if name == "bash_output":
                out = await read_job(Job(), sent, ctx, reader=None)
            elif name == "code":
                async def approve(*_):
                    return True
                out = await kernels.run(sent, root="s", caller="s", ctx=ctx, tools=[], approve=approve,
                                        publish=lambda *_: None)
            elif name == "skill":
                record = {"name": "skill", "path": str(root / "skill/SKILL.md"), "sha256": "", "scope": "project",
                          "directory": str(root / "skill")}
                try:
                    out = skills.invoke(record, sent.get("resource"))
                except (OSError, ValueError) as exc:  # the daemon's skill tool adds the name
                    raise ToolError(str(exc)) from exc
            else:
                out = await TOOLS[name].run(sent, ctx)
            result = {"ok": str(out)}
        except ToolError as exc:
            result = {"err": str(exc)}
        except (OSError, ValueError, TypeError, KeyError, UnicodeError) as exc:
            result = {"err": f"{type(exc).__name__}: {exc}"}
        except Exception as exc:  # noqa: BLE001 - the Python turn would fail here
            result = {"crash": type(exc).__name__}
        text = json.dumps(result).replace(json.dumps(str(root))[1:-1], "W")
        return {"tool": name, "args": args, **json.loads(text)}


async def fake_request(self, method, path, body=None, timeout=None):
    url = (body or {}).get("url", "")
    return 200, {"success": True, "data": {"markdown": "# Fake " + url, "metadata": {"statusCode": 200}}}


async def main():
    firecrawl.firecrawl.Server.request = fake_request
    real = ConfigFile.read

    def read(self):
        data = real(self)
        data["values"]["web"]["search_url"] = "http://127.0.0.1:1/search"
        return data
    ConfigFile.read = read
    kernels = Kernels()
    lines = [json.dumps(await one(name, args, kernels)) for name, args in cases()]
    (HERE / "args.jsonl").write_text("\n".join(lines) + "\n")
    print(len(lines), "cases,", sum('"crash"' in line for line in lines), "crash in Python")


asyncio.run(main())
