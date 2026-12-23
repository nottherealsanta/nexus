"""Tests for the standalone asyncio LSP client (step 16.1)."""
from __future__ import annotations

import asyncio
import contextlib
import os
import shutil
import signal
import sys
import threading
from pathlib import Path

import pytest

from nexus.lsp.client import (
    LspClient,
    LspError,
    LspProcessError,
    LspProtocolError,
    LspTimeoutError,
    file_uri,
    offset_from_position,
    position_from_offset,
    range_from_offsets,
    uri_to_path,
)

FAKE_SERVER = Path(__file__).with_name("lsp_fake_server.py")


def make_client(tmp_path: Path, **kwargs) -> LspClient:
    env = dict(os.environ)
    env.update(kwargs.pop("extra_env", {}))
    return LspClient([sys.executable, str(FAKE_SERVER)], tmp_path, env, **kwargs)


async def wait_until(predicate, timeout: float = 3.0):
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while loop.time() < deadline:
        value = await predicate()
        if value:
            return value
        await asyncio.sleep(0.02)
    raise AssertionError("condition was not met in time")


async def cancel_ids(client: LspClient) -> list:
    async def read():
        return await client.request("test/cancel_log")
    return await wait_until(read)


async def test_split_and_joined_messages(tmp_path):
    notifications = []
    client = make_client(tmp_path, on_notification=lambda method, params: notifications.append((method, params)))
    await client.start()
    try:
        assert await client.request("test/split") == {"split": True}
        assert await client.request("test/ping", {"x": "é😀"}) == {"pong": {"x": "é😀"}}
        assert await client.request("test/joined") == {"joined": True}
        assert await wait_until(lambda: asyncio.sleep(0, result=("test/notification", {"n": 1}) in notifications))
        # Messages arriving in one write and messages split byte-by-byte both parse.
        results = await asyncio.gather(*(client.request("test/split") for _ in range(3)))
        assert all(result == {"split": True} for result in results)
    finally:
        await client.shutdown()


def test_position_encoding_non_ascii_and_emoji():
    text = "a😀é\nβ😀z\r\nend"
    # Offsets in Python code points.
    emoji = text.index("😀")
    after_emoji = emoji + 1
    accented = text.index("é")
    line2 = text.index("β")
    line2_emoji = text.index("😀", line2)
    line2_z = text.index("z")

    assert position_from_offset(text, emoji) == {"line": 0, "character": 1}
    assert position_from_offset(text, after_emoji) == {"line": 0, "character": 3}  # emoji is 2 UTF-16 units
    assert position_from_offset(text, accented) == {"line": 0, "character": 3}
    assert position_from_offset(text, accented + 1) == {"line": 0, "character": 4}
    assert position_from_offset(text, line2) == {"line": 1, "character": 0}
    assert position_from_offset(text, line2_emoji) == {"line": 1, "character": 1}
    assert position_from_offset(text, line2_z) == {"line": 1, "character": 3}
    assert position_from_offset(text, len(text)) == {"line": 2, "character": 3}

    assert position_from_offset(text, after_emoji, "utf-8") == {"line": 0, "character": 5}
    assert position_from_offset(text, after_emoji, "utf-32") == {"line": 0, "character": 2}
    assert position_from_offset(text, line2_z, "utf-8") == {"line": 1, "character": 6}
    assert position_from_offset(text, line2_z, "utf-32") == {"line": 1, "character": 2}

    for encoding in ("utf-16", "utf-8", "utf-32"):
        for offset in (0, emoji, after_emoji, accented, accented + 1, line2, line2_emoji, line2_z, len(text)):
            position = position_from_offset(text, offset, encoding)
            assert offset_from_position(text, position, encoding) == offset, encoding

    # Character past the end clamps to the line end; the trailing \r is not counted.
    assert offset_from_position(text, {"line": 0, "character": 999}) == text.index("\n")
    assert offset_from_position(text, {"line": 1, "character": 999}) == text.index("\r", line2)
    assert offset_from_position(text, {"line": 99, "character": 0}) == len(text)
    assert range_from_offsets(text, after_emoji, line2_z) == {
        "start": {"line": 0, "character": 3},
        "end": {"line": 1, "character": 3},
    }


def test_file_uri_round_trip(tmp_path):
    path = tmp_path / "a b" / "é.py"
    path.parent.mkdir()
    path.write_text("x = 1\n")
    uri = file_uri(path)
    assert uri.startswith("file://")
    assert uri_to_path(uri) == path.resolve()
    with pytest.raises(ValueError):
        uri_to_path("untitled:1")


