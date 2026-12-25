"""Which checks (tests, linters, type checks, builds) really ran, how they ended, and on which code.

This is turn metadata like duration and cost: it is shown to the user and never enters the model's context.
The rule throughout is to claim no more than is known. A result is `passed` only when exit status 0 can only
mean the check succeeded, `failed` only when a nonzero status can only come from a check, and `unclear`
otherwise. Command output is never read to decide.
"""
from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import os
import re
import stat
import subprocess
import time
import tomllib
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from .store import new_id
from .tools.base import clip

log = logging.getLogger(__name__)

FINGERPRINT_S = 1.0  # a working tree that takes longer than this to describe has no fingerprint
CACHE_S = 1.0  # rollups of one directory within this share a fingerprint
EVENT_S = 5.0  # how often watched sessions are looked at for later changes (staleness, late jobs)
MAX_WATCHED = 16
MAX_COMMAND = 2000
MAX_CONFIG_BYTES = 64 * 1024
MAX_PARSED = 20_000  # characters of a command that are parsed
EDIT_TOOLS = ("edit", "write", "patch")


# --- Parsing a command -------------------------------------------------------------------------------------------


@dataclass
class Simple:
    words: list[str]
    op: str = ""  # the operator after it: "&&", "||", ";", "|", "&" or "" (end)
    depth: int = 0  # subshell depth, so a `cd` inside parentheses does not outlive them


def parse(command: str) -> tuple[list[Simple], bool]:
    """Split into simple commands. The flag is true when the text holds something this lexer does not follow
    (a function definition, an unterminated quote), so an exit status of 0 proves nothing."""
    out: list[Simple] = []
    words: list[str] = []
    word: list[str] | None = None
    heredocs: list[str] = []
    odd = len(command) > MAX_PARSED
    text = command[:MAX_PARSED].replace("\\\n", "")
    i, n, depth = 0, len(text), 0
    skip = ""  # "redirect" | "heredoc": the next word is not an argument

    def end_word() -> None:
        nonlocal word, skip
        if word is None:
            return
        value = "".join(word)
        word = None
        if skip == "heredoc":
            heredocs.append(value)
        elif not skip:
            words.append(value)
        skip = ""

    def end(op: str) -> None:
        end_word()
        if words:
            out.append(Simple(words.copy(), op, depth))
            words.clear()
        elif out and op and (not out[-1].op or (out[-1].op == ";" and op != ";")):
            out[-1].op = op  # `(a) || b`: the operator after a group belongs to its last command

    while i < n:
        char = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if char in "'\"`":
            j = i + 1
            while j < n and text[j] != char:
                j += 2 if text[j] == "\\" and char != "'" else 1
            odd = odd or j >= n
            word = word or []
            word.append(text[i + 1:j] if char != "`" else "$()")
            i = j + 1
        elif char == "\\":
            word = word or []
            word.append(nxt)
            i += 2
        elif char == "$" and nxt == "(":
            level, j = 0, i + 1
            while j < n:
                level += {"(": 1, ")": -1}.get(text[j], 0)
                if not level:
                    break
                j += 1
            word = word or []
            word.append("$()")
            i = j + 1
        elif char == "#" and word is None:
            while i < n and text[i] != "\n":
                i += 1
        elif char in " \t\r":
            end_word()
            i += 1
        elif char == "\n":
            end(";")
            i += 1
            while heredocs:  # their bodies are data, not commands
                marker = heredocs.pop(0)
                while i < n:
                    j = text.find("\n", i)
                    j = n if j < 0 else j
                    line, i = text[i:j], j + 1
                    if line.strip() == marker:
                        break
        elif char in "<>" or (char == "&" and nxt == ">"):
            if word is not None and "".join(word).isdigit():
                word = None
            end_word()
            match = re.compile(r"<<<|<<-?|&>>?|>>|>&|<&|>\||<>|[<>]").match(text, i)
            assert match is not None
            i = match.end()
            skip = "heredoc" if match[0] in ("<<", "<<-") else "redirect"
        elif char in ";&|":
            op = text[i:i + 2] if text[i:i + 2] in ("&&", "||", "|&", ";;") else char
            end({"|&": "|", ";;": ";"}.get(op, op))
            i += len(op)
        elif char == "(":
            if word is not None or words:
                odd = True  # a function definition or an array
            end("")
            depth += 1
            i += 1
        elif char == ")":
            end("")
            odd = odd or not depth  # a `case` pattern, or something else this lexer does not follow
            depth = max(0, depth - 1)
            i += 1
        else:
            word = word or []
            word.append(char)
            i += 1
    end("")
    return out, odd


# --- Recognising a check -----------------------------------------------------------------------------------------

_ASSIGNMENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
_DURATION = re.compile(r"^\d+(\.\d+)?[smhd]?$")
_CONTROL = {"if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac", "select", "function"}
_UV_VALUE = {"--extra", "--with", "--project", "--directory", "--group", "--python", "-p", "--package", "--env-file"}
_NOT_A_RUN = {"--help", "-h", "--version", "-V", "--collect-only", "--co", "--fixtures", "--init", "--showConfig",
              "--list", "--dry-run"}
