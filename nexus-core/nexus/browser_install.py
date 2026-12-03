"""Pinned Chrome for Testing ("Nexus Chromium"): install, verify, and the browser paths.

Nexus does not bundle a browser. `nexus browser init` (or the consented Settings >
Browser download, `POST /api/browser/install`) fetches one pinned Chrome for Testing
build into `$NEXUS10_HOME/browser/chromium/<version>/`. Chrome for Testing publishes
no sidecar checksum, so the download is verified against the GCS object metadata
(`size` and `md5Hash`). The install is atomic: download and unzip into a temporary
folder beside the destination, verify, then rename it into place. A failed install
leaves a `.failed` marker (state `broken`) and removes its temporary files.

The profile (`$NEXUS10_HOME/browser/profile/`) is persistent and shared by every
session. The extension skeleton is packaged with Core and copied to
`$NEXUS10_HOME/browser/extension/` at launch, refreshed when its contents change.

Nexus only downloads on this explicit consent path; a browser tool call never
starts a download.
"""
from __future__ import annotations

import asyncio
import base64
import contextlib
import hashlib
import os
import platform
import secrets
import shutil
import stat
import sys
import time
import zipfile
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.parse import quote

import httpx

from .paths import home

VERSION = "158.0.8127.107"
BUCKET = "chrome-for-testing-public"
BASE = f"https://storage.googleapis.com/{BUCKET}"
OBJECT_API = "https://storage.googleapis.com/storage/v1/b/{bucket}/o/{name}"
PROGRESS_BYTES = 1_000_000
PROGRESS_SECONDS = 0.5

PACKAGE_EXTENSION = Path(__file__).with_name("browser_extension")

Progress = Callable[[dict[str, Any]], Any]


@dataclass(frozen=True)
class Build:
    """One Chrome for Testing build: its platform folder, archive name and binary path."""

    platform: str
    archive: str
    binary: tuple[str, ...]


_MAC = ("Google Chrome for Testing.app", "Contents", "MacOS", "Google Chrome for Testing")
_BUILDS: dict[tuple[str, str], Build] = {
    ("darwin", "arm64"): Build("mac-arm64", "chrome-mac-arm64.zip", ("chrome-mac-arm64", *_MAC)),
    ("darwin", "x86_64"): Build("mac-x64", "chrome-mac-x64.zip", ("chrome-mac-x64", *_MAC)),
    ("linux", "x86_64"): Build("linux64", "chrome-linux64.zip", ("chrome-linux64", "chrome")),
    ("linux", "aarch64"): Build("linux-arm64", "chrome-linux-arm64.zip", ("chrome-linux-arm64", "chrome")),
    ("win32", "AMD64"): Build("win64", "chrome-win64.zip", ("chrome-win64", "chrome.exe")),
    ("win32", "x86"): Build("win32", "chrome-win32.zip", ("chrome-win32", "chrome.exe")),
}


class Busy(Exception):
    """An install is already running."""


class VerifyError(Exception):
    """The downloaded archive did not match the published size or md5."""


def build(platform_name: str | None = None, machine: str | None = None) -> Build | None:
    platform_name = platform_name or sys.platform
    machine = machine or platform.machine()
    if platform_name == "win32" and machine not in ("AMD64", "x86"):
        machine = "AMD64"
    return _BUILDS.get((platform_name, machine))


def root() -> Path:
    return home() / "browser"


def chromium_root() -> Path:
    return root() / "chromium"


def install_dir(version: str = VERSION) -> Path:
    return chromium_root() / version


def profile_dir() -> Path:
    return root() / "profile"


def extension_dir() -> Path:
    return root() / "extension"


def binary(version: str = VERSION, build_: Build | None = None) -> Path | None:
    """The installed Nexus Chromium executable, or None."""
    build_ = build_ or build()
    if build_ is None:
        return None
    path = install_dir(version) / Path(*build_.binary)
    return path if path.is_file() else None


def download_url(version: str, build_: Build) -> str:
    return f"{BASE}/{version}/{build_.platform}/{build_.archive}"


def metadata_url(version: str, build_: Build) -> str:
    name = quote(f"{version}/{build_.platform}/{build_.archive}", safe="")
    return OBJECT_API.format(bucket=BUCKET, name=name)


def _failure_marker(version: str = VERSION) -> Path:
    return install_dir(version) / ".failed"


def _write_failure(error: str, version: str = VERSION) -> None:
    with contextlib.suppress(OSError):
        directory = install_dir(version)
        directory.mkdir(parents=True, exist_ok=True)
        _failure_marker(version).write_text(error + "\n", encoding="utf-8")