async def test_ranged_changes_with_emoji_and_negotiated_utf8(tmp_path):
    client = make_client(tmp_path)
    await client.start()
    try:
        path = tmp_path / "sample.py"
        text = "x = '😀é'\ny = 1\n"
        await client.open_document(path, text, language_id="python")
        assert client.position_encoding == "utf-16"
        emoji_start = text.index("😀")
        # Replace the emoji and the accented char with a two-character string.
        await client.change_document(path, edits=[(emoji_start, emoji_start + 2, "AB")])
        await client.close_document(path)
        records = await client.request("test/documents")
        open_record, change_record, close_record = records
        assert open_record["method"] == "textDocument/didOpen"
        assert open_record["params"]["textDocument"]["languageId"] == "python"
        assert open_record["params"]["textDocument"]["text"] == text
        assert change_record["method"] == "textDocument/didChange"
        assert change_record["params"]["textDocument"]["version"] == 2
        change = change_record["params"]["contentChanges"][0]
        assert change == {
            "range": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 8}},
            "text": "AB",
        }
        assert client.documents == {}
        assert close_record["method"] == "textDocument/didClose"
    finally:
        await client.shutdown()

    utf8_client = make_client(tmp_path, extra_env={"FAKE_POSITION_ENCODING": "utf-8"})
    await utf8_client.start()
    try:
        result = await utf8_client.initialize(root_path=tmp_path)
        assert result["serverInfo"]["name"] == "fake-lsp"
        assert utf8_client.server_capabilities["positionEncoding"] == "utf-8"
        assert utf8_client.position_encoding == "utf-8"
        path = tmp_path / "sample.py"
        text = "x = '😀é'\n"
        await utf8_client.open_document(path, text)
        emoji = text.index("😀")
        await utf8_client.change_document(path, edits=[(emoji, emoji + 1, "Z")])
        records = await utf8_client.request("test/documents")
        change = records[1]["params"]["contentChanges"][0]
        # 'x = \'' is 5 bytes; the emoji is 4 UTF-8 bytes.
        assert change["range"] == {
            "start": {"line": 0, "character": 5},
            "end": {"line": 0, "character": 9},
        }
        # Full-text changes still work.
        await utf8_client.change_document(path, text="new\n")
        records = await utf8_client.request("test/documents")
        full = records[2]["params"]["contentChanges"]
        assert full == [{"text": "new\n"}]
        assert utf8_client.documents[file_uri(path)].text == "new\n"
        assert utf8_client.documents[file_uri(path)].version == 3
    finally:
        await utf8_client.shutdown()


async def test_initialize_sends_capabilities_and_options(tmp_path):
    client = make_client(tmp_path, initialization_options={"python": {"x": 1}})
    await client.start()
    try:
        result = await client.initialize(root_path=tmp_path, workspace_folders=[tmp_path])
        assert result["capabilities"] == {}
        init = (await client.request("test/documents"))  # server records docs only; initialize params kept server-side
        assert init == []
        assert client.initialized is True
        assert client.position_encoding == "utf-16"
        with pytest.raises(LspError):
            await client.initialize()
    finally:
        await client.shutdown()


async def test_cancellation_sends_cancel_request_and_keeps_server(tmp_path):
    client = make_client(tmp_path)
    await client.start()
    try:
        task = asyncio.create_task(client.request("test/slow"))
        await asyncio.sleep(0.05)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
        ids = await cancel_ids(client)
        assert len(ids) >= 1
        assert await client.request("test/ping", "after-cancel") == {"pong": "after-cancel"}
    finally:
        await client.shutdown()


async def test_crash_mid_request_fails_all_pending(tmp_path):
    client = make_client(tmp_path)
    await client.start()
    try:
        slow = asyncio.create_task(client.request("test/slow"))
        crash = asyncio.create_task(client.request("test/crash"))
        await asyncio.sleep(0.05)
        results = await asyncio.gather(slow, crash, return_exceptions=True)
        assert all(isinstance(result, LspProcessError) for result in results), results
        await asyncio.wait_for(client.exited.wait(), 2.0)
        assert client.returncode == 3
        with pytest.raises(LspProcessError):
            await client.request("test/ping", "after-crash")
    finally:
        await client.shutdown()


