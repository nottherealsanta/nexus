"""Explicit installation and daemon status for the LFM voice."""
from __future__ import annotations

import json
import os
import subprocess

from ... import daemon
from ...client import Client
from .supervisor import voice_dir


def init() -> int:
    directory = voice_dir()
    if not (directory / "pyproject.toml").is_file():
        raise ValueError(f"LFM voice project not found: {directory}")
    env = os.environ.copy()
    env.pop("HF_HUB_OFFLINE", None)
    env.pop("TRANSFORMERS_OFFLINE", None)
    try:
        result = subprocess.run(["uv", "sync"], cwd=directory, env=env, check=False)
        if result.returncode:
            return result.returncode
        return subprocess.run(["uv", "run", "python", "-m", "lfm_voice", "download"],
                              cwd=directory, env=env, check=False).returncode
    except FileNotFoundError as exc:
        raise ValueError("uv is not installed") from exc


async def status() -> int:
    found = daemon.discover()
    if found is None:
        print("LFM voice: Core is not running")
        return 1
    client = Client(found["url"], found["token"])
    try:
        result = await client.call("GET", "/api/manager/lfm")
    finally:
        await client.close()
    print(json.dumps(result, indent=2))
    return 0
