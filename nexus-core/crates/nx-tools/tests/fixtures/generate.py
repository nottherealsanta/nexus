"""Fixtures from the real Python. Run: `cd nexus-core && uv run python crates/nx-tools/tests/fixtures/generate.py`.

The Rust Core differs on purpose; keep these when regenerating (`src/specs.json`, `specs.jsonl`, and `args.jsonl`
from `args.py`): grep's `context` property and the description sentence about it, `context` in grep's accepted keys,
"(`grep` with `context` also shows the lines around each match)" in the bash description, and the bash_output
`until`/`until_text` properties and their descriptions in bash and bash_output.
"""
import asyncio
import json
import random
import tempfile
from pathlib import Path

from nexus import skills
from nexus.tools import BASH_JOB_TOOLS, DEFAULT_TOOLS, ToolContext, ToolError
from nexus.tools.edit import TOOL as EDIT
from nexus.tools.output_filter import filter_build_output
from nexus.tools.patch import TOOL as PATCH
from nexus.tools._html_markdown import html_to_markdown

HERE = Path(__file__).parent
CRATE = HERE.parent.parent


def specs():
    tools = [*DEFAULT_TOOLS, *BASH_JOB_TOOLS]
    items = [{"name": t.spec.name, "description": t.spec.description, "parameters": t.spec.parameters} for t in tools]
    (CRATE / "src" / "specs.json").write_text(json.dumps(items, ensure_ascii=False, indent=1) + "\n")
    lines = [json.dumps(item, ensure_ascii=False) for item in items]
    index = {"demo": {"description": "Do the demo — café."}, "other": {"description": "Second."}}
    lines.append(json.dumps(skills.definition(index), ensure_ascii=False))
    lines.append(json.dumps(skills.definition({}), ensure_ascii=False))
    (HERE / "specs.jsonl").write_text("\n".join(lines) + "\n")


WORDS = ["alpha", "beta", "gamma", "  indented", "\ttab", "“quoted”", '"quoted"', "it’s", "it's", "a—b", "a-b", "é🎉", "", "x = 1", "}"]


def text(rng):
    eol = rng.choice(["\n", "\n", "\r\n"])
    lines = [rng.choice(WORDS) + rng.choice(["", "", "  ", "\t"]) for _ in range(rng.randint(1, 9))]
    out = eol.join(lines) + rng.choice([eol, eol, ""])
    if rng.random() < 0.1:
        out = out.replace(eol, "\r\n", 1)
    return out


def mangle(rng, piece):
    for a, b in rng.sample([("“", '"'), ("”", '"'), ("’", "'"), ("—", "-"), ("\r\n", "\n"), ("  \n", "\n"), ("\t\n", "\n"),
                            ('"', "“"), ("'", "’"), ("a", "A")], 3):
        if rng.random() < 0.6:
            piece = piece.replace(a, b)
    return piece


def piece(rng, source):
    if rng.random() < 0.08:
        return rng.choice(["missing", "zzz\nqqq", " ", "\n"])
    lines = source.splitlines(keepends=True)
    i = rng.randrange(len(lines))
    got = "".join(lines[i:i + rng.randint(1, 3)])
    if rng.random() < 0.3:
        got = got[rng.randrange(len(got)):] or got
    return mangle(rng, got) if rng.random() < 0.6 else got


async def run_case(tool, args, source):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "f.txt"
        path.write_bytes(source.encode())
        try:
            out = await tool.run(args, ToolContext(Path(directory)))
            result = {"ok": str(out), "diff": getattr(out, "diff", None)}
        except ToolError as exc:
            result = {"err": str(exc)}
        after = path.read_bytes().decode() if path.exists() else None
        result = json.loads(json.dumps(result).replace(json.dumps(str(path.resolve()))[1:-1], "f.txt"))
        return {"tool": tool.spec.name, "source": source, "args": args, "after": after, **result}