_SCRIPT = re.compile(r"^(test|lint|build|check|typecheck|type-check)(:[\w.:-]+)?$")


@dataclass
class Check:
    kind: str
    name: str
    directory: str | None  # None: the command moved somewhere that cannot be worked out
    index: int
    targets: list[str] = field(default_factory=list)  # what narrows it: paths, filters, packages
    widen: list[str] = field(default_factory=list)  # what makes it cover or demand more
    scope: str | None = None  # "all" | "part" | None (unknown)


@dataclass
class Found:
    commands: list[Simple]
    checks: list[Check]
    odd: bool
    missing_directory: bool = False
    negated: bool = False
    others: set[int] = field(default_factory=set)  # commands whose failure would also make the status nonzero


def _strip(words: list[str]) -> tuple[list[str], str | None, bool]:
    """Look through wrappers. Returns the real command, a directory a wrapper moves to, and `!`."""
    i, moved, negated = 0, None, False
    n = len(words)

    def options(value_options: set[str]) -> None:
        nonlocal i, moved
        while i < n and words[i].startswith("-"):
            flag = words[i]
            if flag in value_options and i + 1 < n:
                if flag == "--directory":
                    moved = words[i + 1]
                i += 1
            i += 1

    while i < n:
        word = words[i]
        following = words[i + 1] if i + 1 < n else ""
        if _ASSIGNMENT.match(word) or word in _CONTROL - {"for", "case", "select", "function"} or word in ("{", "}"):
            i += 1
        elif word == "!":
            negated = True
            i += 1
        elif word in ("env", "nohup", "command", "exec", "time", "nice", "stdbuf", "caffeinate"):
            if word == "command" and following in ("-v", "-V"):
                break
            i += 1
            options({"-n", "-u"})
        elif word in ("timeout", "gtimeout"):
            i += 1
            options({"-k", "-s", "--signal", "--kill-after"})
            if i < n and _DURATION.match(words[i]):
                i += 1
        elif word == "rustup" and following == "run":
            i += 2
            options(set())
            i += 1  # the toolchain
        elif word in ("uv", "poetry") and following == "run":
            i += 2
            options(_UV_VALUE)
        elif word in ("npx", "bunx") or (word == "pnpm" and following == "exec"):
            i += 2 if word == "pnpm" else 1
            options({"-p", "--package"})
        else:
            break
    return words[i:], moved, negated


def recognize_words(words: list[str]) -> tuple[str, str, str | None] | None:
    """`(kind, short name, directory option)` for one unwrapped simple command, or None."""
    if not words:
        return None
    base = words[0].rsplit("/", 1)[-1]
    args = words[1:]
    moved = None
    if _NOT_A_RUN & set(args):
        return None
    if re.fullmatch(r"python(\d(\.\d+)?)?", base):
        while args and args[0] in ("-u", "-B", "-I", "-O", "-E"):
            args = args[1:]
        if len(args) < 2 or args[0] != "-m" or args[1] not in ("pytest", "unittest", "mypy", "ruff", "pyright"):
            return None
        base, args = args[1], args[2:]
    first = args[0] if args else ""
    if base in ("pytest", "py.test"):
        return "test", "pytest", None
    if base == "unittest":
        return "test", "unittest", None
    if base in ("vitest", "jest"):
        return None if first in ("list", "init") else ("test", base, None)
    if base == "tsc":
        return None if {"-v", "-w", "--watch"} & set(args) else ("types", "tsc", None)
    if base in ("mypy", "pyright"):
        return "types", base, None
    if base == "ty":
        return ("types", "ty", None) if first == "check" else None
    if base == "eslint":
        return "lint", "eslint", None
    if base == "ruff":
        if first == "check" and "--show-settings" not in args:
            return "lint", "ruff", None
        return ("lint", "ruff format", None) if first == "format" and "--check" in args else None
    if base == "cargo":
        i = 0
        while i < len(args) and (args[i].startswith(("+", "-"))):
            if args[i] == "--manifest-path" and i + 1 < len(args):
                moved = os.path.dirname(args[i + 1]) or "."
            i += 2 if args[i] in ("--manifest-path", "--config", "--color", "-Z", "-C") else 1
        sub, rest = (args[i], args[i + 1:]) if i < len(args) else ("", [])
        if "--manifest-path" in rest[:-1]:
            moved = os.path.dirname(rest[rest.index("--manifest-path") + 1]) or "."
        if sub == "nextest":
            return ("test", "cargo test", moved) if rest[:1] == ["run"] else None
        if sub == "fmt":
            return ("lint", "cargo fmt", moved) if "--check" in rest else None
        if sub == "test" and "--no-run" in rest:
            return "build", "cargo build", moved
        kind = {"test": "test", "check": "types", "clippy": "lint", "build": "build"}.get(sub)
        return (kind, f"cargo {sub}", moved) if kind else None
    if base in ("npm", "pnpm", "yarn", "bun"):
        i = 0
        while i < len(args) and args[i].startswith("-"):
            if args[i] in ("--prefix", "-C", "--dir", "--cwd") and i + 1 < len(args):
                moved = args[i + 1]
                i += 1
            elif args[i] in ("--filter", "-w", "--workspace") and i + 1 < len(args):
                i += 1
            i += 1
        rest = args[i:]
        ran = rest[:1] in (["run"], ["run-script"])
        rest = rest[1:] if ran else rest
        script = rest[0] if rest else ""
        if script == "t" and base == "npm" and not ran:
            script = "test"
        if not _SCRIPT.match(script) or (base == "bun" and not ran and script != "test"):
            return None
        root = script.split(":")[0]
        kind = {"test": "test", "lint": "lint", "build": "build"}.get(root, "types" if "type" in root else "test")
        return kind, f"{base} {script}", moved
    if base == "go":
        kind = {"test": "test", "vet": "lint", "build": "build"}.get(first)
        return (kind, f"go {first}", None) if kind else None
    if base == "swift":
        kind = {"test": "test", "build": "build"}.get(first)
        return (kind, f"swift {first}", None) if kind else None
    if base in ("make", "just"):
        if {"-n", "-q"} & set(args):
            return None
        targets = []
        i = 0
        while i < len(args):
            if args[i] in ("-C", "--directory") and i + 1 < len(args):
                moved, i = args[i + 1], i + 2
                continue
            if not args[i].startswith("-") and "=" not in args[i]:
                targets.append(args[i])
            i += 1
        for target in targets:
            if match := re.fullmatch(r"(test|check|lint)([-_:][\w-]+)?", target):
                kind = "lint" if match[1] == "lint" else "test"
                return kind, f"{base} {target}", moved
        return None
    if base == "nexus" and first == "check":
        return "test", "nexus check", None
    if base == "node" and "--test" in args:
        return "test", "node --test", None
    return None


