"""A job's finish notice leaves out what `bash_output` already returned to the session that gets it."""
import time

import pytest

from nexus.bash_jobs import Job
from nexus.runtime import Runtime
from nexus.tools import ToolContext
from nexus.tools.bash import read_job

OMITTED = "[… earlier output omitted …]"
SEEN = "[… output before this was already returned by bash_output …]"
ALL = "[output already returned by bash_output]"


def _job(output, *, exit_code=0):
    job = Job("job_x", "s", "s", "make", ".", None, time.time())
    job.parts.append(output)
    job.size = len(output)
    job.finished, job.exit_code = time.time(), exit_code
    return job


def _body(job, target="s"):
    lines = Runtime._job_notice(job, target).split("\n")
    assert lines[1].startswith(f"job job_x · {job.status} · exit code {job.exit_code}")
    assert lines[-1] == 'Use bash_output(job_id="job_x") for the retained output.'
    return "\n".join(lines[2:-1])


async def _read(job, tmp_path, *, reader="s", visible=True, **args):
    await read_job(job, args, ToolContext(tmp_path, model_visible=visible), reader=reader)


@pytest.mark.parametrize("output, reads, expected", [
    ("abcdef", [], "abcdef"),
    ("abcdef", [{}], ALL),
    ("abcdef", [{"limit": 2}], f"{SEEN}\ncdef"),
    ("abcdef", [{"offset": 3}], "abcdef"),  # a gap before the read hides nothing
    ("abcdef", [{"limit": 2}, {"offset": 4}], f"{SEEN}\ncdef"),
    ("abcdef", [{"limit": 2}, {"offset": 2, "limit": 2}], f"{SEEN}\nef"),  # adjacent ranges join
    ("é€🙂日本", [{"limit": 3}], f"{SEEN}\n日本"),
    ("a" * 10 + "b" * 4000, [], f"{OMITTED}\n" + "b" * 4000),
    ("a" * 10 + "b" * 4000, [{"limit": 10}], f"{OMITTED}\n" + "b" * 4000),
    ("a" * 10 + "b" * 4000, [{"limit": 12}], f"{SEEN}\n" + "b" * 3998),
])
async def test_the_notice_drops_what_was_already_shown(tmp_path, output, reads, expected):
    job = _job(output)
    for args in reads:
        await _read(job, tmp_path, **args)
    assert _body(job) == expected


@pytest.mark.parametrize("read", [{"visible": False, "capture": True}, {"visible": False}, {"reader": "other"}])
async def test_reads_the_model_did_not_see_suppress_nothing(tmp_path, read):
    job = _job("abcdef")
    await _read(job, tmp_path, **read)
    assert _body(job) == "abcdef"


async def test_a_continuation_gets_the_full_tail_and_a_failure_keeps_its_exit_code(tmp_path):
    job = _job("boom", exit_code=2)
    await _read(job, tmp_path)
    assert _body(job, "continuation") == "boom"
    assert _body(job) == ALL
    assert "exit code 2" in Runtime._job_notice(job, "s")
