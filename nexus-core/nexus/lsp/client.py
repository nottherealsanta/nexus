"""A small standalone asyncio LSP client (step 16.1).

It speaks JSON-RPC 2.0 over a language server's stdio, owns the child process
group, and exposes what the manager needs: start/initialize/shutdown, pid and
process-group ownership, an exit signal, progress and server-status
notifications, and document open/change/close. It does not find executables,
choose roots or manage idle time.

Decisions: our own client, not SolidLSP; nothing copied from Serena (GPL). The
client takes an already resolved argv, cwd and env.
"""
from __future__ import annotations

import asyncio
import contextlib
import inspect
import json
import os
import signal
import types
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Self
from urllib.parse import unquote, urlparse

PARSE_ERROR = -32700
INVALID_REQUEST = -32600
METHOD_NOT_FOUND = -32601
INVALID_PARAMS = -32602
INTERNAL_ERROR = -32603
SERVER_NOT_INITIALIZED = -32002
REQUEST_CANCELLED = -32800
CONTENT_MODIFIED = -32801
REQUEST_FAILED = -32803

ENCODINGS = ("utf-16", "utf-8", "utf-32")
DEFAULT_REQUEST_TIMEOUT = 30.0
MAX_HEADER_BYTES = 8 * 1024
MAX_MESSAGE_BYTES = 64 * 1024 * 1024
DEFAULT_STDERR_LIMIT = 64 * 1024
DECODE_THREAD_THRESHOLD = 256 * 1024
ENCODE_THREAD_THRESHOLD = 256 * 1024

DEFAULT_CLIENT_CAPABILITIES: dict[str, Any] = {
    "workspace": {
        "configuration": True,
        "workspaceFolders": True,
        "didChangeConfiguration": {"dynamicRegistration": True},
        "diagnostics": {"refreshSupport": True},
    },
    "textDocument": {
        "synchronization": {
            "dynamicRegistration": True,
            "willSave": False,
            "willSaveWaitUntil": False,
            "didSave": False,
        },
        "publishDiagnostics": {"relatedInformation": True, "versionSupport": True},
        "diagnostic": {"dynamicRegistration": True, "relatedDocumentSupport": True},
    },
    "window": {"workDoneProgress": True},
    "general": {"positionEncodings": list(ENCODINGS)},
}


class LspError(Exception):
    """Base for language server client failures."""


class LspProcessError(LspError):
    """The server process exited or could not be started."""


class LspTimeoutError(LspError):
    """A request did not receive a response in time."""


class LspProtocolError(LspError):
    """The server sent output that is not valid LSP JSON-RPC framing."""


class JsonRpcError(LspError):
    """The server answered a request with a JSON-RPC error object."""

    def __init__(self, code: int | None, message: str, data: Any = None) -> None:
        super().__init__(f"JSON-RPC error {code}: {message}")
        self.code = code
        self.message = message
        self.data = data


class BoundedLog:
    """The tail of a byte stream, capped at `limit` bytes, with the dropped count kept."""

    def __init__(self, limit: int = DEFAULT_STDERR_LIMIT) -> None:
        if limit < 0:
            raise ValueError("limit must not be negative")
        self.limit = limit
        self._data = bytearray()
        self.dropped = 0

    def append(self, chunk: bytes) -> None:
        if not chunk:
            return
        if self.limit == 0:
            self.dropped += len(chunk)
            return
        if len(chunk) >= self.limit:
            self.dropped += len(self._data) + len(chunk) - self.limit
            self._data = bytearray(chunk[-self.limit:])
            return
        self._data.extend(chunk)
        excess = len(self._data) - self.limit
        if excess > 0:
            self.dropped += excess
            del self._data[:excess]

    @property
    def text(self) -> str:
        return self._data.decode("utf-8", errors="replace")

    def __len__(self) -> int:
        return len(self._data)


def _check_encoding(encoding: str) -> str:
    if encoding not in ENCODINGS:
        raise ValueError(f"unsupported position encoding: {encoding!r}")
    return encoding


def _units(char: str, encoding: str) -> int:
    if encoding == "utf-16":
        return 2 if ord(char) > 0xFFFF else 1
    if encoding == "utf-8":
        return len(char.encode("utf-8"))
    return 1


def _line_starts(text: str) -> list[int]:
    starts = [0]
    for index, char in enumerate(text):
        if char == "\n":
            starts.append(index + 1)
    return starts


def _line_end(text: str, line_start: int, next_start: int | None) -> int:
    end = len(text) if next_start is None else next_start - 1  # before the '\n'
    if end > line_start and text[end - 1] == "\r":
        end -= 1
    return end