_NOISE = {"--", "-q", "-qq", "-v", "-vv", "-s", "-x", "--quiet", "--verbose", "--no-header", "--nocapture",
          "--locked", "--frozen", "--offline", "--release", "--no-fail-fast", "--fail-fast", "--noEmit", "--check"}
_NOISE_VALUE = {"--tb", "-j", "--jobs", "--color", "--config", "--message-format", "--durations", "--maxfail",
                "--timeout", "--target-dir", "--manifest-path"}
_WIDEN = {"--all-targets", "--workspace", "--all", "--all-features", "--strict", "./..."}


def narrowing(kind: str, name: str, words: list[str]) -> tuple[list[str], list[str], str | None]:
    """`(targets, widen, scope)` of a recognised command. An unknown flag counts as narrowing."""
    tool, last = name.split()[0], name.split()[-1]
    bases = [word.rsplit("/", 1)[-1] for word in words]
    at = next((bases.index(token) for token in (last, tool) if token in bases), 0)
    targets: list[str] = []
    widen: list[str] = []
    args = iter(words[at + 1:])
    for arg in args:
        flag = arg.split("=", 1)[0]
        if flag in _NOISE_VALUE or (tool == "pytest" and flag in ("-n", "-p")):
            if "=" not in arg:
                next(args, None)
        elif arg in ("-D", "-F", "--deny", "--forbid", "--features"):
            widen.append(f"{arg} {next(args, '')}")
        elif arg in _WIDEN or flag == "--features":
            widen.append(arg)
        elif tool == "tsc" and arg in ("-p", "--project"):
            if (value := next(args, ".")) != ".":
                targets.append(f"{arg} {value}")
        elif not (arg in _NOISE or (arg == "." and tool in ("ruff", "eslint", "pytest"))
                  or (arg == "check" and tool in ("ruff", "ty")) or (arg == "run" and tool == "vitest")):
            targets.append(arg)
    if targets:
        scope = "part"
    elif kind == "custom" or tool in ("make", "just", "npm", "pnpm", "yarn", "bun", "nexus", "node") \
            or (tool == "go" and "./..." not in widen):
        scope = None
    else:
        scope = "all"
    return sorted(targets), sorted(widen), scope


def _move(directory: str | None, target: str) -> str | None:
    if directory is None and not os.path.isabs(os.path.expanduser(target)):
        return None
    if "$" in target or "*" in target or target == "-":
        return None
    return os.path.normpath(os.path.join(directory or "/", os.path.expanduser(target)))


def _harmless(words: list[str]) -> bool:
    """Commands whose own failure is not a realistic reason for a nonzero status."""
    if not words or words[0] in ("cd", "export", "echo", "printf", "set", "true", "pwd", "unset", "sleep", "}", "{"):
        return True
    return words[0] in ("source", ".") and len(words) > 1 and words[1].endswith("activate")


