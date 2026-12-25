"""Shared runtime hardening for isolated model workers; no model/cache access."""
from __future__ import annotations

import os
import threading


def offline_environment() -> None:
    """Set HF offline flags and discard proxy credentials before model imports."""
    for key in (
        "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
        "http_proxy", "https_proxy", "all_proxy", "no_proxy",
        "MOONDREAM_API_KEY", "MOONDREAM_API_BASE_URL",
    ):
        os.environ.pop(key, None)
    os.environ.update({
        "HF_HUB_OFFLINE": "1",
        "TRANSFORMERS_OFFLINE": "1",
        "HF_HUB_DISABLE_TELEMETRY": "1",
        "DO_NOT_TRACK": "1",
        "PYTHONUNBUFFERED": "1",
    })


def parent_watchdog() -> None:
    """Exit if the Rust parent disappears, including while inference is idle."""
    expected = os.environ.get("NEXUS_SIDECAR_PARENT_PID")
    try:
        parent = int(expected) if expected else os.getppid()
    except ValueError:
        parent = os.getppid()

    def watch() -> None:
        while True:
            if os.getppid() != parent:
                os._exit(0)
            threading.Event().wait(1.0)

    threading.Thread(target=watch, name="nexus-parent-watchdog", daemon=True).start()