async def test_malformed_output_fails_request_and_kills_server(tmp_path):
    client = make_client(tmp_path)
    await client.start()
    try:
        pid = client.pid
        with pytest.raises(LspProtocolError):
            await client.request("test/malformed_json", timeout=2.0)
        assert client.protocol_error is not None
        await asyncio.wait_for(client.exited.wait(), 2.0)
        assert pid is not None
        with pytest.raises(ProcessLookupError):
            os.kill(pid, 0)
    finally:
        await client.shutdown()


async def test_bad_header_is_malformed(tmp_path):
    client = make_client(tmp_path)
    await client.start()
    try:
        with pytest.raises(LspProtocolError):
            await client.request("test/bad_header", timeout=2.0)
        assert "Content-Length" in str(client.protocol_error)
    finally:
        await client.shutdown()


async def test_unanswered_request_times_out_and_cancels(tmp_path):
    client = make_client(tmp_path, request_timeout=0.15)
    await client.start()
    try:
        with pytest.raises(LspTimeoutError):
            await client.request("test/slow")
        ids = await cancel_ids(client)
        assert len(ids) >= 1
        assert await client.request("test/ping") == {"pong": None}
    finally:
        await client.shutdown()


async def test_server_requests_are_answered(tmp_path):
    refreshes = []
    client = make_client(tmp_path, settings={"python": {"x": 1}, "nested": {"key": "v"}},
                         on_diagnostics_refresh=lambda: refreshes.append(True))
    await client.start()
    try:
        await client.initialize(root_path=tmp_path)
        assert await client.request("test/server_requests") == "sent"
        result = await client.request("test/answers", timeout=3.0)
        assert result["complete"] is True
        answers = result["answers"]
        assert answers["workspace/configuration"]["result"] == [{"x": 1}, "v", None, {"python": {"x": 1}, "nested": {"key": "v"}}]
        assert answers["client/registerCapability"]["result"] is None
        assert client.registrations[0]["id"] == "reg-1"
        assert answers["window/workDoneProgress/create"]["result"] is None
        assert "tok-1" in client.progress_tokens
        assert answers["workspace/diagnostic/refresh"]["result"] is None
        assert answers["custom/unknownMethod"]["error"]["code"] == -32601
        assert answers["custom/unknownMethod"]["result"] is None
        assert client.diagnostics_refresh_count == 1
        assert await client.wait_for_diagnostics_refresh(since=0, timeout=1.0) == 1
        assert refreshes == [True]

        client.configure({"python": {"x": 2}})
        assert await client.request("test/server_requests") == "sent"
        result = await client.request("test/answers", timeout=3.0)
        assert result["complete"] is True
        assert result["answers"]["workspace/configuration"]["result"][0] == {"x": 2}
    finally:
        await client.shutdown()


async def test_progress_server_status_and_notifications(tmp_path):
    seen = []
    progress = []
    statuses = []
    client = make_client(
        tmp_path,
        on_notification=lambda method, params: seen.append((method, params)),
        on_progress=lambda token, value: progress.append((token, value)),
        on_server_status=lambda params: statuses.append(params),
    )
    await client.start()
    try:
        await client.request("test/notify_progress")
        assert client.progress["tok-1"]["kind"] == "report"
        assert client.progress["tok-1"]["message"] == "50%"
        assert client.server_status == {"health": "ok", "quiescent": False}
        assert statuses == [{"health": "ok", "quiescent": False}]
        assert any(method == "$/progress" for method, _ in seen)
        assert any(method == "experimental/serverStatus" for method, _ in seen)
        await client.request("test/joined")
        assert ("test/notification", {"n": 1}) in seen
        await client.request("test/end_progress")
        assert "tok-1" not in client.progress
        assert progress[-1] == ("tok-1", {"kind": "end"})
    finally:
        await client.shutdown()


async def test_push_and_pull_diagnostics(tmp_path):
    pushed = []
    client = make_client(tmp_path, on_diagnostics=lambda uri, items: pushed.append((uri, items)))
    await client.start()
    try:
        await client.initialize(root_path=tmp_path)
        path = tmp_path / "a.py"
        uri = await client.open_document(path, "bad = 1\n", language_id="python")
        assert await client.request("test/push", {"uri": uri}) == "pushed"
        assert client.diagnostics[uri][0]["message"] == "pushed diagnostic 😀"
        assert client.diagnostics_versions[uri] == 2
        assert pushed and pushed[0][0] == uri
        assert pushed[0][1][0]["range"]["end"]["character"] == 4

        pull = await client.pull_diagnostics(path)
        assert pull["kind"] == "full"
        assert pull["resultId"] == "r1"
        assert pull["items"][0]["message"] == f"pulled {uri}"
        unchanged = await client.pull_diagnostics(path, identifier="id", previous_result_id="r1")
        assert unchanged["kind"] == "full"
        workspace = await client.workspace_diagnostics([{"uri": uri, "value": "r1"}])
        assert workspace["items"][0]["resultId"] == "r1"
        await client.close_document(path)
    finally:
        await client.shutdown()