def find(command: str, directory: str, listed: dict[str, str] | None = None) -> Found:
    """The checks in `command`. `listed` is the project's `[checks]`: name -> command prefix."""
    commands, odd = parse(command)
    found = Found(commands, [], odd)
    prefixes = [(name, [word for s in parse(prefix)[0][:1] for word in s.words])
                for name, prefix in (listed or {}).items()]
    stack: list[str | None] = []
    here: str | None = directory
    for index, simple in enumerate(commands):
        while len(stack) < simple.depth:
            stack.append(here)
        while len(stack) > simple.depth:
            here = stack.pop()
        words, moved, negated = _strip(simple.words)
        found.negated = found.negated or negated
        if simple.words and simple.words[0] in _CONTROL:
            found.odd = True
        if words and (words[0] in ("trap", "eval", "exit", "return", "break", "continue") or words[:2] == ["set", "+e"]):
            found.odd = True
        if words and words[0] in ("cd", "pushd"):
            target = next((w for w in words[1:] if w != "--" and not w.startswith("-") or w == "-"), "~")
            here = _move(here, target)
            if here is not None and not os.path.isdir(here):
                found.missing_directory = True
            continue
        at = _move(here, moved) if moved else here
        hit, extra = None, []
        for name, prefix in prefixes:
            if prefix and (words[:len(prefix)] == prefix or simple.words[:len(prefix)] == prefix):
                hit = ("custom", name, None)
                words = words if words[:len(prefix)] == prefix else simple.words
                extra = sorted(words[len(prefix):])
                break
        narrowed = (extra, [], "part" if extra else None) if hit else None
        hit = hit or recognize_words(words)
        if hit:
            targets, widen, scope = narrowed or narrowing(hit[0], hit[1], words)
            found.checks.append(Check(hit[0], hit[1], _move(at, hit[2]) if hit[2] else at, index, targets, widen, scope))
        elif not _harmless(words) and not (index and commands[index - 1].op == "|"
                                            and words[0] in ("tail", "head", "cat", "tee")):
            found.others.add(index)
    return found


def _hidden_by(found: Found) -> str | None:
    """Why exit status 0 does not prove that every check in the command succeeded."""
    if found.odd:
        return "shell control flow can hide the check's status"
    if found.negated:
        return "the status is negated with `!`"
    commands = found.commands
    first = found.checks[0].index
    if any(s.op == "||" for s in commands[:first]):
        return "an earlier `||` may have skipped the check"
    pipefail = any(s.words[:1] == ["set"] and "pipefail" in s.words for s in commands[:first])
    last_pipeline = len(commands) - 1
    while last_pipeline and commands[last_pipeline - 1].op == "|":
        last_pipeline -= 1
    for check in found.checks:
        for index in range(check.index, len(commands) - 1):
            op = commands[index].op
            if op in (";", "||", "&"):
                return f"a later `{op}` can hide its status"
            if op != "|":
                continue
            reader = commands[index + 1].words
            if reader[:1] == ["head"] or (reader[:1] and reader[0] in ("grep", "rg", "sed") and any(
                    re.match(r"^-[a-zA-Z]*[qm]|^--(quiet|max-count)|^\d*q$", w) for w in reader[1:])):
                return "its output was cut off by the next command in the pipe"
            if index < last_pipeline and not pipefail:
                return "it ran in an earlier pipeline whose status is not seen"
        if commands[check.index].op == "&":
            return "it was started in the background"
    return None


def _from_codes(found: Found, exit_code: int, codes: list[int]) -> tuple[str, str | None] | None:
    """The result read from the last pipeline's own exit codes, when they are known to be that pipeline's."""
    commands = found.commands
    start = len(commands) - 1
    while start and commands[start - 1].op == "|":
        start -= 1
    if (found.odd or found.negated or (exit_code and found.missing_directory) or len(commands) - start < 2
            or len(codes) != len(commands) - start or any(s.depth for s in commands[start:])
            or any(s.op in ("||", "&") for s in commands)):
        return None
    # After a failure an earlier pipeline may be the last that ran, and have as many stages.
    if exit_code and any(s.op == "|" for s in commands[:start]):
        return None
    last = [check for check in found.checks if check.index >= start]
    if not last or any(commands[i].op != "&&" for check in found.checks if check.index < start
                       for i in range(check.index, start)):
        return None
    bad = [(check, codes[check.index - start]) for check in last if codes[check.index - start]]
    if not bad:
        return "passed", None
    code = bad[0][1]
    if code == 141:
        return "unclear", "its output was cut off by the next command in the pipe"
    if code > 128:
        return "unclear", "killed by a signal"
    if code in (124, 126, 127):
        return "unclear", f"exit code {code}: timed out or could not be run"
    if len(found.checks) > 1:
        return "failed", "one of " + ", ".join(c.name for c in found.checks) + " failed"
    return "failed", None


