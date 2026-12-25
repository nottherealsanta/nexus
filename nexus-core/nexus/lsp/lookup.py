"""Code lookups through the shared language servers (step 16.3).

`lookup` turns one request (symbols, definition, references, implementations,
hover or diagnostics) into a JSON-serializable dict. Every returned location is
checked against the caller's read rules, and no request here ever prompts.
"""
from __future__ import annotations

import asyncio
import os
import re
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from .. import executables
from ..tools.base import ToolError
from .client import (
    CONTENT_MODIFIED,
    JsonRpcError,
    LspClient,
    LspError,
    LspTimeoutError,
    file_uri,
    offset_from_position,
    position_from_offset,
    uri_to_path,
)
from .manager import AcquireResult, LspManager
from .servers import LanguageTable, ServerSpec, find_root

ACTIONS = ("symbols", "definition", "references", "implementations", "hover", "diagnostics")
ARGUMENTS = ("action", "path", "symbol", "query", "line", "language", "limit")
SYMBOL_ACTIONS = ("definition", "references", "implementations", "hover")
DEFAULT_LIMIT = 50
MAX_LIMIT = 500
TIME_LIMIT = 30.0
ACQUIRE_WAIT = 20.0
RETRY_DELAY = 0.25
SERVER_CANCELLED = -32802
PUSH_DIAGNOSTICS_WAIT = 3.0
MAX_FILE_BYTES = 2 * 1024 * 1024
MAX_PROJECTS = 4
MAX_SCANNED_DIRS = 2000
TEXT_SEARCH_TIMEOUT = 5.0
MAX_SEARCH_BYTES = 8 * 1024 * 1024
TEXT_LIMIT = 200
HOVER_LIMIT = 4000
MESSAGE_LIMIT = 1000
SKIPPED_DIRS = frozenset({"node_modules", "target", "venv", "__pycache__", "build", "dist", "vendor", "site-packages"})

CAPABILITIES = {
    "textDocument/documentSymbol": "documentSymbolProvider",
    "workspace/symbol": "workspaceSymbolProvider",
    "textDocument/definition": "definitionProvider",
    "textDocument/references": "referencesProvider",
    "textDocument/implementation": "implementationProvider",
    "textDocument/hover": "hoverProvider",
}
SYMBOL_KINDS = (
    "file", "module", "namespace", "package", "class", "method", "property", "field", "constructor", "enum",
    "interface", "function", "variable", "constant", "string", "number", "boolean", "array", "object", "key",
    "null", "enum member", "struct", "event", "operator", "type parameter",
)
SEVERITIES = {1: "error", 2: "warning", 3: "information", 4: "hint"}


@dataclass
class _Item:
    path: Path
    line: int
    end_line: int
    name: str
    kind: str
    severity: str | None = None
    message: str | None = None  # text that does not come from a source line (diagnostics, hover)
    column: int = 0  # tells two references on one line apart


@dataclass
class _Symbol:
    name: str
    kind: str
    start: int  # 0-based lines of the whole declaration
    end: int
    end_character: int
    selection: int | None  # 0-based line of the name, when the server says
    containers: tuple[str, ...] = ()


@dataclass
class _Project:
    language: str
    root: Path


@dataclass
class _Match:
    project: _Project
    item: _Item
    symbol: _Symbol
    container: str | None


class _Stop(Exception):
    """Ends a lookup early with a status and a reason."""

    def __init__(self, status: str, reason: str) -> None:
        super().__init__(reason)
        self.status = status
        self.reason = reason


# --- arguments -----------------------------------------------------------------------------------------------


def _validate(args: dict[str, Any]) -> dict[str, Any]:
    if not isinstance(args, dict):
        raise ToolError("lsp arguments must be named")
    unknown = sorted(str(key) for key in args if key not in ARGUMENTS)
    if unknown:
        raise ToolError(f"lsp: unknown argument(s): {', '.join(unknown)}")
    values = {key: args.get(key) for key in ARGUMENTS}
    for key in ("action", "path", "symbol", "query", "language"):
        value = values[key]
        if value is not None and (not isinstance(value, str) or not value.strip() or "\0" in value):
            raise ToolError(f"lsp: {key} must be a non-empty string")
    for key in ("line", "limit"):
        value = values[key]
        if value is not None and (isinstance(value, bool) or not isinstance(value, int)):
            raise ToolError(f"lsp: {key} must be an integer")
    action = values["action"]
    if action not in ACTIONS:
        raise ToolError(f"lsp: action must be one of {', '.join(ACTIONS)}")
    if values["line"] is not None and values["line"] < 1:
        raise ToolError("lsp: line must be 1 or more")
    if values["limit"] is None:
        values["limit"] = DEFAULT_LIMIT
    if not 1 <= values["limit"] <= MAX_LIMIT:
        raise ToolError(f"lsp: limit must be between 1 and {MAX_LIMIT}")
    if action == "symbols" and not (values["path"] or values["query"]):
        raise ToolError("lsp: symbols needs path or query")
    if action in SYMBOL_ACTIONS and not values["symbol"]:
        raise ToolError(f"lsp: {action} needs symbol")
    if action == "diagnostics" and not values["path"]:
        raise ToolError("lsp: diagnostics needs path")
    return values


# --- text helpers --------------------------------------------------------------------------------------------


def _line_offsets(text: str) -> list[tuple[int, str]]:
    lines, start = [], 0
    for match in re.finditer(r"\r\n|\r|\n", text):
        lines.append((start, text[start:match.start()]))
        start = match.end()
    lines.append((start, text[start:]))
    return lines


def _word(name: str) -> re.Pattern[str]:
    return re.compile(rf"(?<!\w){re.escape(name)}(?!\w)")


def _clip(text: str, limit: int) -> str:
    return text if len(text) <= limit else text[: limit - 1] + "…"