async def test_stderr_is_bounded(tmp_path):
    client = make_client(tmp_path, stderr_limit=1024)
    await client.start()
    try:
        assert await client.request("test/stderr") == "wrote"
        await wait_until(lambda: asyncio.sleep(0, result=len(client.stderr) == 1024))
        assert len(client.stderr) == 1024
        assert client.stderr.dropped == 4096 - 1024
        assert client.stderr_text == "y" * 1024
    finally:
        await client.shutdown()


async def test_shutdown_leaves_no_process(tmp_path):
    client = make_client(tmp_path)
    await client.start()
    await client.initialize(root_path=tmp_path)
    pid = client.pid
    assert pid is not None
    assert client.pgid == pid
    assert client.owns_process_group is True
    assert client.returncode is None
    await client.shutdown()
    assert client.exited.is_set()
    assert client.returncode == 0
    with pytest.raises(ProcessLookupError):
        os.kill(pid, 0)


async def test_shutdown_kills_process_group_and_children(tmp_path):
    client = make_client(tmp_path)
    await client.start()
    try:
        await client.initialize(root_path=tmp_path)
        pid = client.pid
        assert pid is not None

        async def stubborn():
            return await client.request("test/ignore_exit", timeout=2.0)

        assert await stubborn() == "stubborn"
        # A child in the server's process group also goes away with the group.
        assert os.getpgid(pid) == pid
        await client.shutdown(timeout=0.2)
        assert client.exited.is_set()
        with pytest.raises(ProcessLookupError):
            os.kill(pid, 0)
        with pytest.raises(ProcessLookupError):
            os.killpg(pid, 0)
    finally:
        await client.shutdown()


async def test_errors_before_start_and_unknown_method(tmp_path):
    client = make_client(tmp_path)
    with pytest.raises(LspProcessError):
        await client.request("test/ping")
    await client.start()
    try:
        from nexus.lsp.client import JsonRpcError

        with pytest.raises(JsonRpcError) as caught:
            await client.request("test/does_not_exist")
        assert caught.value.code == -32601
    finally:
        await client.shutdown()


@pytest.mark.skipif(shutil.which("ty") is None, reason="ty is not installed")
async def test_real_ty_server_smoke(tmp_path):
    source = "def greet(name: str) -> str:\n    return f'hello {name}'\n\nresult = greet('world')\n"
    path = tmp_path / "sample.py"
    path.write_text(source)
    env = dict(os.environ)
    client = LspClient([shutil.which("ty"), "server"], tmp_path, env, name="ty")
    await client.start()
    try:
        init = await client.initialize(root_uri=file_uri(tmp_path), workspace_folders=[tmp_path], timeout=20.0)
        assert "capabilities" in init
        uri = await client.open_document(path, source, language_id="python")
        symbols = await client.request("textDocument/documentSymbol", {"textDocument": {"uri": uri}}, timeout=20.0)
        names = [item.get("name") for item in symbols if isinstance(item, dict)]
        assert "greet" in names, names
    finally:
        await client.shutdown(timeout=5.0)
    assert client.exited.is_set()
    assert client.pid is not None
    with pytest.raises(ProcessLookupError):
        os.kill(client.pid, 0)


async def assert_process_gone(pid: int, timeout: float = 1.5) -> None:
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while True:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        if loop.time() > deadline:
            raise AssertionError(f"process {pid} is still alive")
        await asyncio.sleep(0.02)


async def test_blocked_stdin_times_out_calls_and_shutdown(tmp_path):
    client = make_client(tmp_path, request_timeout=0.3)
    await client.start()
    loop = asyncio.get_running_loop()
    try:
        assert await client.request("test/stop_reading", timeout=1.0) == "stopped"
        big = "x" * 1_500_000

        started = loop.time()
        with pytest.raises(LspTimeoutError):
            await asyncio.wait_for(client.request("test/huge", {"blob": big}, timeout=0.3), 1.0)
        assert loop.time() - started < 0.9

        started = loop.time()
        with pytest.raises(LspTimeoutError):
            await asyncio.wait_for(
                client.notify("textDocument/didOpen", {
                    "textDocument": {"uri": file_uri(tmp_path / "big.py"), "languageId": "python",
                                     "version": 1, "text": big},
                }, timeout=0.3),
                1.0,
            )
        assert loop.time() - started < 0.9

        started = loop.time()
        with pytest.raises(LspTimeoutError):
            await asyncio.wait_for(client.request("test/ping", "small", timeout=0.3), 1.0)
        assert loop.time() - started < 0.9

        pid = client.pid
        started = loop.time()
        await asyncio.wait_for(client.shutdown(timeout=0.4), 1.5)
        assert loop.time() - started < 1.5
        assert client.exited.is_set()
        assert pid is not None
        await assert_process_gone(pid)
    finally:
        if client.pid is not None and client.returncode is None:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(client.pid, signal.SIGKILL)
        with contextlib.suppress(BaseException):
            await asyncio.wait_for(client.shutdown(timeout=0.1), 0.5)