def judge(found: Found, exit_code: int | None, *, timed_out: bool = False, killed: bool = False,
          hidden: str = "", pipestatus: str = "") -> tuple[str, str | None]:
    """`(result, reason)` from the process facts and the command's shape only."""
    if timed_out:
        return "unclear", "timed out"
    if killed:
        return "unclear", "killed"
    if exit_code is None:
        return "unclear", "no exit code"
    if exit_code < 0 or exit_code > 128:
        return "unclear", "killed by a signal"
    codes = [int(code) for code in pipestatus.split() if code.isdigit()]
    if known := _from_codes(found, exit_code, codes):
        return known
    if exit_code == 0:
        reason = hidden.removeprefix(" · ") or _hidden_by(found)
        return ("unclear", reason) if reason else ("passed", None)
    if exit_code in (124, 126, 127):
        return "unclear", f"exit code {exit_code}: timed out or could not be run"
    if found.missing_directory:
        return "unclear", "a `cd` target is missing, so the check may not have run"
    if found.others or found.odd or found.negated:
        return "unclear", f"exit code {exit_code} may come from another command"
    if len(found.checks) > 1:
        return "failed", "one of " + ", ".join(c.name for c in found.checks) + " failed"
    return "failed", None


# --- Project settings --------------------------------------------------------------------------------------------


def project_checks(project: str) -> dict[str, str]:
    """`[checks]` of `<project>/.nexus/config.toml`: `name = "command prefix"`. Project files are trusted
    configuration, as for project MCP; these entries are only compared with commands, never run."""
    path = Path(project) / ".nexus" / "config.toml"
    try:
        info = path.stat()
        if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_CONFIG_BYTES:
            return {}
        table = tomllib.loads(path.read_text(encoding="utf-8")).get("checks")
    except FileNotFoundError:
        return {}
    except (OSError, ValueError) as exc:
        log.warning("ignoring %s: %s", path, exc)
        return {}
    if not isinstance(table, dict):
        return {}
    return {str(name)[:80]: value for name, value in table.items() if isinstance(value, str) and value.strip()}


# --- The working tree --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Tree:
    commit: str | None
    dirty: bool
    full: str
    tracked: str  # without untracked files, which a check may itself create


def fingerprint(directory: str, deadline: float | None = None) -> Tree | None:
    """HEAD, `git status` and the size and mtime of changed files; None outside a repository or when slow."""
    deadline = deadline or time.monotonic() + FINGERPRINT_S

    def git(*args: str) -> bytes:
        return subprocess.run(["git", "--no-optional-locks", "-C", directory, *args], capture_output=True, check=True,
                              timeout=max(0.001, deadline - time.monotonic())).stdout

    try:
        top = os.fsdecode(git("rev-parse", "--show-toplevel")).rstrip("\n")
        raw = git("status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all").split(b"\0")
        full, tracked = hashlib.sha256(), hashlib.sha256()
        commit, dirty = None, False
        entries = iter(raw)
        for entry in entries:
            if not entry:
                continue
            kind = entry[:1]
            if kind == b"#":
                if entry.startswith(b"# branch.oid "):
                    value = entry[13:].decode()
                    commit = None if value == "(initial)" else value
                    full.update(entry)
                    tracked.update(entry)
                continue
            dirty = True
            fields = {b"1": 8, b"2": 9, b"u": 10}.get(kind, 1)
            parts = entry.split(b" ", fields)
            path = os.path.join(top, os.fsdecode(parts[-1]))
            extra = entry + (next(entries, b"") if kind == b"2" else b"")
            if kind in (b"1", b"2", b"u") and parts[2].startswith(b"S"):
                inner = fingerprint(path, deadline) if os.path.isdir(path) else None
                if inner is None and os.path.isdir(path):
                    return None
                extra += (inner.full if inner else "").encode()
            else:
                try:
                    info = os.lstat(path)
                    extra += f" {info.st_size} {info.st_mtime_ns}".encode()
                except FileNotFoundError:
                    extra += b" gone"
            full.update(extra + b"\0")
            if kind != b"?":
                tracked.update(extra + b"\0")
            if time.monotonic() > deadline:
                return None
        return Tree(commit, dirty, full.hexdigest(), tracked.hexdigest())
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        return None


# --- The record ----------------------------------------------------------------------------------------------------


