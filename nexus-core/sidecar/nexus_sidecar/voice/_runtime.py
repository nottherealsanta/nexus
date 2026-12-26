"""Shared runtime hardening for isolated model workers; no model/cache access."""
from __future__ import annotations

import os
import threading
import contextlib
import ipaddress
import socket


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


def _loopback(host) -> bool:
    if host is None or host == "":
        return True
    text = str(host).split("%", 1)[0]
    if text == "localhost" or text.endswith(".localhost"):
        return True
    try:
        return ipaddress.ip_address(text).is_loopback
    except ValueError:
        return False


_ORIGINAL_GETADDRINFO = socket.getaddrinfo
_ORIGINAL_CREATE_CONNECTION = socket.create_connection
_ORIGINAL_CONNECT = socket.socket.connect
_ORIGINAL_CONNECT_EX = socket.socket.connect_ex


def _guarded_getaddrinfo(host, *args, **kwargs):
    if not _loopback(host):
        raise socket.gaierror(socket.EAI_NONAME, "voice worker network access is disabled")
    return _ORIGINAL_GETADDRINFO(host, *args, **kwargs)


def _guarded_create_connection(address, *args, **kwargs):
    if not _loopback(address[0] if address else None):
        raise OSError("voice worker network access is disabled")
    return _ORIGINAL_CREATE_CONNECTION(address, *args, **kwargs)


def _guarded_connect(self, address):
    if self.family == socket.AF_UNIX or _loopback(address[0] if isinstance(address, tuple) else address):
        return _ORIGINAL_CONNECT(self, address)
    raise OSError("voice worker network access is disabled")


def _guarded_connect_ex(self, address):
    if self.family == socket.AF_UNIX or _loopback(address[0] if isinstance(address, tuple) else address):
        return _ORIGINAL_CONNECT_EX(self, address)
    return 1


@contextlib.contextmanager
def network_guard():
    """Block non-loopback DNS and Python socket connections in this worker process."""
    socket.getaddrinfo = _guarded_getaddrinfo
    socket.create_connection = _guarded_create_connection
    socket.socket.connect = _guarded_connect
    socket.socket.connect_ex = _guarded_connect_ex
    try:
        yield
    finally:
        socket.getaddrinfo = _ORIGINAL_GETADDRINFO
        socket.create_connection = _ORIGINAL_CREATE_CONNECTION
        socket.socket.connect = _ORIGINAL_CONNECT
        socket.socket.connect_ex = _ORIGINAL_CONNECT_EX
