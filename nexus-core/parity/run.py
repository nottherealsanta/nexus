"""record | check | accept | home. Run with the nexus-core environment: `uv run python parity/run.py check --core python`."""
from __future__ import annotations

import argparse
import difflib
import json
import sys
import tempfile
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from harness import HERE, normalize_machine, run_scenario
from scenarios import SCENARIOS

GOLDEN = HERE / "golden"
ACCEPTED = HERE / "accepted"
TEXTS = ACCEPTED / "texts.json"
REACHED = HERE / "reached.json"


def readable(value, indent: str = "") -> list[str]:
    """JSON lines with key order kept and long strings broken at newlines, so a diff points at the change."""
    text = json.dumps(value, indent=1, ensure_ascii=False)
    lines: list[str] = []
    for line in text.split("\n"):
        while len(line) > 200:
            cut = line.find("\\n", 80)
            cut = cut + 2 if 0 <= cut <= 200 else 200
            lines.append(line[:cut])
            line = "    ⏎ " + line[cut:]
        lines.append(line)
    return lines


def render(document: dict) -> str:
    return "\n".join(readable(document)) + "\n"


def substituted(golden: str, texts: list[dict], used: list[int]) -> str:
    """The golden text with `accepted/texts.json` applied, also where it sits in JSON held inside a string."""
    value = json.loads(golden.replace("\n    ⏎ ", ""))
    assert render(value) == golden, "the golden file cannot be read back exactly"
    text = json.dumps(value, ensure_ascii=False)
    for index, entry in enumerate(texts):
        old, new = entry["old"], entry["new"]
        for _ in range(3):  # as written, then inside one and two JSON strings
            used[index] += text.count(old)
            text = text.replace(old, new)
            escaped = json.dumps(old, ensure_ascii=False)[1:-1]
            if escaped == old:
                break
            old, new = escaped, json.dumps(new, ensure_ascii=False)[1:-1]
    return render(normalize_machine(json.loads(text)))


def normalized_golden(golden: str) -> str:
    value = json.loads(golden.replace("\n    ⏎ ", ""))
    assert render(value) == golden, "the golden file cannot be read back exactly"
    return render(normalize_machine(value))


def difference(old: str, new: str) -> str:
    """What `accepted/<name>.diff` stores: what the texts do not explain, with nothing about this machine in it."""
    lines = difflib.unified_diff(old.splitlines(), new.splitlines(), "golden+texts", "rust", lineterm="", n=0)
    return "".join(f"{line}\n" for line in lines)