@dataclass
class Pending:
    """A recognised command that has started. `finish` writes its one row."""
    owner: Checks
    found: Found
    row: dict[str, Any]
    before: Tree | None

    def discard(self) -> None:
        """The command never started."""
        with self.owner.db:
            self.owner.db.execute("delete from check_run where id = ?", (self.row["id"],))

    async def finish(self, exit_code: int | None, **facts: Any) -> None:
        try:
            directory = self.found.checks[0].directory
            after = await asyncio.to_thread(fingerprint, directory) if directory else None
            row = self.judged(exit_code, after, **facts)
            await self.owner._db(lambda: self.save(row))
        except Exception:
            log.exception("could not record a check")

    def abort(self) -> None:
        """The call was cancelled: record it now, without waiting for the working tree."""
        try:
            self.save(self.judged(None, None, killed=True))
        except Exception:
            log.exception("could not record a check")

    def judged(self, exit_code: int | None, after: Tree | None, *, timed_out: bool = False, killed: bool = False,
                hidden: str = "", pipestatus: str = "") -> dict[str, Any]:
        result, reason = judge(self.found, exit_code, timed_out=timed_out, killed=killed, hidden=hidden,
                               pipestatus=pipestatus)
        commit, dirty, print_ = None, None, None
        if after and self.before:
            # Tracked files changed while it ran: it did not necessarily see what is there now.
            seen = self.before if self.before.tracked != after.tracked else after
            commit, dirty, print_ = seen.commit, int(seen.dirty), seen.full
        return self.row | {"finished": time.time(), "result": result, "reason": reason, "commit_oid": commit,
                           "dirty": dirty, "fingerprint": print_,
                           "exit_code": exit_code if exit_code is not None and exit_code >= 0 else None}

    def save(self, row: dict[str, Any]) -> None:
        db = self.owner.db
        with db:
            if db.execute("select 1 from session where id = ?", (row["session_id"],)).fetchone():
                db.execute(f"insert or replace into check_run ({', '.join(row)}) values ({', '.join('?' * len(row))})",
                           tuple(row.values()))


def _covers(later: list[Any], earlier: list[Any], failed: bool) -> bool:
    """Whether one item of a later run supersedes one of an earlier run. A passing or narrower run never hides
    a broader failure or unclear result."""
    name, directory, targets, widen, _ = earlier
    if later[:2] != [name, directory]:
        return False
    return not failed or (set(widen) <= set(later[3]) and (later[2] == targets or not later[2]))


def _current(rows: list[Any]) -> list[Any]:
    """The rows (oldest first) that no later finished runs supersede."""
    items = [json.loads(row["items"]) for row in rows]
    kept = []
    for i, row in enumerate(rows):
        later = [item for j in range(i + 1, len(rows)) if rows[j]["result"] != "running" for item in items[j]]
        failed = row["result"] != "passed"
        if row["result"] == "running" or not all(any(_covers(b, a, failed) for b in later) for a in items[i]):
            kept.append(row)
    return kept