def disk_status(version: str = VERSION) -> dict[str, Any]:
    """The install as it is on disk: ready, broken (an attempt failed or is partial) or missing."""
    try:
        builds = build()
        directory = install_dir(version)
        found = binary(version, builds)
    except Exception:  # noqa: BLE001 - an unclaimed home must not break status
        return {"state": "missing", "version": version, "path": None}
    if found is not None:
        return {"state": "ready", "version": version, "path": str(found)}
    if directory.exists():
        result: dict[str, Any] = {"state": "broken", "version": version, "path": str(directory)}
        try:
            error = _failure_marker(version).read_text(encoding="utf-8").strip()
        except OSError:
            error = ""
        if error:
            result["error"] = error
        return result
    return {"state": "missing", "version": version, "path": str(directory)}


async def _metadata(client: httpx.AsyncClient, version: str, build_: Build) -> tuple[int, str]:
    response = await client.get(metadata_url(version, build_))
    response.raise_for_status()
    payload = response.json()
    return int(payload["size"]), str(payload["md5Hash"])


def _extract(archive: Path, destination: Path) -> None:
    """Extract, restoring Unix modes and symlinks (zipfile.extractall drops both)."""
    destination.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive) as bundle:
        for info in bundle.infolist():
            target = destination / info.filename
            mode = info.external_attr >> 16
            if info.is_dir():
                target.mkdir(parents=True, exist_ok=True)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            if stat.S_ISLNK(mode):
                target.unlink(missing_ok=True)
                os.symlink(bundle.read(info).decode("utf-8"), target)
            else:
                with bundle.open(info) as source, target.open("wb") as sink:
                    shutil.copyfileobj(source, sink)
                if os.name != "nt" and mode:
                    os.chmod(target, stat.S_IMODE(mode))


class Installer:
    """One install attempt, with the state the API reports while it runs."""

    def __init__(self, *, version: str = VERSION, build_: Build | None = None,
                 client_factory: Callable[[], Any] | None = None) -> None:
        self.version = version
        self.build = build_
        self.client_factory = client_factory
        self.state = "missing"
        self.bytes = 0
        self.total: int | None = None
        self.error: str | None = None
        self.task: asyncio.Task[None] | None = None
        self._last_emit = 0.0
        self._last_emit_bytes = 0

    def active(self) -> bool:
        return self.task is not None and not self.task.done()

    async def _emit(self, publish: Progress | None) -> None:
        if publish is None:
            return
        data: dict[str, Any] = {"state": self.state, "bytes": self.bytes}
        if self.total is not None:
            data["total"] = self.total
        if self.error:
            data["error"] = self.error
        result = publish(data)
        if asyncio.iscoroutine(result):
            await result

    async def _progress(self, publish: Progress | None, received: int) -> None:
        now = time.monotonic()
        if received - self._last_emit_bytes >= PROGRESS_BYTES or now - self._last_emit >= PROGRESS_SECONDS:
            self._last_emit, self._last_emit_bytes = now, received
            await self._emit(publish)

    async def _download(self, client: httpx.AsyncClient, url: str, target: Path,
                        publish: Progress | None) -> tuple[int, str]:
        digest = hashlib.md5()
        received = 0
        with target.open("wb") as sink:
            async with client.stream("GET", url) as response:
                response.raise_for_status()
                async for chunk in response.aiter_bytes():
                    sink.write(chunk)
                    digest.update(chunk)
                    received += len(chunk)
                    self.bytes = received
                    await self._progress(publish, received)
        return received, base64.b64encode(digest.digest()).decode()

    async def run(self, publish: Progress | None = None) -> None:
        """Install the pinned build. Sets `ready` or `broken`; re-raises on failure."""
        self.state, self.bytes, self.total, self.error = "downloading", 0, None, None
        self._last_emit = time.monotonic()
        self._last_emit_bytes = 0
        await self._emit(publish)
        build_ = self.build or build()
        temporary: Path | None = None
        try:
            if build_ is None:
                raise VerifyError(f"Chrome for Testing is not published for {sys.platform}/{platform.machine()}")
            destination = install_dir(self.version)
            if binary(self.version, build_) is not None:
                self.state, self.error = "ready", None
                await self._emit(publish)
                return
            await asyncio.to_thread(chromium_root().mkdir, parents=True, exist_ok=True)
            if destination.exists():
                await asyncio.to_thread(shutil.rmtree, destination, ignore_errors=True)
            temporary = chromium_root() / f".install-{secrets.token_hex(6)}"
            temporary.mkdir(parents=True)
            archive = temporary / build_.archive
            factory = self.client_factory or (lambda: httpx.AsyncClient(
                follow_redirects=True, timeout=httpx.Timeout(30.0, read=300.0)))
            async with factory() as client:
                total, published_md5 = await _metadata(client, self.version, build_)
                self.total = total
                await self._emit(publish)
                received, downloaded_md5 = await self._download(
                    client, download_url(self.version, build_), archive, publish)
            if received != total:
                raise VerifyError(f"downloaded {received} bytes, expected {total}")
            if downloaded_md5 != published_md5:
                raise VerifyError("download checksum did not match the published md5")
            extracted = temporary / "extracted"
            await asyncio.to_thread(_extract, archive, extracted)
            if not (extracted / Path(*build_.binary)).is_file():
                raise VerifyError("the archive does not contain the expected Chrome binary")
            await asyncio.to_thread(shutil.rmtree, destination, ignore_errors=True)
            os.replace(extracted, destination)
            self.state, self.error, self.bytes = "ready", None, total
            self.total = total
            await self._emit(publish)
        except Exception as exc:
            self.state, self.error = "broken", str(exc) or type(exc).__name__
            _write_failure(self.error, self.version)
            await self._emit(publish)
            raise
        finally:
            if temporary is not None:
                await asyncio.to_thread(shutil.rmtree, temporary, ignore_errors=True)