async def matching():
    rng = random.Random(26)
    cases = []
    for _ in range(320):
        source = text(rng)
        new = rng.choice(["new", "n1\nn2", "“x”", "", "n\r\nm\n"])
        kind = rng.random()
        if kind < 0.45:
            args = {"path": "f.txt", "old_string": piece(rng, source), "new_string": new}
            if rng.random() < 0.3:
                args["replace_all"] = True
        elif kind < 0.6:
            args = {"path": "f.txt", "edits": [{"old_string": piece(rng, source), "new_string": new},
                                              {"old_string": piece(rng, source), "new_string": "z"}]}
        else:
            import hashlib
            total = len(source.splitlines())
            ranges = []
            for _ in range(rng.choice([1, 1, 2, 3])):
                start = rng.randint(1, total + 1)
                ranges.append({"start": start, "end": rng.randint(start - 1, min(total, start + 2)), "text": new})
            version = hashlib.sha256(source.encode()).hexdigest()[:6] if rng.random() < 0.85 else "000000"
            args = {"path": "f.txt", "version": version, "lines": ranges}
        cases.append(await run_case(EDIT, args, source))
    for _ in range(200):
        source = text(rng)
        lines = source.replace("\r\n", "\n").split("\n")
        body = []
        for _ in range(rng.choice([1, 1, 2])):
            i = rng.randrange(len(lines))
            old = lines[i:i + rng.randint(1, 3)]
            if rng.random() < 0.3:
                old = [o.strip() for o in old]
            if rng.random() < 0.1:
                old = ["nothing like this"]
            anchor = rng.choice(["@@", "@@", "@@ " + rng.choice(lines).strip()])
            body += [anchor, " " + old[0], *["-" + o for o in old[1:]], "+" + rng.choice(["added", "é"])]
            if rng.random() < 0.15:
                body.append("*** End of File")
        section = rng.choices(["*** Update File: f.txt", "*** Delete File: f.txt", "*** Add File: f.txt"], [8, 1, 1])[0]
        if section.startswith("*** Delete"):
            body = []
        elif section.startswith("*** Add"):
            body = ["+new"] if rng.random() < 0.8 else ["bad line"]
        patch = "\n".join(["*** Begin Patch", section, *body, "*** End Patch"])
        cases.append(await run_case(PATCH, {"patch": patch}, source))
    (HERE / "matching.jsonl").write_text("".join(json.dumps(c) + "\n" for c in cases))


def pure():
    body = "".join(f"line {i} ok\n" for i in range(400))
    outputs = []
    for command in ["cargo test", "cd a && uv run pytest -q", "ls", "FOO=1 npx --yes vitest", "scripts/nexus check", "make 2>&1 | tail"]:
        for text_ in [body, body.replace("line 100 ok", "error: boom").replace("line 300 ok", "test result: FAILED"), "error: short"]:
            outputs.append({"command": command, "text": text_, "out": filter_build_output(command, text_)})
    pages = [
        "<html><head><title>T &amp; U</title></head><body><h1>Hi</h1><p>a <b>bold</b> <a href='/x y'>link</a></p>"
        "<nav>no</nav><ul><li>one<ul><li>two</li></ul></li><li><p>three</p></li></ul><pre>a\n  `b`</pre></body></html>",
        "<table><tr><th>a|b</th><th>c</th></tr><tr><td>1</td></tr></table><blockquote><p>q</p><p>r</p></blockquote><hr/>",
        "<div hidden>x</div><div style='display: none'>y</div><p>z<br>w &nbsp;&copy 2 < 3</p><ol start=4><li>f</li></ol>",
        "<!DOCTYPE html><!-- c --><script>if (a<b) '</p>'</script><style>p{}</style><p><code>x`y</code> <em>e</em> <del>d</del>",
        "<p>unclosed <span>span</p></div> tail <img src=a> <a href='javascript:1'>js</a>",
    ]
    html = [{"html": page, "out": list(html_to_markdown(page, "https://example.com/a/b"))} for page in pages]
    (HERE / "pure.json").write_text(json.dumps({"filter": outputs, "html": html}, ensure_ascii=False) + "\n")


specs()
asyncio.run(matching())
pure()