class Checks:
    def __init__(self, runtime: Any) -> None:
        self.runtime = runtime
        self.jobs: dict[str, Pending] = {}
        self.watched: dict[str, str] = {}  # root session id -> what it was last told
        self.starting: dict[str, asyncio.Task[None]] = {}  # root session id -> its turn's first fingerprint
        self.cache: dict[str, tuple[float, Tree | None]] = {}
        self.poller: asyncio.Task[None] | None = None
        runtime.store.db.executescript("""
        create table if not exists check_run (
          id text primary key, session_id text not null references session(id) on delete cascade,
          root text not null, turn_id text, call_id text, kind text not null, name text not null,
          items text not null, command text not null, directory text not null, started real not null,
          finished real, result text not null, exit_code integer, reason text, commit_oid text,
          dirty integer, fingerprint text
        );
        create index if not exists check_run_root on check_run(root, started);
        create index if not exists check_run_session on check_run(session_id);
        create table if not exists check_turn (
          turn_id text primary key, session_id text not null references session(id) on delete cascade,
          directory text not null, started real not null, request integer not null, before text, changed integer
        );
        create index if not exists check_turn_session on check_turn(session_id);
        """)
        with runtime.store.db:
            runtime.store.db.execute("update check_run set result = 'unclear', reason = 'Core stopped while it ran' "
                                     "where result = 'running'")

    @property
    def db(self) -> Any:
        return self.runtime.store.db

    async def _db(self, work: Callable[[], Any]) -> Any:
        """A write, on the store's writer thread, so the loop never waits for the store lock."""
        return await self.runtime.store.w.run(lambda _store: work())

    async def _read(self, work: Callable[[], Any]) -> Any:
        """A read-only snapshot off the loop, which a slow write does not hold up."""
        return await self.runtime.read(work)

    async def begin(self, session: Any, root: str, command: str, directory: Path | str,
                    call_id: str | None) -> Pending | None:
        try:
            project = await self._read(lambda: self.runtime.store.project(session.project_id))
            listed = await asyncio.to_thread(project_checks, project.path) if project else {}
            found = find(command, str(directory), listed)
            if not found.checks:
                return None
            first = found.checks[0]
            turn = await self._read(lambda: self.db.execute(
                "select id from turn where session_id = ? and status = 'running' order by started desc limit 1",
                (session.id,)).fetchone())
            started = time.time()
            before = await asyncio.to_thread(fingerprint, first.directory) if first.directory else None
            items = [[c.name, c.directory or str(directory), c.targets, c.widen, c.scope] for c in found.checks]
            pending = Pending(self, found, {
                "id": new_id("chk"), "session_id": session.id, "root": root, "turn_id": turn[0] if turn else None,
                "call_id": call_id, "kind": first.kind, "name": first.name, "items": json.dumps(items),
                "command": clip(command, MAX_COMMAND), "directory": first.directory or str(directory),
                "started": started}, before)
            running = pending.row | {"result": "running", "finished": None,
                                     "commit_oid": before.commit if before else None,
                                     "dirty": int(before.dirty) if before else None}
            await self._db(lambda: pending.save(running))
            return pending
        except Exception:
            log.exception("could not look for a check in a command")
            return None

    async def job_finished(self, job: Any) -> None:
        if pending := self.jobs.pop(job.id, None):
            await pending.finish(job.exit_code, timed_out=job.timed_out, killed=job.killed or bool(job.error),
                                 hidden=job.hidden, pipestatus=job.pipestatus)

    # --- Turns -------------------------------------------------------------------------------------------------

    def turn_started(self, session: Any, turn_id: str, *, request: bool) -> None:
        """`request`: the user typed the message that starts this turn, so earlier checks are no longer its own."""
        with self.db:
            self.db.execute("insert or replace into check_turn (turn_id, session_id, directory, started, request) "
                            "select id, ?, ?, started, ? from turn where id = ?",
                            (session.id, session.directory, int(request), turn_id))

        async def first() -> None:
            try:
                tree = await asyncio.to_thread(fingerprint, session.directory)
                if tree:
                    with self.db:
                        self.db.execute("update check_turn set before = ? where turn_id = ?", (tree.full, turn_id))
            except Exception:
                log.debug("no fingerprint at turn start", exc_info=True)
            finally:
                if self.starting.get(session.id) is asyncio.current_task():
                    del self.starting[session.id]

        self.starting[session.id] = asyncio.create_task(first())

    async def ready(self, root: str) -> None:
        """Before a command may change files: the turn's first fingerprint has been taken."""
        if task := self.starting.get(root):
            await asyncio.shield(task)

    def _tree_sessions(self, root: str) -> list[str]:
        return [row[0] for row in self.db.execute(
            "with recursive t(id) as (select ? union all select s.id from session s join t on s.parent_id = t.id) "
            "select id from t", (root,))]

    def _external(self, sessions: list[str]) -> bool:
        # Only sub agents can be external workers; their launch facts are frozen in the snapshot.
        return any((snapshot := self.runtime.store.snapshot(sid)) is not None and snapshot.get("worker")
                   for sid in sessions[1:])

    def _moved(self, sessions: list[str], directory: str) -> bool:
        """Some session in the tree works elsewhere, where the turn's fingerprint does not look."""
        return any((s := self.runtime.store.session(sid)) is not None and s.directory != directory for sid in sessions)

    async def turn_finished(self, session_id: str, turn_id: str) -> None:
        """Note whether a root turn left the working tree changed. Other sessions' turns have no row."""
        await self.ready(session_id)
        row = await self._read(lambda: self.db.execute(
            "select * from check_turn where turn_id = ?", (turn_id,)).fetchone())
        if row is None or row["changed"] is not None or row["before"] is None:
            return
        tree = await asyncio.to_thread(fingerprint, row["directory"])
        if tree is None:
            return

        def save() -> None:
            changed = 1 if tree.full != row["before"] else 0
            if not changed and self._moved(self._tree_sessions(session_id), row["directory"]):
                return
            with self.db:
                self.db.execute("update check_turn set changed = ? where turn_id = ?", (changed, turn_id))

        await self._db(save)

    # --- Rollup ------------------------------------------------------------------------------------------------

    async def _now(self, directory: str) -> Tree | None:
        cached = self.cache.get(directory)
        if cached and time.monotonic() - cached[0] < CACHE_S:
            return cached[1]
        tree = await asyncio.to_thread(fingerprint, directory)
        if len(self.cache) > 256:
            self.cache.clear()
        self.cache[directory] = (time.monotonic(), tree)
        return tree

    def _load(self, root: str, turn_id: str) -> tuple[list[Any], str, str | None] | None:
        """The stored part of a rollup: its rows, the status without looking at the tree now, and, for a turn
        still running, the fingerprint to compare the tree with."""
        turn = self.db.execute("select started from turn where id = ? and session_id = ?", (turn_id, root)).fetchone()
        if turn is None:
            return None
        since = self.db.execute("select max(started) from check_turn where session_id = ? and request = 1"
                                " and started <= ?", (root, turn[0])).fetchone()[0] or 0.0
        until = self.db.execute("select min(started) from turn where session_id = ? and started > ?",
                                (root, turn[0])).fetchone()[0] or float("inf")
        rows = _current(self.db.execute("select * from check_run where root = ? and started >= ? and started < ? "
                                        "order by started, rowid", (root, since, until)).fetchall())
        if any(row["result"] == "running" for row in rows):
            return rows, "running", None
        if rows:
            return rows, "ran", None
        sessions = self._tree_sessions(root)
        if self._external(sessions):
            return rows, "unknown", None
        marks = ", ".join("?" * len(sessions))
        if self.db.execute(
                f"select 1 from turn_tool where session_id in ({marks}) and name in (?, ?, ?) and is_error = 0"
                " and started >= ? and started < ? limit 1", (*sessions, *EDIT_TOOLS, since, until)).fetchone():
            return rows, "none", None
        turns = self.db.execute("select * from check_turn where session_id = ? and started >= ? and started < ?",
                                (root, since, until)).fetchall()
        if any(row["changed"] for row in turns):
            return rows, "none", None
        mine = next((row for row in turns if row["turn_id"] == turn_id), None)
        if mine is None or any(row["before"] is None or (row["changed"] is None and row is not mine) for row in turns):
            return rows, "unknown", None
        if mine["changed"] is None:
            return rows, "unknown", mine["before"] if root in self.runtime.turns else None
        return rows, "not_needed", None

    async def rollup(self, root: str, turn_id: str) -> dict[str, Any] | None:
        """The checks of a root's tree since the user's last message, as of one of its turns."""
        loaded = await self._read(lambda: self._load(root, turn_id))
        if loaded is None:
            return None
        rows, status, before = loaded
        if before is not None:
            directory = (await self._read(lambda: self.db.execute(
                "select directory from check_turn where turn_id = ?", (turn_id,)).fetchone()))[0]
            if tree := await self._now(directory):
                status = "none" if tree.full != before else "not_needed"
        checks = []
        for row in rows:
            stale = None
            if row["fingerprint"] is not None and (now := await self._now(row["directory"])) is not None:
                stale = now.full != row["fingerprint"]
            items = json.loads(row["items"])
            scopes = [item[4] for item in items]
            checks.append({
                "name": row["name"], "kind": row["kind"], "also": [item[0] for item in items[1:]],
                "scope": "part" if "part" in scopes else None if None in scopes else "all",
                "command": row["command"], "directory": row["directory"], "result": row["result"],
                "reason": row["reason"], "exit_code": row["exit_code"], "finished": row["finished"],
                "commit": row["commit_oid"], "dirty": None if row["dirty"] is None else bool(row["dirty"]),
                "stale": stale, "session_id": row["session_id"],
            })
        order = ("failed", "running", "unclear", "passed")
        checks.sort(key=lambda check: (order.index(check["result"]), bool(check["stale"])))  # stable: oldest first
        return {"status": status, "checks": checks}

    async def attach(self, session_id: str, turns: list[dict[str, Any]]) -> None:
        """Add `checks` to a root session's turn summaries."""
        try:
            session = await self._read(lambda: self.runtime.store.session(session_id))
            if session is None or session.parent_id is not None or not turns:
                return
            for turn in turns:
                if (rollup := await self.rollup(session_id, turn["id"])) is not None:
                    turn["checks"] = rollup
            newest = await self._read(lambda: self._latest_turn(session_id))
            for turn in turns:
                if turn["id"] == newest and "checks" in turn:
                    self.watch(session_id, turn["checks"])
        except Exception:
            log.exception("could not add checks to turn summaries")

    def _latest_turn(self, root: str) -> str | None:
        row = self.db.execute("select id from turn where session_id = ? order by started desc limit 1", (root,)).fetchone()
        return row[0] if row else None

    def _root_turn(self, session_id: str) -> tuple[str, str | None]:
        root = self.runtime._root(self.runtime.session(session_id)).id
        return root, self._latest_turn(root)

    async def latest(self, session_id: str) -> dict[str, Any]:
        """`GET /api/session/{id}/checks`: the tree's rollup for the root's newest turn."""
        root, turn_id = await self._read(lambda: self._root_turn(session_id))
        rollup = await self.rollup(root, turn_id) if turn_id else None
        if rollup is not None:
            self.watch(root, rollup)
        return {"session_id": root, "turn_id": turn_id, "checks": rollup}

    # --- Later changes -----------------------------------------------------------------------------------------

    @staticmethod
    def _signature(rollup: dict[str, Any]) -> str:
        return json.dumps(rollup, sort_keys=True)

    def watch(self, root: str, rollup: dict[str, Any]) -> None:
        self.watched.pop(root, None)
        self.watched[root] = self._signature(rollup)
        while len(self.watched) > MAX_WATCHED:
            del self.watched[next(iter(self.watched))]
        if self.poller is None or self.poller.done():
            self.poller = asyncio.create_task(self._poll(lambda: self.runtime.bus.subscriber_count))

    async def _poll(self, watchers: Callable[[], int]) -> None:
        while self.watched:
            await asyncio.sleep(EVENT_S)
            if not watchers():
                continue
            for root in list(self.watched):
                try:
                    turn_id = await self._read(lambda root=root: self._latest_turn(root))
                    rollup = await self.rollup(root, turn_id) if turn_id else None
                    if rollup is None:
                        self.watched.pop(root, None)
                    elif root in self.watched and self.watched[root] != (seen := self._signature(rollup)):
                        self.watched[root] = seen
                        self.runtime.bus.publish("session.checks", {"session_id": root, "turn_id": turn_id,
                                                 "checks": rollup}, session_id=root, durable=False)
                except Exception:
                    log.exception("could not refresh checks")
                    self.watched.pop(root, None)

    async def stop(self) -> None:
        tasks = [*self.starting.values(), *([self.poller] if self.poller else [])]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