def one(name: str, command: str) -> tuple[str, str | None, list, str | None]:
    try:
        document, hits = run_scenario(name, SCENARIOS[name], command)
        return name, render(document), hits, None
    except Exception:  # noqa: BLE001 - reported per scenario
        return name, None, [], traceback.format_exc()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["record", "check", "accept", "home", "list"])
    parser.add_argument("names", nargs="*", help="scenario names (default: all); for `home`, the directory to create")
    parser.add_argument("--core", default="python", help='"python" or "<binary> serve"')
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--lines", type=int, default=60, help="diff lines shown per scenario")
    args = parser.parse_args()
    if args.action == "list":
        print("\n".join(SCENARIOS))
        return 0
    if args.action == "home":
        root = Path(args.names[0] if args.names else tempfile.mkdtemp(prefix="nxp-home-", dir="/tmp")).resolve()
        if root.exists() and any(root.iterdir()):
            parser.error(f"{root} is not empty")
        root.mkdir(parents=True, exist_ok=True)
        run_scenario("home", populate, args.core, keep=root)
        (root / "home" / "daemon.json").unlink(missing_ok=True)
        print(f"home: {root / 'home'}\nworkspace: {root / 'work'}")
        return 0
    names = args.names or list(SCENARIOS)
    if unknown := [n for n in names if n not in SCENARIOS]:
        parser.error(f"unknown scenarios: {', '.join(unknown)}")
    if args.action == "record" and args.core != "python":
        parser.error("golden files are recorded from the Python Core")
    if args.action == "accept" and args.core == "python":
        parser.error("the Python Core is the recording; it has no accepted differences")
    started, failed, reached = time.time(), [], {}
    GOLDEN.mkdir(exist_ok=True)
    ACCEPTED.mkdir(exist_ok=True)
    texts = json.loads(TEXTS.read_text()) if args.core != "python" and TEXTS.exists() else []
    used = [0] * len(texts)
    with ThreadPoolExecutor(args.jobs) as pool:
        for name, text, hits, error in pool.map(lambda n: one(n, args.core), names):
            reached[name] = sorted({f"{m} {p}" for m, p in hits})
            golden = GOLDEN / f"{name}.json"
            accepted = ACCEPTED / f"{name}.diff"
            expected = accepted.read_bytes() if args.core != "python" and accepted.exists() else None
            if error:
                failed.append(name)
                print(f"ERROR {name}\n{error}")
            elif args.action == "record":
                golden.write_text(text)
                print(f"recorded {name}")
                continue
            recorded = golden.read_text() if golden.exists() else None
            known = recorded
            if recorded is not None and args.core != "python":
                known = substituted(recorded, texts, used)
            elif recorded is not None:
                known = normalized_golden(recorded)
            if args.action == "accept":
                if known is None:
                    failed.append(name)
                    print(f"ERROR {name}: no golden file")
                elif known != text:
                    accepted.write_bytes(difference(known, text).encode())
                    print(f"accepted {name}")
                else:
                    accepted.unlink(missing_ok=True)
                    print(f"ok {name}")
            elif expected and known is not None and expected == difference(known, text).encode():
                print(f"ok {name} (accepted difference)")
            elif known == text and expected is not None:
                failed.append(name)
                print(f"STALE {name}: nothing differs beyond accepted/texts.json, so accepted/{name}.diff must be removed")
            elif known != text:
                failed.append(name)
                old = known.splitlines() if known is not None else []
                diff = list(difflib.unified_diff(old, text.splitlines(), "golden", args.core, lineterm="", n=3))
                (Path(tempfile.gettempdir()) / f"parity-{name}.json").write_text(text)
                note = f"; not the difference in accepted/{name}.diff" if expected is not None else ""
                print(f"DIFF {name} ({len(diff)} lines; actual output in {tempfile.gettempdir()}/parity-{name}.json{note})")
                print("\n".join(line[:240] for line in diff[: args.lines]))
            else:
                print(f"ok {name}")
    unused = [entry["reason"] for entry, count in zip(texts, used) if not count] if not args.names else []
    for reason in unused:
        print(f"STALE accepted/texts.json: never used: {reason}")
    if not args.names and args.core != "python" and args.action in ("check", "accept"):
        for orphan in sorted(set(ACCEPTED.glob("*.diff")) - {ACCEPTED / f"{n}.diff" for n in names}):
            if args.action == "accept":
                orphan.unlink()
            else:
                failed.append(orphan.stem)
                print(f"STALE {orphan.stem}: accepted/{orphan.name} has no scenario")
    if not args.names:
        REACHED.write_text(json.dumps(reached, indent=1) + "\n")
        if args.action == "record":
            for stale in set(GOLDEN.glob("*.json")) - {GOLDEN / f"{n}.json" for n in names}:
                stale.unlink()
    print(f"{len(names) - len(failed)}/{len(names)} passed in {time.time() - started:.1f}s" + (f"; failed: {' '.join(failed)}" if failed else "")
          + (f"; {len(unused)} unused accepted text(s)" if unused else ""))
    return 1 if failed or unused else 0


def populate(c) -> None:
    """Sessions of every shape, config, MCP, automations and a Manager episode, left on disk."""
    for name in ("turn_responses", "turn_chat", "turn_messages", "tools_responses", "approvals", "children", "fork_handoff", "manager"):
        SCENARIOS[name](c)


if __name__ == "__main__":
    sys.exit(main())
