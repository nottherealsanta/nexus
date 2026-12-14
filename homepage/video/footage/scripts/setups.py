"""Setup and timed actions used by capture.py (CAPTURES[scene]["setup"] / ["actions"]).

An action runs in the capture process while the clients record: it does what a user or another process would do
(write a file, send a message from "another client", change config) against the scratch Core and workspace.
"""
import json
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable


@dataclass
class Ctx:
    home: Path
    ws: Path
    sid: str
    scene: str
    drive: Callable[..., str]
    api: Callable[..., Any]


def wait_idle(ctx: Ctx, timeout: float = 90.0) -> None:
    end = time.time() + timeout
    time.sleep(1.0)
    while time.time() < end:
        if ctx.api("GET", f"/api/session/{ctx.sid}")["status"] != "busy":
            return
        time.sleep(0.5)


def prompt(ctx: Ctx, text: str) -> None:
    ctx.api("POST", f"/api/session/{ctx.sid}/prompt", {"text": text})


def sh(ctx: Ctx, *cmd: str) -> None:
    subprocess.run(cmd, cwd=ctx.ws, check=True, capture_output=True)
