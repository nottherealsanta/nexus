"""Bash's own 12,000-character cap, stored full output and notices."""
import pytest

from nexus.kernels import Kernels
from nexus.tools import DEFAULT_TOOLS, ToolContext
from nexus.tools.bash import run as bash


class Archive:
    def __init__(self):
        self.calls = []

    def __call__(self, **fields):
        self.calls.append(fields)
        return type("Job", (), {"id": "job_1", "size": len(fields["text"]), "dropped": 0})()


async def async_allow(*_):
    return True


@pytest.fixture
async def kernels():
    registry = Kernels()
    yield registry
    await registry.shutdown()


def ctx_for(tmp_path, kernels=None, call_id="call_17"):
    store = (lambda key, text: kernels.store_output("root", key, text)) if kernels else None
    return ToolContext(tmp_path, call_id, store_output=store)


async def test_cap_notice_stored_value_and_archive(tmp_path, kernels):
    archive = Archive()
    out = await bash({"command": "python3 -c \"print('x' * 41_000)\""}, ctx_for(tmp_path, kernels), archive=archive)
    assert len(out) < 12_300
    assert out.rstrip().endswith('(also bash_output job=job_1 offset=0)]')
    assert '[clipped 41,001 → 12,000 chars; full output in code as outputs["bash:call_17"]' in out
    assert archive.calls[0]["text"] == "x" * 41_000 + "\n"
    stored = kernels.items[kernels.main["root"]]
    assert stored.stored["bash:call_17"] == 41_001
    from nexus.tools.base import ToolContext as TC
    res = await kernels.run({"code": "print(outputs['bash:call_17'] == 'x' * 41000 + chr(10), outputs['bash:last'] == outputs['bash:call_17'])"},
                            root="root", caller="root", ctx=TC(tmp_path, "c"), tools=[],
                            approve=lambda *_: True, publish=lambda *_: None)
    assert "True True" in res


async def test_fallback_without_code_tool(tmp_path):
    archive = Archive()
    out = await bash({"command": "python3 -c \"print('x' * 20_000)\""}, ToolContext(tmp_path, "call_1"), archive=archive)
    assert out.endswith('[clipped 20,001 → 12,000 chars; full output: bash_output(job_id="job_1", offset=0)]')


async def test_small_and_unarchived_output(tmp_path):
    assert "clipped" not in await bash({"command": "echo hi"}, ToolContext(tmp_path, "c"), archive=Archive())
    out = await bash({"command": "python3 -c \"print('y' * 20_000)\""}, ToolContext(tmp_path, "c"))
    assert "[clipped 20,001 → 12,000 chars]" in out


async def test_capture_inside_code_stays_raw(tmp_path):
    ctx = ToolContext(tmp_path, "c", model_visible=False)
    out = await bash({"command": "python3 -c \"print('z' * 20_000)\"", "capture": True}, ctx, archive=Archive())
    assert len(out) == 20_001 and "clipped" not in out


async def test_failing_test_output_is_filtered_and_raw_is_stored(tmp_path, kernels):
    noise = "".join(f"test tests::case_{i} ... ok\n" for i in range(300))
    raw = (noise + "---- tests::broken stdout ----\nthread 'tests::broken' panicked at src/lib.rs:42:5:\n"
           "assertion failed: left == right\n" + noise + "test result: FAILED. 300 passed; 1 failed\n")
    (tmp_path / "log.txt").write_text(raw)
    archive = Archive()
    out = await bash({"command": "cat log.txt # cargo test"}, ctx_for(tmp_path, kernels), archive=archive) if False else None
    script = tmp_path / "cargo"
    script.write_text(f"#!/bin/sh\ncat {tmp_path}/log.txt\nexit 101\n")
    script.chmod(0o755)
    out = await bash({"command": "./cargo test"}, ctx_for(tmp_path, kernels), archive=archive)
    assert "src/lib.rs:42" in out and "tests::broken" in out
    assert len(out) < len(raw) and "[filtered " in out and 'outputs["bash:call_17"]' in out
    assert archive.calls[0]["text"] == raw
    refs = kernels.items[kernels.main["root"]].stored
    assert refs["bash:call_17"] == len(raw)


async def test_code_cell_output_is_not_stored_and_does_not_wait(tmp_path, kernels):
    import asyncio
    import time

    calls = []

    async def never(key, text):
        calls.append(key)
        await asyncio.sleep(5)

    ctx = ToolContext(tmp_path, "c", model_visible=False, store_output=never)
    started = time.monotonic()
    out = await bash({"command": "python3 -c \"print('q' * 20_000)\""}, ctx, archive=Archive())
    assert time.monotonic() - started < 1 and not calls
    assert out.endswith('[clipped 20,001 → 12,000 chars; full output: bash_output(job_id="job_1", offset=0)]')
    started = time.monotonic()
    result = await kernels.run({"code": "p = await bash(command='python3 -c \"print(\\'q\\' * 20000)\"')\n"
                               "print(len(p), 'clipped' in p)"}, root="root", caller="root",
                               ctx=ToolContext(tmp_path, "outer"), tools=list(DEFAULT_TOOLS[:-1]),
                               approve=async_allow, publish=lambda *_: None)
    assert time.monotonic() - started < 1.5 and "12072 True" in result


async def test_archive_dropped_prefix_is_reported(tmp_path, kernels):
    class ShortArchive(Archive):
        def __call__(self, **fields):
            job = super().__call__(**fields)
            job.dropped = 5000
            return job

    out = await bash({"command": "python3 -c \"print('w' * 20_000)\""}, ctx_for(tmp_path, kernels), archive=ShortArchive())
    assert out.endswith('(also bash_output job=job_1 offset=0; retained prefix, 5,000 characters dropped)]')
    out = await bash({"command": "python3 -c \"print('w' * 20_000)\""}, ToolContext(tmp_path, "c"), archive=ShortArchive())
    assert out.endswith('full output: bash_output(job_id="job_1", offset=0; retained prefix, 5,000 characters dropped)]')