def position_from_offset(text: str, offset: int, encoding: str = "utf-16") -> dict[str, int]:
    """Convert a Python string offset to an LSP `{"line", "character"}` position in `encoding` units."""
    _check_encoding(encoding)
    offset = max(offset, 0)
    offset = min(offset, len(text))
    starts = _line_starts(text)
    line = 0
    lo, hi = 0, len(starts) - 1
    while lo <= hi:
        mid = (lo + hi) // 2
        if starts[mid] <= offset:
            line = mid
            lo = mid + 1
        else:
            hi = mid - 1
    start = starts[line]
    end = _line_end(text, start, starts[line + 1] if line + 1 < len(starts) else None)
    target = min(offset, end)
    units = 0
    for index in range(start, target):
        units += _units(text[index], encoding)
    return {"line": line, "character": units}


def offset_from_position(text: str, position: Mapping[str, int], encoding: str = "utf-16") -> int:
    """Convert an LSP position in `encoding` units to a Python string offset, clamped to the line."""
    _check_encoding(encoding)
    starts = _line_starts(text)
    line = int(position.get("line", 0))
    line = max(line, 0)
    if line >= len(starts):
        return len(text)
    start = starts[line]
    end = _line_end(text, start, starts[line + 1] if line + 1 < len(starts) else None)
    wanted = int(position.get("character", 0))
    if wanted <= 0:
        return start
    units = 0
    index = start
    while index < end:
        size = _units(text[index], encoding)
        if units + size > wanted:
            break
        units += size
        index += 1
    return index


def range_from_offsets(text: str, start: int, end: int, encoding: str = "utf-16") -> dict[str, dict[str, int]]:
    """An LSP range for two Python string offsets in `text`."""
    _check_encoding(encoding)
    if end < start:
        start, end = end, start
    start, end = max(0, start), min(len(text), end)
    return {
        "start": position_from_offset(text, start, encoding),
        "end": position_from_offset(text, end, encoding),
    }


def file_uri(path: str | Path) -> str:
    return Path(path).resolve().as_uri()


def uri_to_path(uri: str) -> Path:
    parsed = urlparse(uri)
    if parsed.scheme != "file":
        raise ValueError(f"not a file URI: {uri!r}")
    return Path(unquote(parsed.path))


def _uri_for(path_or_uri: str | Path) -> str:
    if isinstance(path_or_uri, Path):
        return file_uri(path_or_uri)
    if "://" in path_or_uri:
        return path_or_uri
    return file_uri(path_or_uri)


@dataclass
class _Document:
    text: str
    language_id: str
    version: int


@dataclass
class _Pending:
    future: asyncio.Future[Any]
    method: str


@dataclass
class _ServerRequest:
    id: Any
    method: str


@dataclass
class _Outgoing:
    message: dict[str, Any]
    future: asyncio.Future[None]


def _estimate_json_size(value: Any, depth: int = 0) -> int:
    """A cheap upper-ish estimate of the encoded UTF-8 size, used only to pick a thread."""
    if depth > 64:
        return 1024
    if isinstance(value, str):
        return len(value) * 4 + 2
    if isinstance(value, dict):
        total = 2
        for key, item in value.items():
            total += len(str(key)) * 4 + 4 + _estimate_json_size(item, depth + 1)
        return total
    if isinstance(value, (list, tuple)):
        total = 2
        for item in value:
            total += _estimate_json_size(item, depth + 1) + 1
        return total
    if isinstance(value, (int, float, bool)) or value is None:
        return 16
    return len(str(value)) * 4 + 2


def _encode_message_frame(message: dict[str, Any]) -> bytes:
    body = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body