def _find_name(lines: list[tuple[int, str]], symbol: _Symbol) -> tuple[int, int] | None:
    """A symbol's name as (line, offset); flat symbol answers only give the whole declaration."""
    first, last = (symbol.start, symbol.end) if symbol.selection is None else (symbol.selection,) * 2
    declaration = re.compile(
        r"(?:\b(?:def|class|fn|struct|enum|trait|mod|type|const|static|union)\s+|macro_rules!\s*)"
        rf"({re.escape(symbol.name)})(?!\w)"
    )
    word = _word(symbol.name)
    fallback: tuple[int, int] | None = None
    for index in range(max(first, 0), min(last + 1, len(lines))):
        start, line = lines[index]
        if symbol.name not in line:
            continue
        if match := declaration.search(line):
            return index, start + match.start(1)
        if fallback is None and not line.lstrip().startswith(("//", "#")) and (match := word.search(line)):
            fallback = index, start + match.start()
    return fallback


def _container_name(name: str) -> str:
    """`impl<T> Trait for Foo<T>` and `Foo<T>` both name `Foo`."""
    name = re.sub(r"<.*>", "", name).strip()
    name = name.split(" for ")[-1].removeprefix("impl ").strip()
    return re.split(r"::|\.", name)[-1]


def _containers_match(have: tuple[str, ...], wanted: list[str]) -> bool:
    return not wanted or [_container_name(item) for item in have][-len(wanted):] == wanted


def _kind(value: Any) -> str:
    if isinstance(value, int) and 1 <= value <= len(SYMBOL_KINDS):
        return SYMBOL_KINDS[value - 1]
    return "symbol"


def _symbol(node: dict[str, Any], span: dict[str, Any], containers: tuple[str, ...] = ()) -> _Symbol:
    selection = node.get("selectionRange")
    return _Symbol(node["name"], _kind(node.get("kind")), span["start"]["line"], span["end"]["line"],
                   span["end"]["character"], selection["start"]["line"] if selection else None, containers)


def _outline(result: Any) -> list[_Symbol]:
    """Both documentSymbol shapes as a flat list that knows each symbol's containers."""
    found: list[_Symbol] = []
    flat: list[tuple[tuple[int, int], tuple[int, int], _Symbol]] = []

    def walk(node: Any, containers: tuple[str, ...]) -> None:
        if not isinstance(node, dict) or not isinstance(node.get("name"), str):
            return
        span = node.get("range") or (node.get("location") or {}).get("range")
        if not span:
            return
        symbol = _symbol(node, span, containers)
        if "location" in node:
            start, end = span["start"], span["end"]
            flat.append(((start["line"], start["character"]), (end["line"], end["character"]), symbol))
            return
        found.append(symbol)
        for child in node.get("children") or []:
            walk(child, (*containers, node["name"]))

    for node in result or []:
        walk(node, ())
    # A flat answer (no hierarchy) still nests by range.
    stack: list[tuple[tuple[int, int], str]] = []
    for start, end, symbol in sorted(flat, key=lambda row: (row[0], (-row[1][0], -row[1][1]))):
        while stack and stack[-1][0] < end:
            stack.pop()
        symbol.containers = tuple(name for _, name in stack)
        stack.append((end, symbol.name))
        found.append(symbol)
    return found


def _locations(result: Any) -> list[tuple[Path, dict[str, Any]]]:
    """Location, Location[] or LocationLink[] as (path, range)."""
    if isinstance(result, dict):
        result = [result]
    found = []
    for entry in result or []:
        if not isinstance(entry, dict):
            continue
        uri = entry.get("targetUri") or entry.get("uri")
        span = entry.get("targetSelectionRange") or entry.get("range")
        if not uri or not span:
            continue
        try:
            found.append((uri_to_path(uri), span))
        except ValueError:
            continue
    return found


def _lines(span: dict[str, Any]) -> tuple[int, int]:
    start, end = span["start"], span["end"]
    last = end["line"]
    if end.get("character", 0) == 0 and last > start["line"]:
        last -= 1
    return start["line"] + 1, last + 1


def _hover_text(result: Any) -> str:
    contents = result.get("contents") if isinstance(result, dict) else None
    texts = []
    for part in contents if isinstance(contents, list) else [contents]:
        if isinstance(part, dict):
            part = part.get("value")
        if isinstance(part, str) and part.strip():
            texts.append(part.strip())
    return "\n\n".join(texts)


# --- text search ---------------------------------------------------------------------------------------------


async def _files_containing(workspace: Path, text: str, extensions: set[str], *, word: bool) -> list[str] | None:
    """Workspace-relative files containing `text`, by ripgrep; None when it cannot say."""
    rg = await asyncio.to_thread(executables.find, "rg")
    if rg is None:
        return None
    args = [rg, "--no-config", "--files-with-matches", "--null", "--no-messages", "--fixed-strings"]
    args += ["--case-sensitive", "--word-regexp"] if word else ["--ignore-case"]
    # A type, unlike --glob, does not override .gitignore or include hidden files.
    for extension in sorted(extensions):
        args += ["--type-add", f"lsp:*{extension}"]
    args += ["--type", "lsp", "-e", text, "--", "."]
    try:
        process = await asyncio.create_subprocess_exec(
            *args, cwd=workspace, stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL)
    except OSError:
        return None
    output = bytearray()
    try:
        async with asyncio.timeout(TEXT_SEARCH_TIMEOUT):
            assert process.stdout is not None
            while chunk := await process.stdout.read(64 * 1024):
                output += chunk
                if len(output) > MAX_SEARCH_BYTES:
                    return None
            code = await process.wait()
    except TimeoutError:
        return None
    finally:
        if process.returncode is None:
            process.kill()
            # Drain the pipe too, or wait() can stall on a full one.
            await process.communicate()
    if code not in (0, 1):
        return None
    return [os.fsdecode(name) for name in bytes(output).split(b"\0") if name]