_INSTALLER = Installer()


def installer() -> Installer:
    return _INSTALLER


def status() -> dict[str, Any]:
    """The install state for `GET /api/browser`: missing, downloading, ready or broken."""
    result = disk_status()
    live = _INSTALLER
    if live.active() or live.state == "downloading":
        result = {"state": "downloading", "version": VERSION, "path": result.get("path"),
                  "bytes": live.bytes}
        if live.total is not None:
            result["total"] = live.total
        if live.error:
            result["error"] = live.error
    elif live.state == "broken" and live.error and result["state"] == "missing":
        result.update(state="broken", error=live.error)
    return result


def start(publish: Progress | None = None) -> dict[str, Any]:
    """Begin the consented download; 202/409 behaviour belongs to the caller. Returns the new status."""
    live = _INSTALLER
    if live.active():
        raise Busy("a Nexus Chromium download is already running")
    live.state, live.bytes, live.total, live.error = "downloading", 0, None, None

    async def runner() -> None:
        with contextlib.suppress(Exception):  # the failure is in `status()`/the browser.install event
            await live.run(publish)

    live.task = asyncio.get_running_loop().create_task(runner(), name="browser-install")
    return status()


def _tree_digest(path: Path) -> str:
    digest = hashlib.sha256()
    for item in sorted(path.rglob("*")):
        if item.is_file():
            digest.update(str(item.relative_to(path)).encode())
            digest.update(item.read_bytes())
    return digest.hexdigest()


def packaged_extension() -> Path | None:
    return PACKAGE_EXTENSION if (PACKAGE_EXTENSION / "manifest.json").is_file() else None


def ensure_extension() -> Path | None:
    """Copy the packaged extension to the Nexus home, refreshing it when its contents change."""
    source = packaged_extension()
    destination = extension_dir()
    try:
        if source is None:
            return destination if (destination / "manifest.json").is_file() else None
        marker = destination / ".nexus-digest"
        digest = _tree_digest(source)
        if (destination / "manifest.json").is_file() and marker.is_file() and marker.read_text(
                encoding="utf-8").strip() == digest:
            return destination
        destination.parent.mkdir(parents=True, exist_ok=True)
        temporary = destination.parent / f".extension-{secrets.token_hex(4)}"
        shutil.copytree(source, temporary)
        (temporary / ".nexus-digest").write_text(digest + "\n", encoding="utf-8")
        if destination.exists():
            shutil.rmtree(destination)
        os.replace(temporary, destination)
        return destination
    except OSError:
        return destination if (destination / "manifest.json").is_file() else None


def init() -> int:
    """`nexus browser init`: download and verify Nexus Chromium, printing progress."""
    instance = Installer()

    def progress(data: dict[str, Any]) -> None:
        state, received = data["state"], data.get("bytes", 0)
        total = data.get("total")
        if state == "downloading":
            if total:
                print(f"\r› Downloading Nexus Chromium {VERSION}: {received * 100 // total}% "
                      f"({received / 1_000_000:.1f}/{total / 1_000_000:.1f} MB)", end="", flush=True)
            else:
                print(f"\r› Downloading Nexus Chromium {VERSION}: {received / 1_000_000:.1f} MB",
                      end="", flush=True)
        elif state == "ready":
            print()
        elif state == "broken":
            print(f"\nNexus Chromium install failed: {data.get('error', 'unknown error')}", file=sys.stderr)

    try:
        asyncio.run(instance.run(progress))
    except Exception:  # noqa: BLE001 - `progress` already printed the reason
        return 1
    found = binary()
    print(f"Nexus Chromium {VERSION} installed at {found}.")
    print("It starts with the first browser tool call, headed and minimised on a display host "
          "and headless on a displayless one; its profile and extension live under "
          f"{root()}.")
    return 0