class LspClient:
    """One language server process spoken to over stdio."""

    def __init__(
        self,
        argv: Sequence[str],
        cwd: str | Path,
        env: Mapping[str, str] | None = None,
        *,
        name: str = "language server",
        request_timeout: float = DEFAULT_REQUEST_TIMEOUT,
        stderr_limit: int = DEFAULT_STDERR_LIMIT,
        initialization_options: Any = None,
        settings: Mapping[str, Any] | None = None,
        position_encoding: str = "utf-16",
        on_notification: Callable[[str, Any], Any] | None = None,
        on_progress: Callable[[Any, dict[str, Any]], Any] | None = None,
        on_server_status: Callable[[dict[str, Any]], Any] | None = None,
        on_diagnostics: Callable[[str, list[dict[str, Any]]], Any] | None = None,
        on_diagnostics_refresh: Callable[[], Any] | None = None,
        on_exit: Callable[[int | None], Any] | None = None,
    ) -> None:
        self.argv = [str(part) for part in argv]
        self.cwd = str(cwd)
        self.env = dict(env) if env is not None else None
        self.name = name
        self.request_timeout = request_timeout
        self.stderr = BoundedLog(stderr_limit)
        self.initialization_options = initialization_options
        self.settings: dict[str, Any] = dict(settings or {})
        self.position_encoding = _check_encoding(position_encoding)
        self.on_notification = on_notification
        self.on_progress = on_progress
        self.on_server_status = on_server_status
        self.on_diagnostics = on_diagnostics
        self.on_diagnostics_refresh = on_diagnostics_refresh
        self.on_exit = on_exit

        self._process: asyncio.subprocess.Process | None = None
        self._outbox: asyncio.Queue[_Outgoing] = asyncio.Queue()
        self._outbox_closed = False
        self._next_id = 1
        self._pending: dict[Any, _Pending] = {}
        self._server_requests: dict[Any, _ServerRequest] = {}
        self._tasks: list[asyncio.Task[Any]] = []
        self._background: set[asyncio.Task[Any]] = set()
        self._closing = False
        self._closed = False
        self._started = False
        self.exited = asyncio.Event()
        self.returncode: int | None = None
        self.protocol_error: LspError | None = None

        self.initialized = False
        self.server_capabilities: dict[str, Any] = {}
        self.server_info: dict[str, Any] = {}
        self.documents: dict[str, _Document] = {}
        self.diagnostics: dict[str, list[dict[str, Any]]] = {}
        self.diagnostics_versions: dict[str, int | None] = {}
        self.progress: dict[Any, dict[str, Any]] = {}
        self.progress_tokens: list[Any] = []
        self.server_status: dict[str, Any] = {}
        self.registrations: list[dict[str, Any]] = []
        self._refresh_count = 0
        self._refresh_cond = asyncio.Condition()
        self._last_message: dict[str, Any] | None = None

    # --- process and framing -----------------------------------------------------------------------------------

    @property
    def process(self) -> asyncio.subprocess.Process | None:
        return self._process

    @property
    def pid(self) -> int | None:
        return self._process.pid if self._process is not None else None

    @property
    def pgid(self) -> int | None:
        return self.pid

    @property
    def owns_process_group(self) -> bool:
        return self._process is not None

    @property
    def stderr_text(self) -> str:
        return self.stderr.text

    async def start(self) -> None:
        """Spawn the server in its own process group and start reading its streams."""
        if self._started:
            raise LspError("LSP client already started")
        self._started = True
        try:
            self._process = await asyncio.create_subprocess_exec(
                *self.argv,
                cwd=self.cwd,
                env=self.env,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
                start_new_session=True,
            )
        except OSError as error:
            self._started = False
            raise LspProcessError(f"could not start {self.name}: {error}") from error
        self._tasks = [
            asyncio.create_task(self._read_stdout(), name="lsp-stdout"),
            asyncio.create_task(self._read_stderr(), name="lsp-stderr"),
            asyncio.create_task(self._writer_loop(), name="lsp-writer"),
            asyncio.create_task(self._wait_process(), name="lsp-exit"),
        ]

    async def __aenter__(self) -> Self:
        await self.start()
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: types.TracebackType | None,
    ) -> None:
        await self.shutdown()

    def _kill_group(self, sig: int = signal.SIGKILL) -> None:
        """Signal the whole process group, including members left after the leader exited."""
        process = self._process
        if process is None:
            return
        try:
            os.killpg(process.pid, sig)
        except (ProcessLookupError, PermissionError):
            if process.returncode is None:
                with contextlib.suppress(ProcessLookupError):
                    process.send_signal(sig)

    def kill_process_group(self, sig: int = signal.SIGKILL) -> None:
        """Signal the server's whole process group (the client created it as leader)."""
        self._kill_group(sig)

    async def wait_exit(self, timeout: float | None = None) -> int | None:
        """Wait for the server process to exit and return its exit code."""
        if timeout is None:
            await self.exited.wait()
        else:
            await asyncio.wait_for(self.exited.wait(), timeout)
        return self.returncode

    async def _wait_process(self) -> None:
        process = self._process
        if process is None:
            return
        code = await process.wait()
        self.returncode = code
        self._kill_group(signal.SIGKILL)
        error = LspProcessError(f"{self.name} exited (exit code {code})")
        self._fail_pending(error)
        self._fail_outbox(error)
        self.exited.set()
        self._invoke(self.on_exit, code)

    async def _read_stderr(self) -> None:
        process = self._process
        if process is None or process.stderr is None:
            return
        try:
            while True:
                chunk = await process.stderr.read(64 * 1024)
                if not chunk:
                    break
                self.stderr.append(chunk)
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001 - a stderr reader failure must never take the client down
            with contextlib.suppress(Exception):
                self.stderr.append(b"\n[stderr reader failed]\n")

    async def _read_stdout(self) -> None:
        process = self._process
        if process is None or process.stdout is None:
            return
        buf = bytearray()
        try:
            while True:
                chunk = await process.stdout.read(64 * 1024)
                if not chunk:
                    if not self._closing:
                        code: int | None = self.returncode
                        if code is None:
                            with contextlib.suppress(TimeoutError, Exception):
                                code = await asyncio.wait_for(process.wait(), 2.0)
                        self._fail_pending(LspProcessError(f"{self.name} closed its output before answering (exit code {code})"))
                    else:
                        self._fail_pending(LspProcessError(f"{self.name} connection closed"))
                    return
                buf.extend(chunk)
                while True:
                    body = self._pop_message(buf)
                    if body is None:
                        break
                    if len(body) > DECODE_THREAD_THRESHOLD:
                        message = await asyncio.to_thread(self._decode_message, body)
                    else:
                        message = self._decode_message(body)
                    self._dispatch(message)
        except LspError as error:
            self.protocol_error = error
            self._fail_pending(error)
            self._kill_group(signal.SIGKILL)
        except asyncio.CancelledError:
            raise
        except Exception as error:  # noqa: BLE001 - never leave requests hanging on an unexpected reader failure
            wrapped = LspProtocolError(f"{self.name} reader failed: {error}")
            self.protocol_error = wrapped
            self._fail_pending(wrapped)
            self._kill_group(signal.SIGKILL)

    @staticmethod
    def _pop_message(buf: bytearray) -> bytes | None:
        header_end = buf.find(b"\r\n\r\n")
        header_bytes = header_end + 4
        if header_end < 0:
            if len(buf) > MAX_HEADER_BYTES:
                raise LspProtocolError("LSP header too long (missing Content-Length terminator)")
            return None
        if header_end > MAX_HEADER_BYTES:
            raise LspProtocolError("LSP header too long")
        raw_header = bytes(buf[:header_end])
        length: int | None = None
        for line in raw_header.split(b"\r\n"):
            if not line:
                continue
            key, sep, value = line.partition(b":")
            if not sep:
                raise LspProtocolError(f"malformed LSP header line: {line!r}")
            if key.strip().lower() == b"content-length":
                try:
                    length = int(value.strip())
                except ValueError as error:
                    raise LspProtocolError(f"invalid Content-Length: {value!r}") from error
        if length is None:
            raise LspProtocolError("LSP message has no Content-Length")
        if length < 0 or length > MAX_MESSAGE_BYTES:
            raise LspProtocolError(f"invalid Content-Length: {length}")
        if len(buf) < header_bytes + length:
            return None
        body = bytes(buf[header_bytes:header_bytes + length])
        del buf[:header_bytes + length]
        return body

    def _decode_message(self, body: bytes) -> dict[str, Any]:
        try:
            message = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise LspProtocolError(f"malformed LSP JSON: {error}") from error
        if not isinstance(message, dict):
            raise LspProtocolError("LSP message is not a JSON object")
        return message

    def _dispatch(self, message: dict[str, Any]) -> None:
        if "method" in message:
            method = message["method"]
            if not isinstance(method, str):
                raise LspProtocolError("LSP method is not a string")
            params = message.get("params")
            if "id" in message:
                request = _ServerRequest(id=message["id"], method=method)
                self._server_requests[message["id"]] = request
                self._spawn(self._handle_server_request(request, params))
            else:
                self._handle_notification(method, params)
            return
        if "id" in message and ("result" in message or "error" in message):
            self._handle_response(message)
            return
        raise LspProtocolError("LSP message has neither a method nor a response id/result")

    def _handle_response(self, message: dict[str, Any]) -> None:
        pending = self._pending.pop(message.get("id"), None)
        if pending is None:
            return
        future = pending.future
        if future.done():
            return
        error = message.get("error")
        if error is not None:
            if isinstance(error, dict):
                code = error.get("code")
                future.set_exception(JsonRpcError(
                    code if isinstance(code, int) else None,
                    str(error.get("message", "request failed")),
                    error.get("data"),
                ))
            else:
                future.set_exception(LspProtocolError("invalid JSON-RPC error object"))
            return
        future.set_result(message.get("result"))

    def _handle_notification(self, method: str, params: Any) -> None:
        params = params if isinstance(params, dict) else {}
        if method == "textDocument/publishDiagnostics":
            uri = params.get("uri")
            if isinstance(uri, str):
                items = params.get("diagnostics")
                items = list(items) if isinstance(items, list) else []
                self.diagnostics[uri] = items
                version = params.get("version")
                self.diagnostics_versions[uri] = version if isinstance(version, int) else None
                self._invoke(self.on_diagnostics, uri, items)
        elif method == "$/progress":
            token = params.get("token")
            value = params.get("value")
            if isinstance(value, dict):
                if value.get("kind") == "end":
                    self.progress.pop(token, None)
                else:
                    self.progress[token] = value
                self._invoke(self.on_progress, token, value)
        elif method == "experimental/serverStatus":
            self.server_status = params
            self._invoke(self.on_server_status, params)
        elif method in ("window/showMessage", "window/logMessage"):
            self._last_message = {"method": method, **params}
        elif method == "$/cancelRequest":
            pass
        self._invoke(self.on_notification, method, params if params else None)

    def _handle_server_request_sync(self, request: _ServerRequest, params: Any) -> Any:
        if request.method == "workspace/configuration":
            params = params if isinstance(params, dict) else {}
            items = params.get("items")
            items = items if isinstance(items, list) else []
            return [self._configuration_value(item.get("section") if isinstance(item, dict) else None) for item in items]
        if request.method == "client/registerCapability":
            params = params if isinstance(params, dict) else {}
            registrations = params.get("registrations")
            if isinstance(registrations, list):
                self.registrations.extend(dict(reg) for reg in registrations if isinstance(reg, dict))
            return None
        if request.method == "client/unregisterCapability":
            params = params if isinstance(params, dict) else {}
            unregister = params.get("unregisterations")
            if unregister is None:
                unregister = params.get("unregistrations")
            if isinstance(unregister, list):
                for item in unregister:
                    if not isinstance(item, dict):
                        continue
                    self.registrations = [
                        reg for reg in self.registrations
                        if not (reg.get("id") == item.get("id") and reg.get("method") == item.get("method"))
                    ]
            return None
        if request.method == "window/workDoneProgress/create":
            token = params.get("token") if isinstance(params, dict) else None
            if token not in self.progress_tokens:
                self.progress_tokens.append(token)
            return None
        if request.method == "workspace/diagnostic/refresh":
            self._refresh_count += 1
            self._spawn(self._notify_refresh())
            self._invoke(self.on_diagnostics_refresh)
            return None
        raise JsonRpcError(METHOD_NOT_FOUND, f"Method not found: {request.method}")

    async def _notify_refresh(self) -> None:
        async with self._refresh_cond:
            self._refresh_cond.notify_all()

    async def _handle_server_request(self, request: _ServerRequest, params: Any) -> None:
        try:
            result = self._handle_server_request_sync(request, params)
        except JsonRpcError as error:
            await self._send_response_error(request.id, error.code or INTERNAL_ERROR, error.message, error.data)
            return
        except Exception as error:  # noqa: BLE001 - any handler failure becomes a JSON-RPC error
            await self._send_response_error(request.id, INTERNAL_ERROR, str(error))
            return
        finally:
            self._server_requests.pop(request.id, None)
        with contextlib.suppress(LspError, OSError):
            await self._send({"jsonrpc": "2.0", "id": request.id, "result": result})

    async def _send_response_error(self, request_id: Any, code: int, message: str, data: Any = None) -> None:
        error: dict[str, Any] = {"code": code, "message": message}
        if data is not None:
            error["data"] = data
        with contextlib.suppress(LspError, OSError):
            await self._send({"jsonrpc": "2.0", "id": request_id, "error": error})

    def _configuration_value(self, section: Any) -> Any:
        if not isinstance(section, str) or not section:
            return self.settings
        if section in self.settings:
            return self.settings[section]
        current: Any = self.settings
        for part in section.split("."):
            if not isinstance(current, dict) or part not in current:
                return None
            current = current[part]
        return current

    # --- writing ----------------------------------------------------------------------------------------------

    async def _writer_loop(self) -> None:
        """One writer owns stdin, so frames never interleave even when a drain blocks."""
        while True:
            item = await self._outbox.get()
            try:
                frame = await self._encode_outgoing(item.message)
                process = self._process
                if process is None or process.stdin is None:
                    raise LspProcessError(f"{self.name} is not running")
                if self._outbox_closed:
                    raise LspProcessError(f"{self.name} is closed")
                if process.returncode is not None:
                    raise LspProcessError(f"{self.name} exited (exit code {process.returncode})")
                process.stdin.write(frame)
                await process.stdin.drain()
            except asyncio.CancelledError:
                if not item.future.done():
                    item.future.set_exception(LspProcessError(f"{self.name} was shut down while writing"))
                raise
            except LspError as error:
                if not item.future.done():
                    item.future.set_exception(error)
            except (BrokenPipeError, ConnectionResetError, OSError) as error:
                if not item.future.done():
                    item.future.set_exception(LspProcessError(f"{self.name} closed its input: {error}"))
            except Exception as error:  # noqa: BLE001 - never leave a sender waiting on an encoding failure
                if not item.future.done():
                    item.future.set_exception(LspError(f"could not encode {self.name} message: {error}"))
            else:
                if not item.future.done():
                    item.future.set_result(None)

    async def _encode_outgoing(self, message: dict[str, Any]) -> bytes:
        if _estimate_json_size(message) > ENCODE_THREAD_THRESHOLD:
            return await asyncio.to_thread(_encode_message_frame, message)
        return _encode_message_frame(message)

    async def _send(self, message: dict[str, Any], *, timeout: float | None = None) -> None:
        process = self._process
        if not self._started or process is None or process.stdin is None:
            raise LspProcessError(f"{self.name} is not running")
        if self._outbox_closed:
            raise LspProcessError(f"{self.name} is closed")
        if self.returncode is not None:
            raise LspProcessError(f"{self.name} exited (exit code {self.returncode})")
        loop = asyncio.get_running_loop()
        future: asyncio.Future[None] = loop.create_future()
        self._outbox.put_nowait(_Outgoing(message=message, future=future))
        try:
            if timeout is None:
                await future
            else:
                await asyncio.wait_for(asyncio.shield(future), timeout=max(0.0, timeout))
        except TimeoutError:
            if not future.done():
                future.cancel()
            raise LspTimeoutError(f"{self.name} send timed out") from None
        except asyncio.CancelledError:
            if not future.done():
                future.cancel()
            raise

    async def notify(self, method: str, params: Any = None, *, timeout: float | None = None) -> None:
        """Send a notification; waiting for the write to drain is bounded by the timeout."""
        limit = self.request_timeout if timeout is None else timeout
        message: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        await self._send(message, timeout=limit)

    async def request(self, method: str, params: Any = None, *, timeout: float | None = None) -> Any:
        """Send a request and await its result; one deadline covers send and response.

        On timeout or cancellation the caller returns promptly and `$/cancelRequest` is queued
        in the background, never awaited by the caller.
        """
        limit = self.request_timeout if timeout is None else timeout
        if not self._started or self._process is None:
            raise LspProcessError(f"{self.name} is not started")
        loop = asyncio.get_running_loop()
        deadline = None if limit is None else loop.time() + limit

        def remaining() -> float | None:
            return None if deadline is None else max(0.0, deadline - loop.time())

        request_id = self._allocate_id()
        future: asyncio.Future[Any] = loop.create_future()
        self._pending[request_id] = _Pending(future=future, method=method)
        message: dict[str, Any] = {"jsonrpc": "2.0", "id": request_id, "method": method}
        if params is not None:
            message["params"] = params
        try:
            await self._send(message, timeout=remaining())
        except LspTimeoutError:
            self._pending.pop(request_id, None)
            if not future.done():
                future.cancel()
            self._queue_cancel(request_id)
            raise LspTimeoutError(f"{method} timed out after {limit}s") from None
        except BaseException:
            self._pending.pop(request_id, None)
            if not future.done():
                future.cancel()
            raise
        try:
            return await asyncio.wait_for(asyncio.shield(future), timeout=remaining())
        except TimeoutError:
            self._pending.pop(request_id, None)
            if not future.done():
                future.cancel()
            self._queue_cancel(request_id)
            raise LspTimeoutError(f"{method} timed out after {limit}s") from None
        except asyncio.CancelledError:
            self._pending.pop(request_id, None)
            if not future.done():
                future.cancel()
            self._queue_cancel(request_id)
            raise

    def _allocate_id(self) -> int:
        while self._next_id in self._pending or self._next_id in self._server_requests:
            self._next_id += 1
        request_id = self._next_id
        self._next_id += 1
        return request_id

    def _queue_cancel(self, request_id: Any) -> None:
        if self._closed or self._outbox_closed or self._process is None or self.returncode is not None:
            return

        async def send_cancel() -> None:
            with contextlib.suppress(BaseException):
                await self.notify("$/cancelRequest", {"id": request_id})

        self._spawn(send_cancel())

    def _fail_outbox(self, error: LspError) -> None:
        while True:
            try:
                item = self._outbox.get_nowait()
            except asyncio.QueueEmpty:
                break
            if not item.future.done():
                item.future.set_exception(error)

    def _fail_pending(self, error: LspError) -> None:
        pending = list(self._pending.values())
        self._pending.clear()
        for entry in pending:
            if not entry.future.done():
                entry.future.set_exception(error)

    def _spawn(self, coro: Any) -> asyncio.Task[Any]:
        task = asyncio.create_task(coro)
        self._background.add(task)

        def done(finished: asyncio.Task[Any]) -> None:
            self._background.discard(finished)
            if not finished.cancelled():
                with contextlib.suppress(BaseException):
                    finished.exception()

        task.add_done_callback(done)
        return task

    def _invoke(self, callback: Callable[..., Any] | None, *args: Any) -> None:
        if callback is None:
            return
        try:
            result = callback(*args)
        except Exception:  # noqa: BLE001 - a callback must not break the reader
            return
        if inspect.isawaitable(result):
            self._spawn(result)

    # --- lifecycle --------------------------------------------------------------------------------------------

    async def initialize(
        self,
        *,
        root_uri: str | None = None,
        root_path: str | Path | None = None,
        workspace_folders: Sequence[str | Path | Mapping[str, Any]] | None = None,
        initialization_options: Any = None,
        capabilities: Mapping[str, Any] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        """Run the LSP initialize/initialized handshake and negotiate the position encoding."""
        if self.initialized:
            raise LspError("LSP client already initialized")
        if root_uri is None and root_path is not None:
            root_uri = file_uri(root_path)
        folders: list[dict[str, Any]] | None = None
        if workspace_folders is not None:
            folders = []
            for folder in workspace_folders:
                if isinstance(folder, Mapping):
                    folders.append(dict(folder))
                else:
                    path = Path(folder)
                    folders.append({"uri": file_uri(path), "name": path.resolve().name})
        params: dict[str, Any] = {
            "processId": os.getpid(),
            "clientInfo": {"name": "nexus"},
            "capabilities": dict(capabilities) if capabilities is not None else dict(DEFAULT_CLIENT_CAPABILITIES),
        }
        if root_uri is not None:
            params["rootUri"] = root_uri
        if root_path is not None:
            params["rootPath"] = str(root_path)
        if folders:
            params["workspaceFolders"] = folders
        options = self.initialization_options if initialization_options is None else initialization_options
        if options is not None:
            params["initializationOptions"] = options
        result = await self.request("initialize", params, timeout=timeout)
        if not isinstance(result, dict):
            raise LspProtocolError("initialize returned a non-object result")
        caps = result.get("capabilities")
        if caps is not None and not isinstance(caps, dict):
            raise LspProtocolError("initialize capabilities are not an object")
        self.server_capabilities = dict(caps or {})
        info = result.get("serverInfo")
        self.server_info = dict(info) if isinstance(info, Mapping) else {}
        encoding = self.server_capabilities.get("positionEncoding")
        if encoding is not None:
            if encoding not in ENCODINGS:
                raise LspProtocolError(f"server chose unsupported position encoding {encoding!r}")
            self.position_encoding = encoding
        self.initialized = True
        await self.notify("initialized", {})
        return result

    def configure(self, settings: Mapping[str, Any]) -> None:
        """Replace the settings returned for `workspace/configuration` requests."""
        self.settings = dict(settings)

    async def did_change_configuration(self, settings: Mapping[str, Any] | None = None) -> None:
        if settings is not None:
            self.configure(settings)
        await self.notify("workspace/didChangeConfiguration", {"settings": self.settings})

    # --- documents and diagnostics ------------------------------------------------------------------------------

    async def open_document(
        self,
        path: str | Path,
        text: str,
        *,
        language_id: str = "plaintext",
        version: int = 1,
    ) -> str:
        uri = _uri_for(path)
        await self.notify("textDocument/didOpen", {
            "textDocument": {"uri": uri, "languageId": language_id, "version": version, "text": text},
        })
        self.documents[uri] = _Document(text=text, language_id=language_id, version=version)
        return uri

    async def change_document(
        self,
        path: str | Path,
        *,
        text: str | None = None,
        edits: Sequence[tuple[int, int, str]] | None = None,
        version: int | None = None,
    ) -> None:
        """Send a full (text=) or ranged (edits= as Python offsets into the current text) didChange."""
        uri = _uri_for(path)
        document = self.documents.get(uri)
        if document is None:
            raise LspError(f"document is not open: {uri}")
        if edits is not None:
            if text is not None:
                raise ValueError("pass either text or edits, not both")
            current = document.text
            changes: list[dict[str, Any]] = []
            for start, end, replacement in edits:
                if not isinstance(start, int) or not isinstance(end, int):
                    raise TypeError("edit offsets must be integers")
                if start < 0 or end < start or end > len(current):
                    raise ValueError(f"edit offsets out of range: {start}..{end} in {len(current)}")
                changes.append({
                    "range": range_from_offsets(current, start, end, self.position_encoding),
                    "text": replacement,
                })
                current = current[:start] + replacement + current[end:]
        elif text is not None:
            changes = [{"text": text}]
            current = text
        else:
            raise ValueError("pass text or edits")
        new_version = document.version + 1 if version is None else version
        await self.notify("textDocument/didChange", {
            "textDocument": {"uri": uri, "version": new_version},
            "contentChanges": changes,
        })
        self.documents[uri] = _Document(text=current, language_id=document.language_id, version=new_version)

    async def close_document(self, path: str | Path) -> None:
        uri = _uri_for(path)
        await self.notify("textDocument/didClose", {"textDocument": {"uri": uri}})
        self.documents.pop(uri, None)

    async def pull_diagnostics(
        self,
        path: str | Path,
        *,
        identifier: str | None = None,
        previous_result_id: str | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        uri = _uri_for(path)
        params: dict[str, Any] = {"textDocument": {"uri": uri}}
        if identifier is not None:
            params["identifier"] = identifier
        if previous_result_id is not None:
            params["previousResultId"] = previous_result_id
        result = await self.request("textDocument/diagnostic", params, timeout=timeout)
        return result if isinstance(result, dict) else {"kind": "full", "items": result}

    async def workspace_diagnostics(
        self,
        previous_result_ids: Sequence[Mapping[str, Any]] | None = None,
        *,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {}
        if previous_result_ids is not None:
            params["previousResultIds"] = [dict(item) for item in previous_result_ids]
        result = await self.request("workspace/diagnostic", params, timeout=timeout)
        return result if isinstance(result, dict) else {"items": []}

    @property
    def diagnostics_refresh_count(self) -> int:
        return self._refresh_count

    async def wait_for_diagnostics_refresh(self, *, since: int | None = None, timeout: float | None = None) -> int:
        """Wait until the server sends `workspace/diagnostic/refresh` after count `since`."""
        target = self._refresh_count if since is None else since
        if timeout is None:
            async with self._refresh_cond:
                while self._refresh_count <= target:
                    await self._refresh_cond.wait()
        else:
            async def _wait() -> None:
                async with self._refresh_cond:
                    while self._refresh_count <= target:
                        await self._refresh_cond.wait()
            await asyncio.wait_for(_wait(), timeout)
        return self._refresh_count

    # --- shutdown ---------------------------------------------------------------------------------------------

    async def shutdown(self, timeout: float = 5.0) -> None:
        """Politely shut the server down within `timeout`, then make sure its whole group is gone."""
        if self._closed:
            return
        self._closed = True
        self._closing = True
        loop = asyncio.get_running_loop()
        deadline = loop.time() + max(0.0, timeout)

        def remaining() -> float:
            return max(0.0, deadline - loop.time())

        process = self._process
        if process is not None:
            try:
                if process.returncode is None:
                    with contextlib.suppress(LspError, OSError, TimeoutError):
                        await self.request("shutdown", None, timeout=remaining())
                    with contextlib.suppress(LspError, OSError, TimeoutError):
                        await self.notify("exit", timeout=remaining())
                    if process.stdin is not None:
                        with contextlib.suppress(Exception):
                            process.stdin.close()
                    if remaining() > 0:
                        with contextlib.suppress(TimeoutError):
                            await asyncio.wait_for(self.exited.wait(), remaining())
                if process.returncode is None:
                    self._kill_group(signal.SIGTERM)
                    if remaining() > 0:
                        with contextlib.suppress(TimeoutError):
                            await asyncio.wait_for(self.exited.wait(), remaining())
                if process.returncode is None:
                    self._kill_group(signal.SIGKILL)
                    with contextlib.suppress(TimeoutError):
                        await asyncio.wait_for(process.wait(), max(remaining(), 0.1))
                self._kill_group(signal.SIGKILL)
                self._fail_pending(LspProcessError(f"{self.name} shut down"))
                self._fail_outbox(LspProcessError(f"{self.name} shut down"))
            finally:
                self._outbox_closed = True
        else:
            self._outbox_closed = True
        for task in list(self._tasks):
            if not task.done():
                task.cancel()
        if self._tasks:
            await asyncio.gather(*self._tasks, return_exceptions=True)
        self._tasks = []
        self._fail_outbox(LspProcessError(f"{self.name} shut down"))
        background = list(self._background)
        for task in background:
            if not task.done():
                task.cancel()
        if background:
            await asyncio.gather(*background, return_exceptions=True)
        self._background.clear()
        self._kill_group(signal.SIGKILL)
        self.exited.set()