async def test_children_killed_when_leader_exits(tmp_path):
    # Crash: the leader dies, its child in the same process group must go too.
    client = make_client(tmp_path)
    await client.start()
    child = None
    try:
        child = (await client.request("test/spawn_child", timeout=2.0))["pid"]
        assert client.pid is not None
        assert os.getpgid(child) == client.pid
        with pytest.raises(LspProcessError):
            await client.request("test/crash", timeout=2.0)
        await asyncio.wait_for(client.exited.wait(), 2.0)
        await assert_process_gone(child)
    finally:
        if child is not None:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.kill(child, signal.SIGKILL)
        with contextlib.suppress(BaseException):
            await client.shutdown(timeout=0.2)

    # Normal shutdown: the polite exit must still clean up the group.
    client2 = make_client(tmp_path)
    await client2.start()
    child2 = None
    try:
        child2 = (await client2.request("test/spawn_child", timeout=2.0))["pid"]
        assert client2.pid is not None
        assert os.getpgid(child2) == client2.pid
        await client2.shutdown(timeout=1.0)
        assert client2.exited.is_set()
        await assert_process_gone(child2)
    finally:
        if child2 is not None:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.kill(child2, signal.SIGKILL)
        with contextlib.suppress(BaseException):
            await client2.shutdown(timeout=0.2)


async def test_large_response_then_small_notification_dispatched_in_order(tmp_path, monkeypatch):
    from nexus.lsp import client as client_module

    main_thread = threading.get_ident()
    decodes: list[dict] = []
    real_loads = client_module.json.loads

    def recording_loads(data, *args, **kwargs):
        result = real_loads(data, *args, **kwargs)
        decodes.append({
            "thread": threading.get_ident(),
            "size": len(data),
            "id": result.get("id"),
            "method": result.get("method"),
        })
        return result

    monkeypatch.setattr(client_module.json, "loads", recording_loads)
    seen: list[tuple[str, object]] = []
    notified = asyncio.Event()

    def on_notification(method, params):
        seen.append((method, params))
        if method == "test/after_large":
            notified.set()

    client = make_client(tmp_path, on_notification=on_notification)
    await client.start()
    try:
        result = await client.request("test/large_then_notify", timeout=3.0)
        assert len(result["data"]) == 300_000
        await asyncio.wait_for(notified.wait(), 1.0)
        assert seen == [("test/after_large", {"n": 2})]
        large = [entry for entry in decodes if entry["size"] > 256 * 1024]
        small = [entry for entry in decodes if entry["method"] == "test/after_large"]
        assert len(large) == 1
        assert len(small) == 1
        assert large[0]["thread"] != main_thread
        assert small[0]["thread"] == main_thread
        assert decodes.index(large[0]) < decodes.index(small[0])
    finally:
        await client.shutdown()


async def test_large_outgoing_message_encoded_off_loop(tmp_path, monkeypatch):
    from nexus.lsp import client as client_module

    main_thread = threading.get_ident()
    encodes: list[tuple[int, int]] = []
    real_dumps = client_module.json.dumps

    def recording_dumps(value, *args, **kwargs):
        result = real_dumps(value, *args, **kwargs)
        encodes.append((threading.get_ident(), len(result.encode("utf-8"))))
        return result

    monkeypatch.setattr(client_module.json, "dumps", recording_dumps)
    client = make_client(tmp_path)
    await client.start()
    try:
        blob = "é" * 150_000
        result = await client.request("test/ping", {"blob": blob}, timeout=3.0)
        assert result["pong"]["blob"] == blob
        large = [entry for entry in encodes if entry[1] > 256 * 1024]
        assert large
        assert all(thread != main_thread for thread, _ in large)
    finally:
        await client.shutdown()