# --- one lookup ----------------------------------------------------------------------------------------------


class _Lookup:
    def __init__(self, manager: LspManager, workspace: Path, values: dict[str, Any],
                 read_action: Callable[[Path], str]) -> None:
        self.manager = manager
        self.workspace = workspace
        self.values = values
        self.read_action = read_action
        self.deadline = asyncio.get_running_loop().time() + TIME_LIMIT
        self.table: LanguageTable | None = None
        self.files: dict[Path, str | None] = {}
        self.split: dict[Path, list[tuple[int, str]]] = {}
        self.actions: dict[Path, str] = {}
        self.servers: list[str] = []
        self.notes: list[str] = []
        self.hidden: set[tuple[Path, int]] = set()
        self.indexing = False
        self.incomplete: str | None = None  # why an answer may miss something
        self.current: AcquireResult | None = None
        self.directory: Path | None = None  # a directory given as `path`: which projects to search

    # --- shared plumbing ----------------------------------------------------------------------------------

    def remaining(self) -> float:
        return max(0.0, self.deadline - asyncio.get_running_loop().time())

    async def text(self, path: Path) -> str | None:
        if path not in self.files:
            def read() -> tuple[str | None, list[tuple[int, str]]]:
                try:
                    if not path.is_file() or path.stat().st_size > MAX_FILE_BYTES:
                        return None, []
                    text = path.read_text(encoding="utf-8")
                except (OSError, UnicodeDecodeError):
                    return None, []
                return text, _line_offsets(text)

            self.files[path], self.split[path] = await asyncio.to_thread(read)
        return self.files[path]

    async def file_lines(self, path: Path) -> list[tuple[int, str]]:
        """The file's lines, split once per lookup; empty when it cannot be read."""
        await self.text(path)
        return self.split[path]

    def permission(self, path: Path) -> str:
        if path not in self.actions:
            action = self.read_action(path)
            self.actions[path] = action if action in ("allow", "ask") else "deny"
        return self.actions[path]

    async def resolved(self, paths: list[Path]) -> list[Path]:
        return await asyncio.to_thread(lambda: [path.resolve() for path in paths])

    async def visible(self, items: list[_Item]) -> list[_Item]:
        """Drop denied locations, counting them without naming the file."""
        kept = []
        for item, path in zip(items, await self.resolved([item.path for item in items]), strict=True):
            if self.permission(path) == "deny":
                self.hidden.add((path, item.line))
                continue
            item.path = path
            kept.append(item)
        return kept

    def display(self, path: Path) -> str:
        try:
            return path.relative_to(self.workspace).as_posix()
        except ValueError:
            return str(path)

    def folder(self, path: Path) -> str:
        return "the workspace root" if path == self.workspace else self.display(path)

    async def acquire(self, path: Path, language: str | None) -> AcquireResult:
        result = await self.manager.acquire(path, language=language, wait=min(ACQUIRE_WAIT, self.remaining()))
        if result.server:
            name = os.path.basename(result.server)
            if result.client is not None:
                name = str(result.client.server_info.get("name") or name)
            if name not in self.servers:
                self.servers.append(name)
        if result.status == "indexing":
            self.indexing = True
        if not result.fresh:
            self.incomplete = "the project could not be checked for changes made on disk in time"
        self.current = result
        return result

    def usable(self, result: AcquireResult) -> LspClient:
        if result.client is None or result.status == "unavailable":
            status = "indexing" if result.status == "indexing" else "unavailable"
            raise _Stop(status, result.reason or "no language server is available")
        if result.status == "indexing" and result.reason:
            self.notes.append(result.reason.rstrip(".") + ".")
        return result.client

    @staticmethod
    def supports(client: LspClient, method: str) -> bool:
        if client.server_capabilities.get(CAPABILITIES[method]) not in (None, False):
            return True
        return any(item.get("method") == method for item in client.registrations)

    async def request(self, client: LspClient, method: str, params: dict[str, Any]) -> Any:
        if not self.supports(client, method):
            raise _Stop("unsupported", f"the language server does not support {method}")
        return await self.retry(lambda timeout: client.request(method, params, timeout=timeout))

    async def retry(self, send: Callable[[float], Awaitable[Any]]) -> Any:
        """rust-analyzer answers "content modified" or "server cancelled" while it is still loading."""
        while True:
            try:
                return await send(max(0.1, self.remaining()))
            except JsonRpcError as error:
                if error.code not in (CONTENT_MODIFIED, SERVER_CANCELLED):
                    raise
                if self.remaining() <= RETRY_DELAY:
                    raise _Stop("indexing", "the language server is still updating (content modified)") from None
            await asyncio.sleep(RETRY_DELAY)

    async def open(self, client: LspClient, path: Path, language: str) -> None:
        await self.manager.sync_file(path)
        if file_uri(path) not in client.documents:
            text = await self.text(path)
            if text is not None and file_uri(path) not in client.documents:
                await client.open_document(path, text, language_id=language)

    async def outline(self, client: LspClient, path: Path) -> list[_Symbol]:
        return _outline(await self.request(client, "textDocument/documentSymbol",
                                           {"textDocument": {"uri": file_uri(path)}}))

    async def symbol_item(self, path: Path, symbol: _Symbol) -> _Item:
        """The item for a symbol, on the name's line rather than a decorator or doc comment."""
        line = symbol.start if symbol.selection is None else symbol.selection
        end = symbol.end - (1 if symbol.end_character == 0 and symbol.end > symbol.start else 0)
        if symbol.selection is None and self.permission(path) == "allow":
            found = _find_name(await self.file_lines(path), symbol)
            if found is not None:
                line = found[0]
        return _Item(path, line + 1, max(end, line) + 1, symbol.name, symbol.kind)

    # --- projects (no path) -------------------------------------------------------------------------------

    async def projects(self, text: str, *, word: bool) -> list[_Project]:
        assert self.table is not None
        language = self.values["language"]
        if not self.table.enabled:
            raise _Stop("unavailable", "LSP is disabled ([lsp] enabled = false)")
        specs = [spec for name, spec in self.table.specs.items()
                 if spec.enabled and (language is None or name == language)]
        if not specs:
            raise _Stop("unavailable", f"no enabled language server for {language or 'any language'}")
        names = {spec.language for spec in specs}
        running = [(entry.language, entry.root) for entry in self.manager.entries.values()
                   if entry.language in names and not entry.stopping]
        base = self.directory or self.workspace
        candidates = await asyncio.to_thread(self.scan, specs, running, base)
        if not candidates:
            where = "in the workspace" if self.directory is None else f"at {self.folder(base)}"
            raise _Stop("unavailable", f"no project for an enabled language was found {where}")
        narrowed = True
        if len(candidates) > 1:
            extensions = {extension for spec in specs for extension in spec.extensions}
            files = await _files_containing(base, text, extensions, word=word)
            if files is None:
                narrowed = False
            else:
                running_keys = {(name, root.resolve()) for name, root in running}
                candidates = await asyncio.to_thread(
                    self.narrow, candidates, specs, running_keys, [base / name for name in files])
                if not candidates:
                    raise _Stop("not_found", "no project file contains the name")
        searched = candidates[:MAX_PROJECTS]
        note = "Searched projects: " + ", ".join(
            f"{project.language} at {self.folder(project.root)}" for project in searched)
        if len(candidates) > MAX_PROJECTS:
            note += f"; {len(candidates) - MAX_PROJECTS} more were skipped"
        if note + "." not in self.notes:
            self.notes.append(note + ".")
        if not narrowed:
            self.notes.append("Projects were not narrowed by text search.")
        return searched

    def narrow(self, candidates: list[_Project], specs: list[ServerSpec], running: set[tuple[str, Path]],
               files: list[Path]) -> list[_Project]:
        """Projects owning a matching file: running ones first, then by number of files. Blocking."""
        roots = {(project.language, project.root): project for project in candidates}
        counts: dict[tuple[str, Path], int] = {}
        for path in files:
            for spec in specs:
                if path.suffix.lower() not in spec.extensions:
                    continue
                for directory in path.parents:
                    if (spec.language, directory) in roots:
                        key = (spec.language, directory)
                        counts[key] = counts.get(key, 0) + 1
                        break
        ordered = sorted(counts, key=lambda key: (key not in running, -counts[key], str(key[1]), key[0]))
        return [roots[key] for key in ordered]

    def scan(self, specs: list[ServerSpec], running: list[tuple[str, Path]], base: Path) -> list[_Project]:
        """Running roots first, then marker folders up to two levels down. Blocking.

        A directory given as `path` also takes the project that contains it.
        """
        found: dict[tuple[str, Path], _Project] = {}

        def add(language: str, root: Path) -> None:
            found.setdefault((language, root), _Project(language, root))

        for language, root in sorted(running):
            if root.resolve().is_relative_to(base):
                add(language, root.resolve())
        if self.directory is not None:
            for spec in specs:
                root = find_root(spec, base)
                if any((root / marker).exists() for marker in spec.root_markers):
                    add(spec.language, root.resolve())
        level, scanned = [base], 0
        for depth in range(3):
            below: list[Path] = []
            for directory in level:
                for spec in specs:
                    if any((directory / marker).exists() for marker in spec.root_markers):
                        add(spec.language, find_root(spec, directory).resolve())
                if depth == 2 or scanned >= MAX_SCANNED_DIRS:
                    continue
                try:
                    with os.scandir(directory) as entries:
                        children = sorted(
                            entry.name for entry in entries
                            if entry.is_dir(follow_symlinks=False) and not entry.name.startswith(".")
                            and entry.name not in SKIPPED_DIRS)
                except OSError:
                    continue
                scanned += len(children)
                below.extend(directory / name for name in children)
            level = below
        return list(found.values())

    async def search(self, query: str, *, exact: bool = False) -> list[_Match]:
        """workspace/symbol over the chosen projects; denied files are dropped here."""
        matches: list[_Match] = []
        failures: list[_Stop] = []
        answered = False
        for project in await self.projects(query, word=exact):
            try:
                async with await self.acquire(project.root, project.language) as result:
                    client = self.usable(result)
                    self.rust_note(project.language, project.root)
                    sent = query
                    # rust-analyzer only returns types unless the query ends in `#`.
                    if "rust-analyzer" in os.path.basename(result.server or ""):
                        sent += "#"
                    response = await self.request(client, "workspace/symbol", {"query": sent})
                    answered = True
                    for node in response or []:
                        location = node.get("location") or {}
                        span = location.get("range")
                        if (not span or not str(location.get("uri", "")).startswith("file:")
                                or exact and node.get("name") != query):
                            continue
                        symbol = _symbol(node, span)
                        item = _Item(uri_to_path(location["uri"]), symbol.start + 1, symbol.end + 1,
                                     symbol.name, symbol.kind)
                        matches.append(_Match(project, item, symbol, node.get("containerName") or None))
            except _Stop as stop:
                failures.append(stop)
            except (LspError, OSError) as error:
                failures.append(_Stop(self.failure_status(error), str(error)))
        if failures:
            if not answered:
                statuses = [failure.status for failure in failures]
                raise _Stop("indexing" if "indexing" in statuses else statuses[0], failures[0].reason)
            self.indexing = self.indexing or any(failure.status == "indexing" for failure in failures)
            self.notes.append(f"{len(failures)} project(s) could not be searched: {failures[0].reason}.")
        visible = {id(item) for item in await self.visible([match.item for match in matches])}
        unique: dict[tuple[Path, int, str], _Match] = {}
        for match in matches:
            if id(match.item) in visible:
                unique.setdefault((match.item.path, match.item.line, match.item.name), match)
        return list(unique.values())

    # --- actions ------------------------------------------------------------------------------------------

    async def run(self) -> dict[str, Any]:
        try:
            path = await self.argument_path()
            self.table = await self.manager._table()
            if self.directory is not None:
                action = self.values["action"]
                self.values["query"] = self.values["query"] or self.values["symbol"]
                if action == "diagnostics" or action == "symbols" and not self.values["query"]:
                    need = "diagnostics" if action == "diagnostics" else "a symbols outline (without query)"
                    raise _Stop("unsupported", f"{need} needs one file; pass a file as path, not a directory")
            spec = self.table.specs.get(self.values["language"] or "")
            if path is not None and spec is not None and path.suffix.lower() not in spec.extensions:
                raise _Stop("unsupported", f"{self.display(path)} is not a {spec.language} file; "
                                           "leave out language= or pass a matching file")
            if path is None:
                if self.values["action"] == "symbols":
                    return await self.project_symbols()
                return await self.pathless()
            async with await self.acquire(path, self.values["language"]) as result:
                client = self.usable(result)
                if result.root:
                    self.rust_note(result.language or "", Path(result.root))
                if self.values["action"] == "diagnostics":
                    if result.language == "rust":  # compiler errors are pushed, never part of the pulled report
                        self.incomplete = ("only rust-analyzer's own checks are included; "
                                           "run `cargo check` for compiler errors")
                    return await self.diagnostics(client, path)
                if self.values["action"] == "symbols":
                    return await self.document_symbols(client, path)
                return await self.in_file(client, path)
        except _Stop as stop:
            return self.finish(stop.status, reason=stop.reason)
        except JsonRpcError as error:
            status = "unsupported" if error.code == -32601 else "unavailable"
            return self.finish(status, reason=str(error))
        except (LspError, OSError) as error:
            return self.finish(self.failure_status(error), reason=str(error) or type(error).__name__)

    def failure_status(self, error: Exception) -> str:
        # A server that is still loading may simply not have answered yet.
        return "indexing" if self.indexing and isinstance(error, LspTimeoutError) else "unavailable"

    async def argument_path(self) -> Path | None:
        """The file given as `path`, or None without one; a directory is kept in `self.directory`."""
        raw = self.values["path"]
        self.workspace, = await self.resolved([self.workspace])
        if raw is None:
            return None

        def locate() -> tuple[Path, Path, bool, bool]:
            path = Path(raw).expanduser()
            if not path.is_absolute():
                path = self.workspace / path
            return path, path.resolve(), path.is_file(), path.is_dir()

        lexical, path, is_file, is_directory = await asyncio.to_thread(locate)
        both = (self.permission(lexical), self.permission(path))
        if "deny" in both:
            raise ToolError("lsp: reading this path is denied by the permission rules")
        if is_directory:
            self.directory = path
            return None
        if not is_file:
            raise _Stop("not_found", f"no such file or directory: {raw}")
        if "ask" in both:
            self.actions[path] = "ask"
        return path

    async def document_symbols(self, client: LspClient, path: Path) -> dict[str, Any]:
        query = (self.values["query"] or self.values["symbol"] or "").lower().replace("::", ".")
        items = [await self.symbol_item(path, symbol) for symbol in await self.outline(client, path)
                 if query in (".".join([*map(_container_name, symbol.containers), symbol.name])
                              if "." in query else symbol.name).lower()]
        return await self.answer(items, empty="not_found")

    async def project_symbols(self) -> dict[str, Any]:
        matches = await self.search(self.values["query"])
        items = [await self.symbol_item(match.item.path, match.symbol) for match in matches]
        return await self.answer(items, empty="not_found")

    async def pathless(self) -> dict[str, Any]:
        *containers, name = re.split(r"\.|::", self.values["symbol"])
        if containers[:1] == ["crate"]:
            containers = containers[1:]
        found: list[_Match] = []
        for match in await (self.search_exact(name) if containers else self.search(name, exact=True)):
            if not containers or await self.qualifies(match, containers):
                found.append(match)
        if not found and containers:
            found = await self.members_of(containers, name)
        if len(found) > 1:
            # A re-export or import line is not another definition.
            own = [match for match in found if not await self.reexport(match.item)]
            found = own or found
        if not found:
            return self.finish("not_found", reason=(
                f"{self.values['symbol']} was not found. Try symbols with query={name!r}, pass path= the file "
                "that defines it, or use grep"))
        if len(found) > 1:
            items = [await self.symbol_item(match.item.path, match.symbol) for match in found]
            return await self.answer(items, status="ambiguous")
        match = found[0]
        path = match.item.path
        async with await self.acquire(match.project.root, match.project.language) as result:
            client = self.usable(result)
            await self.open(client, path, match.project.language)
            text = await self.text(path)
            found_name = _find_name(await self.file_lines(path), match.symbol)
            if text is None or found_name is None:
                return self.finish("not_found", reason=f"could not find the name {name} in its file")
            return await self.at(client, path, text, found_name[1], name)

    async def search_exact(self, name: str) -> list[_Match]:
        try:
            return await self.search(name, exact=True)
        except _Stop as stop:
            if stop.status != "not_found":
                raise
            return []

    async def qualifies(self, match: _Match, containers: list[str]) -> bool:
        """Whether the match is `containers.name`, by its classes and the module its file is."""
        if match.container:
            parts = tuple(part for part in re.split(r"\.|::", match.container) if part)
            if _containers_match(parts, containers):
                return True
        async with await self.acquire(match.project.root, match.project.language) as result:
            client = self.usable(result)
            await self.open(client, match.item.path, match.project.language)
            relative = match.item.path.relative_to(match.project.root.resolve()) \
                if match.item.path.is_relative_to(match.project.root.resolve()) else Path(match.item.path.name)
            unnamed = ("lib", "main", "mod") if match.project.language == "rust" else ("__init__",)
            module = [part for part in relative.with_suffix("").parts if part not in unnamed]
            return any(node.name == match.symbol.name and node.start == match.symbol.start
                       and _containers_match((*module, *node.containers), containers)
                       for node in await self.outline(client, match.item.path))

    async def reexport(self, item: _Item) -> bool:
        if self.permission(item.path) != "allow":
            return False
        lines = await self.file_lines(item.path)
        before = "\n".join(line for _, line in lines[max(0, item.line - 30):item.line])
        statements = list(re.finditer(r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:use|from\s+\S+\s+import|import)\b", before))
        if not statements:
            return False
        tail = before[statements[-1].end():]
        # On the statement's own line, or inside its still open brackets.
        return "\n" not in tail or tail.count("{") + tail.count("(") > tail.count("}") + tail.count(")")

    async def members_of(self, containers: list[str], name: str) -> list[_Match]:
        """`Owner.name` for what a symbol search leaves out: fields and inherited members."""
        found: dict[tuple[Path, int], _Match] = {}
        for owner in await self.search_exact(containers[-1]):
            if containers[:-1] and not await self.qualifies(owner, containers[:-1]):
                continue
            async with await self.acquire(owner.project.root, owner.project.language) as result:
                client = self.usable(result)
                for path, node in await self.members(client, owner.item.path, owner.project.language,
                                                     owner.symbol, name):
                    item = _Item(path, (node.selection if node.selection is not None else node.start) + 1,
                                 node.end + 1, node.name, node.kind)
                    found.setdefault((path, node.start), _Match(owner.project, item, node, None))
        return list(found.values())

    async def members(self, client: LspClient, path: Path, language: str, owner: _Symbol, name: str,
                      depth: int = 0) -> list[tuple[Path, _Symbol]]:
        """The member `name` of a class or type: its own, else the nearest one of its bases or traits."""
        await self.open(client, path, language)
        outline = await self.outline(client, path)
        type_name = _container_name(owner.name)
        own = [(path, node) for node in outline if node.name == name and node.containers
               and _container_name(node.containers[-1]) == type_name]
        if own or depth >= 5 or self.permission(path) != "allow":
            return own
        text = await self.text(path)
        if text is None:
            return []
        lines = await self.file_lines(path)
        positions: list[int] = []
        if language == "rust":
            for node in outline:
                if not (node.name.startswith("impl") and " for " in node.name
                        and _container_name(node.name) == type_name):
                    continue
                start, line = lines[node.start if node.selection is None else node.selection]
                trait = re.search(r"\b(\w+)\s*(?:<[^<>]*>)?\s+for\s", line)
                if trait:
                    positions.append(start + trait.start(1))
        else:
            start = lines[owner.start][0]
            header = re.compile(rf"class\s+{re.escape(type_name)}\s*\(([^)]*)\)").search(text, start)
            if header:
                for base in re.finditer(r"[^,]+", header[1]):
                    words = list(re.finditer(r"\w+", base[0].split("[")[0]))
                    if words and "=" not in base[0]:
                        positions.append(header.start(1) + base.start() + words[-1].start())
        found: list[tuple[Path, _Symbol]] = []
        for offset in positions:
            declared = _locations(await self.request(client, "textDocument/definition", {
                "textDocument": {"uri": file_uri(path)},
                "position": position_from_offset(text, offset, client.position_encoding)}))
            for target, span in declared:
                target, = await self.resolved([target])
                if self.permission(target) == "deny":
                    continue
                await self.open(client, target, language)
                for node in await self.outline(client, target):
                    line = node.start if node.selection is None else node.selection
                    if node.start <= span["start"]["line"] <= max(line, node.start) + 3 \
                            and span["start"]["line"] <= node.end and node.kind in ("class", "interface", "struct"):
                        found += await self.members(client, target, language, node, name, depth + 1)
                        break
        return found

    async def in_file(self, client: LspClient, path: Path) -> dict[str, Any]:
        symbol = self.values["symbol"]
        *containers, name = re.split(r"\.|::", symbol)
        text = await self.text(path)
        if text is None:
            return self.finish("unavailable", reason="the file is not UTF-8 text or is too large")
        line = self.values["line"]
        offset: int | None = None
        if line is not None:
            lines = await self.file_lines(path)
            if line <= len(lines) and (match := _word(name).search(lines[line - 1][1])):
                offset = lines[line - 1][0] + match.start()
        else:
            symbols: list[_Symbol] = []
            if self.supports(client, "textDocument/documentSymbol"):
                symbols = [node for node in await self.outline(client, path)
                           if node.name == name and _containers_match(node.containers, containers)]
            if len(symbols) > 1:
                items = [await self.symbol_item(path, node) for node in symbols]
                return await self.answer(items, status="ambiguous")
            if symbols and (found := _find_name(await self.file_lines(path), symbols[0])):
                offset = found[1]
            if offset is None and containers and self.current is not None and self.current.language:
                language = self.current.language
                inherited: list[tuple[Path, _Symbol]] = []
                for owner in await self.outline(client, path):
                    if owner.name == containers[-1] and _containers_match(owner.containers, containers[:-1]):
                        inherited += await self.members(client, path, language, owner, name)
                if len(inherited) > 1:
                    items = [await self.symbol_item(target, node) for target, node in inherited]
                    return await self.answer(items, status="ambiguous")
                if inherited:
                    target, node = inherited[0]
                    found = _find_name(await self.file_lines(target), node)
                    target_text = await self.text(target)
                    if found and target_text is not None:
                        return await self.at(client, target, target_text, found[1], name)
            if offset is None and (match := _word(symbol).search(text)):
                offset = match.end() - len(name)
        if offset is None:
            return self.finish("not_found", reason=(
                f"{symbol} was not found in the file. Pass the file that defines it or a line= holding the name, "
                "or use symbols with path= to list names"))
        return await self.at(client, path, text, offset, name)

    async def at(self, client: LspClient, path: Path, text: str, offset: int, name: str) -> dict[str, Any]:
        action = self.values["action"]
        params: dict[str, Any] = {
            "textDocument": {"uri": file_uri(path)},
            "position": position_from_offset(text, offset, client.position_encoding),
        }
        if action == "hover":
            return await self.hover(client, path, text, offset, name, params)
        method = {"definition": "textDocument/definition", "references": "textDocument/references",
                  "implementations": "textDocument/implementation"}[action]
        # ty leaves import lines out without the declaration, so ask for it and drop the declaration ourselves.
        python = path.suffix.lower() in (".py", ".pyi")
        extra = {"context": {"includeDeclaration": python}} if action == "references" else {}
        locations = _locations(await self.request(client, method, {**params, **extra}))
        if await self.outdated(client, locations, name, action):
            if self.current is not None and self.current.refresh is not None:
                await self.current.refresh()
            self.files.clear()
            self.split.clear()
            locations = _locations(await self.request(client, method, {**params, **extra}))
            if await self.outdated(client, locations, name, action):
                self.incomplete = "some results do not match the files on disk; try again"
        if client.server_status.get("quiescent") is False:
            self.indexing = True
        if action == "references" and python and locations:
            locations, _ = await self.without_declarations(client, locations, params)
        if action == "references" and python:
            await self.check_untied(locations, name)
        if action == "implementations" and locations and path.suffix != ".rs":
            # ty lists the declaration among its implementations; rust-analyzer does not, and there the
            # definition at a call site is itself an implementation.
            others, declared = await self.without_declarations(client, locations, params)
            here = (path, params["position"]["line"])
            if others or here in declared:
                locations = others
        items = [_Item(target, *_lines(span), name, action.removesuffix("s"), column=span["start"]["character"])
                 for target, span in locations]
        return await self.answer(items, empty="not_found" if action == "definition" else "ok")

    async def check_untied(self, locations: list[tuple[Path, dict[str, Any]]], name: str) -> None:
        """A server cannot follow `.name` on an untyped value, so such uses keep the answer from being `ok`."""
        if self.current is None or not self.current.root:
            return
        root = Path(self.current.root)
        files = await _files_containing(root, f".{name}", {".py", ".pyi"}, word=False)
        if files is None:
            self.incomplete = f"the project could not be searched for other `.{name}` uses; check with grep"
            return
        targets = await self.resolved([target for target, _ in locations])
        found = {(target, span["start"]["line"]) for target, (_, span) in zip(targets, locations, strict=True)}
        use = re.compile(rf"\.{re.escape(name)}\b")
        untied = 0
        for path in await self.resolved([root / file for file in files]):
            if self.permission(path) != "allow" or await self.text(path) is None:
                continue
            untied += sum(bool(use.search(line)) and (path, number) not in found
                          and not line.lstrip().startswith(("#", "import ", "from "))
                          for number, (_, line) in enumerate(await self.file_lines(path)))
        if untied:
            self.incomplete = (f"{untied} other line(s) use `.{name}` without a type that ties them to this symbol "
                               "or not; check them with grep")

    async def without_declarations(self, client: LspClient, locations: list[tuple[Path, dict[str, Any]]],
                                   params: dict[str, Any]) -> tuple[list[tuple[Path, dict[str, Any]]], set]:
        declared = _locations(await self.request(client, "textDocument/definition", params))
        targets = await self.resolved([target for target, _ in declared])
        drop = {(target, span["start"]["line"]) for target, (_, span) in zip(targets, declared, strict=True)}
        found = await self.resolved([target for target, _ in locations])
        return [entry for target, entry in zip(found, locations, strict=True)
                if (target, entry[1]["start"]["line"]) not in drop], drop

    async def outdated(self, client: LspClient, locations: list[tuple[Path, dict[str, Any]]], name: str,
                       action: str) -> bool:
        """Whether a location no longer points at what it should in the file on disk."""
        for target, span in locations:
            resolved, = await self.resolved([target])
            if self.permission(resolved) != "allow":
                continue
            text = await self.text(target)
            if text is None:
                if not await asyncio.to_thread(target.is_file):
                    return True
                continue
            lines = await self.file_lines(target)
            index = span["start"]["line"]
            if index >= len(lines):
                return True
            line = lines[index][1]
            start = offset_from_position(line, {"line": 0, "character": span["start"]["character"]},
                                         client.position_encoding)
            if start and re.match(r"\w\w", line[start - 1:start + 1]):
                return True
            word = re.match(r"\w+", line[start:])
            if action != "references" or (word and word.group() in (name, "self", "Self", "super", "crate")):
                continue
            if not word or not re.search(rf"\bas\s+{re.escape(word.group())}\b", text):
                return True
        return False

    async def hover(self, client: LspClient, path: Path, text: str, offset: int, name: str,
                    params: dict[str, Any]) -> dict[str, Any]:
        content = _hover_text(await self.request(client, "textDocument/hover", params))
        if not content:
            return await self.answer([], empty="not_found")
        line = position_from_offset(text, offset)["line"] + 1
        permissions = [self.permission(path)]
        if self.supports(client, "textDocument/definition"):
            declared = _locations(await self.request(client, "textDocument/definition", params))
            targets = await self.resolved([target for target, _ in declared])
            denied = {(target, span["start"]["line"] + 1)
                      for target, (_, span) in zip(targets, declared, strict=True)
                      if self.permission(target) == "deny"}
            if denied:
                self.hidden |= denied
                return self.finish("ok")
            permissions += [self.permission(target) for target in targets]
        else:
            permissions.append("ask")
            self.notes.append("Hover text is withheld: the server cannot say where the symbol is defined.")
        if "ask" in permissions:
            self.actions[path] = "ask"
        elif len(content) > HOVER_LIMIT:
            self.notes.append(f"Hover text was clipped to {HOVER_LIMIT} of {len(content)} characters.")
            content = _clip(content, HOVER_LIMIT)
        return await self.answer([_Item(path, line, line, name, "hover", message=content)])

    async def diagnostics(self, client: LspClient, path: Path) -> dict[str, Any]:
        pulls = client.server_capabilities.get("diagnosticProvider") not in (None, False) or any(
            item.get("method") == "textDocument/diagnostic" for item in client.registrations)
        uri = file_uri(path)
        if pulls:
            report = await self.retry(lambda timeout: client.pull_diagnostics(path, timeout=timeout))
            found = report.get("items") or []
        else:
            document = client.documents.get(uri)
            loop = asyncio.get_running_loop()
            until = min(self.deadline, loop.time() + PUSH_DIAGNOSTICS_WAIT)

            def current() -> bool:
                version = client.diagnostics_versions.get(uri)
                return uri in client.diagnostics and (
                    version is None or document is None or version >= document.version)

            while not current() and client.returncode is None and loop.time() < until:
                await asyncio.sleep(0.05)
            if client.returncode is not None:
                raise _Stop("unavailable", "the language server exited")
            if not current():
                status = "indexing" if self.indexing else "unsupported"
                raise _Stop(status, "the language server published no diagnostics for this file")
            found = client.diagnostics[uri]
        items = []
        for entry in found:
            line, end = _lines(entry["range"])
            items.append(_Item(path, line, end, str(entry.get("code") or ""), "diagnostic",
                               SEVERITIES.get(entry.get("severity"), "error"),
                               _clip(str(entry.get("message", "")), MESSAGE_LIMIT)))
        return await self.answer(items)

    # --- results ------------------------------------------------------------------------------------------

    def rust_note(self, language: str, root: Path) -> None:
        if language != "rust" or self.table is None or "rust" not in self.table.specs:
            return
        options = self.table.specs["rust"].initialization_options or {}
        off = []
        if ((options.get("cargo") or {}).get("buildScripts") or {}).get("enable") is False:
            off.append("build scripts")
        if (options.get("procMacro") or {}).get("enable") is False:
            off.append("proc macros")
        note = f"Rust: Cargo workspace at {self.folder(root.resolve())} only"
        if off:
            note += f"; {' and '.join(off)} are off"
        if note + "." not in self.notes:
            self.notes.append(note + ".")

    async def answer(self, items: list[_Item], *, empty: str = "ok", status: str = "ok") -> dict[str, Any]:
        unique: dict[tuple[Any, ...], _Item] = {}
        for item in await self.visible(items):
            key = (item.path, item.line, item.name, item.kind, item.severity, item.message, item.column)
            unique.setdefault(key, item)
        counts: dict[tuple[Any, ...], int] = {}
        first: dict[tuple[Any, ...], _Item] = {}
        for key, item in unique.items():
            counts[key[:-1]] = counts.get(key[:-1], 0) + 1
            first.setdefault(key[:-1], item)
        ordered = sorted(first.items(), key=lambda row: (self.display(row[1].path), row[1].line, row[1].end_line))
        rows = []
        shared: dict[str, str] = {}  # what every reference would repeat
        for key, item in ordered[: self.values["limit"]]:
            row: dict[str, Any] = {"path": self.display(item.path), "line": item.line}
            if item.end_line != item.line:
                row["end_line"] = item.end_line
            if item.kind == "reference":
                shared = {"name": item.name, "kind": item.kind}
            else:
                row |= {"name": item.name, "kind": item.kind}
            if counts[key] > 1:
                row["count"] = counts[key]
            if item.severity is not None:
                row["severity"] = item.severity
            if self.permission(item.path) == "allow":
                if item.message is not None:
                    row["text"] = item.message
                else:
                    lines = await self.file_lines(item.path)
                    if item.line <= len(lines):
                        row["text"] = _clip(lines[item.line - 1][1].strip(), TEXT_LIMIT)
            rows.append(row)
        return self.finish(status if ordered else empty, rows, len(unique)) | shared

    def finish(self, status: str, items: list[dict[str, Any]] | None = None, total: int = 0, *,
               reason: str | None = None) -> dict[str, Any]:
        if self.indexing and status in ("ok", "not_found", "ambiguous"):
            status = "indexing"
        elif self.incomplete and status in ("ok", "not_found"):
            status = "partial"
        notes = list(self.notes)
        if self.incomplete:
            notes.append(self.incomplete[0].upper() + self.incomplete[1:] + ".")
        if reason and reason.rstrip(".") + "." not in notes:
            notes.append(reason.rstrip(".") + ".")
        if self.hidden:
            notes.append(f"{len(self.hidden)} result(s) hidden by the read permission rules.")
        if status == "indexing":
            notes.append("Results may be incomplete while the server is indexing; try again.")
        if status == "unavailable":
            notes.append("Use grep instead.")
        return {"status": status, "server": ", ".join(self.servers) or None, "items": items or [],
                "total": total, "note": " ".join(notes)}


async def lookup(manager: LspManager, workspace: Path, args: dict[str, Any], *,
                 read_action: Callable[[Path], str]) -> dict[str, Any]:
    """Answer one code lookup; `read_action` returns "allow", "ask" or "deny" and never prompts."""
    values = _validate(args)
    return await _Lookup(manager, Path(workspace), values, read_action).run()
