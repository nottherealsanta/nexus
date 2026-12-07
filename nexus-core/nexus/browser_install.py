"""Pinned Chrome for Testing ("Nexus Browser"): install, verify, and the browser paths.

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
import json
import os
import platform
import plistlib
import secrets
import shutil
import stat
import subprocess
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
ENGINE_VERSION = "0.1.3"
ENGINE_BASE = "https://github.com/nottherealsanta/nexus-browser-engine/releases/download"
ENGINE_BASE_ENV = "NEXUS_BROWSER_ENGINE_BASE"
BUCKET = "chrome-for-testing-public"
BASE = f"https://storage.googleapis.com/{BUCKET}"
OBJECT_API = "https://storage.googleapis.com/storage/v1/b/{bucket}/o/{name}"
PROGRESS_BYTES = 1_000_000
PROGRESS_SECONDS = 0.5

PACKAGE_EXTENSION = Path(__file__).with_name("browser_extension")
PACKAGE_THEME = Path(__file__).with_name("browser_theme")
APP_NAME = "Nexus Browser"
PREPARED_MARK = ".nexus-browser-prepared"  # beside the app: a file inside it would break the seal
PREPARED_RECIPE = "1"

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


def engine_root() -> Path:
    """Where `install.sh` (or `nexus browser init`) unpacks the CEF engine: `$PREFIX/lib/nexus/browser-engine`."""
    prefix = os.environ.get("PREFIX")
    base = Path(prefix).expanduser() if prefix else Path.home() / ".local"
    return base / "lib" / "nexus" / "browser-engine"


def engine_dir(version: str = ENGINE_VERSION) -> Path:
    return engine_root() / version


def installed_engine_binary(version: str = ENGINE_VERSION) -> Path | None:
    """The installed `nexus-browser-engine` executable under `$PREFIX/lib/nexus/browser-engine/<ver>/`, or None."""
    root_dir = engine_dir(version)
    candidates = (
        root_dir / "Nexus Browser Engine.app" / "Contents" / "MacOS" / "nexus-browser-engine",
        root_dir / "nexus-browser-engine",
    )
    for path in candidates:
        if path.is_file():
            return path
    return None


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
    """The installed Nexus Browser executable, or None."""
    build_ = build_ or build()
    if build_ is None:
        return None
    path = install_dir(version) / Path(*build_.binary)
    return path if path.is_file() else None


def _mac_app(build_: Build | None) -> Path | None:
    """The original `.app` inside the extracted archive, relative to the install dir (macOS builds only)."""
    if build_ is None or len(build_.binary) != 5 or not build_.binary[1].endswith(".app"):
        return None
    return Path(build_.binary[0]) / build_.binary[1]


def prepared_binary(version: str = VERSION, build_: Build | None = None) -> Path | None:
    """The branded copy's executable (macOS), or None when it has not been prepared."""
    build_ = build_ or build()
    app = _mac_app(build_)
    if app is None:
        return None
    base = install_dir(version) / app.parent
    path = base / f"{APP_NAME}.app" / "Contents" / "MacOS" / APP_NAME
    mark = base / PREPARED_MARK
    ok = path.is_file() and mark.is_file() and mark.read_text(encoding="utf-8").strip() == PREPARED_RECIPE
    return path if ok else None


def prepare_app(version: str = VERSION, build_: Build | None = None) -> Path | None:
    """Make (once) a branded copy of the verified Chrome for Testing app and return its executable.

    macOS shows the bundle's name in the Dock, menu bar, Cmd-Tab and Activity Monitor, so the copy is named
    `Nexus Browser.app`, its Info.plist and executable are renamed, and it is ad-hoc re-signed (editing the plist
    breaks the original signature). The downloaded app stays untouched, so the verified bytes are never altered
    and a failed or interrupted preparation falls back to it. Other platforms return None.
    """
    build_ = build_ or build()
    app = _mac_app(build_)
    if app is None or sys.platform != "darwin":
        return None
    ready = prepared_binary(version, build_)
    if ready is not None:
        return ready
    base = install_dir(version) / app.parent
    source = install_dir(version) / app
    if not source.is_dir():
        return None
    final = base / f"{APP_NAME}.app"
    temporary = base / f".prepare-{secrets.token_hex(4)}.app"
    try:
        shutil.rmtree(temporary, ignore_errors=True)
        if subprocess.run(["cp", "-cR", str(source), str(temporary)], capture_output=True, check=False).returncode != 0:
            shutil.rmtree(temporary, ignore_errors=True)
            shutil.copytree(source, temporary, symlinks=True)
        contents = temporary / "Contents"
        old_exe = contents / "MacOS" / build_.binary[4]
        old_exe.rename(contents / "MacOS" / APP_NAME)
        plist_path = contents / "Info.plist"
        with plist_path.open("rb") as handle:
            info = plistlib.load(handle)
        info.update(CFBundleName=APP_NAME, CFBundleDisplayName=APP_NAME, CFBundleExecutable=APP_NAME)
        info["CFBundleIdentifier"] = "app.nexus.browser"
        with plist_path.open("wb") as handle:
            plistlib.dump(info, handle)
        signed = subprocess.run(["codesign", "--force", "--deep", "--sign", "-", str(temporary)],
                                capture_output=True, text=True, check=False)
        if signed.returncode != 0:
            raise OSError(signed.stderr.strip() or "codesign failed")
        (base / PREPARED_MARK).unlink(missing_ok=True)
        shutil.rmtree(final, ignore_errors=True)
        os.replace(temporary, final)
        (base / PREPARED_MARK).write_text(PREPARED_RECIPE + "\n", encoding="utf-8")
    except (OSError, plistlib.InvalidFileException, KeyError):
        shutil.rmtree(temporary, ignore_errors=True)
        return None
    return prepared_binary(version, build_)


def launch_binary(version: str = VERSION, build_: Build | None = None) -> Path | None:
    """What Core launches: the branded copy when it can be made, else the verified original, else None."""
    original = binary(version, build_)
    if original is None:
        return None
    return prepare_app(version, build_) or original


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
        installed_engine = installed_engine_binary()
        if installed_engine is not None:
            return {"state": "ready", "version": ENGINE_VERSION, "path": str(installed_engine)}
    except OSError:
        pass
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
        raise Busy("a Nexus Browser download is already running")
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


def theme_dir() -> Path:
    return root() / "theme"


def ensure_extension() -> Path | None:
    """Copy the packaged extension to the Nexus home, refreshing it when its contents change."""
    copy = _ensure_copy(packaged_extension(), extension_dir())
    if copy is not None:
        _stamp_version(copy)
    return copy


def _stamp_version(extension: Path) -> None:
    """Make the manifest version follow the contents: Chrome keeps an unpacked extension's service worker script
    cached in the profile and only refetches it when the version changes (a stale worker ignored `voice-start`)."""
    marker, manifest = extension / ".nexus-digest", extension / "manifest.json"
    try:
        data = json.loads(manifest.read_text(encoding="utf-8"))
        build = int(marker.read_text(encoding="utf-8").strip()[:4], 16) + 1
        base = ".".join(str(data.get("version", "0.0")).split(".")[:2])
        stamped = f"{base}.{build}"
        if data.get("version") != stamped:
            data["version"] = stamped
            manifest.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    except (OSError, ValueError):
        pass


def ensure_theme() -> Path | None:
    """Copy the packaged Nexus theme (an unpacked theme extension) the same way."""
    source = PACKAGE_THEME if (PACKAGE_THEME / "manifest.json").is_file() else None
    return _ensure_copy(source, theme_dir())


def _ensure_copy(source: Path | None, destination: Path) -> Path | None:
    try:
        if source is None:
            return destination if (destination / "manifest.json").is_file() else None
        marker = destination / ".nexus-digest"
        digest = _tree_digest(source)
        if (destination / "manifest.json").is_file() and marker.is_file() and marker.read_text(
                encoding="utf-8").strip() == digest:
            return destination
        destination.parent.mkdir(parents=True, exist_ok=True)
        temporary = destination.parent / f".{destination.name}-{secrets.token_hex(4)}"
        shutil.copytree(source, temporary)
        (temporary / ".nexus-digest").write_text(digest + "\n", encoding="utf-8")
        if destination.exists():
            shutil.rmtree(destination)
        os.replace(temporary, destination)
        return destination
    except OSError:
        return destination if (destination / "manifest.json").is_file() else None


def _engine_platform() -> tuple[str, str] | None:
    os_name = sys.platform
    if os_name == "darwin":
        eng_os = "darwin"
    elif os_name.startswith("linux"):
        eng_os = "linux"
    else:
        return None
    machine = platform.machine().lower()
    if machine in ("arm64", "aarch64"):
        eng_arch = "arm64"
    elif machine in ("x86_64", "amd64"):
        eng_arch = "amd64"
    else:
        return None
    return eng_os, eng_arch


def _engine_base() -> str:
    return (os.environ.get(ENGINE_BASE_ENV) or ENGINE_BASE).rstrip("/")


async def _fetch_engine_bytes(url: str) -> bytes:
    if url.startswith("file://"):
        from urllib.parse import unquote, urlsplit
        path = Path(unquote(urlsplit(url).path))
        return await asyncio.to_thread(path.read_bytes)
    async with httpx.AsyncClient(follow_redirects=True, timeout=httpx.Timeout(30.0, read=300.0)) as client:
        response = await client.get(url)
        response.raise_for_status()
        return response.content


async def _fetch_engine_to(url: str, destination: Path, publish: Callable[[int, int | None], Any] | None = None) -> None:
    if url.startswith("file://"):
        from urllib.parse import unquote, urlsplit
        source = Path(unquote(urlsplit(url).path))
        data = await asyncio.to_thread(source.read_bytes)
        await asyncio.to_thread(destination.write_bytes, data)
        if publish is not None:
            publish(len(data), len(data))
        return
    async with (
        httpx.AsyncClient(follow_redirects=True, timeout=httpx.Timeout(30.0, read=300.0)) as client,
        client.stream("GET", url) as response,
    ):
            response.raise_for_status()
            total_hdr = response.headers.get("content-length")
            total = int(total_hdr) if total_hdr and total_hdr.isdigit() else None
            received = 0
            with destination.open("wb") as sink:
                async for chunk in response.aiter_bytes():
                    sink.write(chunk)
                    received += len(chunk)
                    if publish is not None:
                        publish(received, total)


async def install_engine(version: str = ENGINE_VERSION, publish: Callable[[int, int | None], Any] | None = None) -> Path | None:
    """Download, verify against SHA256SUMS, and atomically unpack the pinned CEF engine.

    Returns the installed executable path, or None when no asset is published for this platform."""
    plat = _engine_platform()
    if plat is None:
        return None
    eng_os, eng_arch = plat
    asset = f"nexus-browser-engine-{version}-{eng_os}-{eng_arch}.tar.gz"
    base = f"{_engine_base()}/v{version}"
    sums_text = (await _fetch_engine_bytes(f"{base}/SHA256SUMS")).decode("utf-8")
    expected: str | None = None
    for line in sums_text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1].lstrip("*") == asset:
            expected = parts[0]
            break
    if expected is None:
        return None
    dest_root = engine_root()
    await asyncio.to_thread(dest_root.mkdir, parents=True, exist_ok=True)
    temporary = dest_root / f".install-{secrets.token_hex(6)}"
    await asyncio.to_thread(temporary.mkdir, parents=True)
    try:
        archive = temporary / asset
        await _fetch_engine_to(f"{base}/{asset}", archive, publish)
        digest = hashlib.sha256()
        with archive.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
        if digest.hexdigest() != expected:
            raise VerifyError(f"the checksum of {asset} does not match SHA256SUMS; nothing was installed")
        stage = temporary / "stage"
        await asyncio.to_thread(stage.mkdir)
        import tarfile

        def _unpack() -> None:
            with tarfile.open(archive, "r:gz") as tar:
                tar.extractall(stage, filter="tar")

        await asyncio.to_thread(_unpack)
        destination = engine_dir(version)
        await asyncio.to_thread(shutil.rmtree, destination, ignore_errors=True)
        os.replace(stage, destination)
    finally:
        await asyncio.to_thread(shutil.rmtree, temporary, ignore_errors=True)
    found = installed_engine_binary(version)
    if found is None:
        raise VerifyError(f"{asset} did not contain the expected nexus-browser-engine executable")
    return found


def _init_engine() -> int:
    """Install the pinned CEF engine; `None` from `install_engine` means no asset exists for this platform."""
    def engine_progress(received: int, total: int | None) -> None:
        if total:
            print(f"\r› Downloading Nexus Browser Engine {ENGINE_VERSION}: {received * 100 // total}% "
                  f"({received / 1_000_000:.1f}/{total / 1_000_000:.1f} MB)", end="", flush=True)
        else:
            print(f"\r› Downloading Nexus Browser Engine {ENGINE_VERSION}: {received / 1_000_000:.1f} MB",
                  end="", flush=True)

    try:
        found = asyncio.run(install_engine(ENGINE_VERSION, engine_progress))
        if found is not None:
            print()
            print(f"Nexus Browser Engine {ENGINE_VERSION} installed at {found}.")
            print(f"It starts with the first browser tool call; its profile lives under {profile_dir()}.")
            return 0
    except (OSError, VerifyError, httpx.HTTPError, ValueError) as exc:
        print(f"\nNexus Browser Engine install failed: {exc}", file=sys.stderr)
        return 1
    return 2


def _init_chrome_for_testing() -> int:
    """Install the pinned Chrome for Testing build."""
    instance = Installer()

    def progress(data: dict[str, Any]) -> None:
        state, received = data["state"], data.get("bytes", 0)
        total = data.get("total")
        if state == "downloading":
            if total:
                print(f"\r› Downloading Nexus Browser {VERSION}: {received * 100 // total}% "
                      f"({received / 1_000_000:.1f}/{total / 1_000_000:.1f} MB)", end="", flush=True)
            else:
                print(f"\r› Downloading Nexus Browser {VERSION}: {received / 1_000_000:.1f} MB",
                      end="", flush=True)
        elif state == "ready":
            print()
        elif state == "broken":
            print(f"\nNexus Browser install failed: {data.get('error', 'unknown error')}", file=sys.stderr)

    try:
        asyncio.run(instance.run(progress))
    except Exception:  # noqa: BLE001 - `progress` already printed the reason
        return 1
    found = binary()
    print(f"Nexus Browser {VERSION} installed at {found}.")
    print("It starts with the first browser tool call, headed and minimised on a display host "
          "and headless on a displayless one; its profile and extension live under "
          f"{root()}.")
    return 0


def init(engine: str | None = None) -> int:
    """`nexus browser init`: install the selected engine.

    No `engine` keeps the original behaviour: the CEF engine, falling back to Chrome for Testing only when no
    engine asset is published for this platform. An explicit engine never falls back to another one.
    """
    from .browser_engines import CEF, CHROME_FOR_TESTING

    if engine is None:
        status = _init_engine()
        return status if status == 0 else (_init_chrome_for_testing() if status == 2 else status)
    if engine == CEF:
        status = _init_engine()
        if status == 2:
            print("No nexus-browser-engine release is published for this platform; nothing was installed. "
                  "Install Chrome for Testing with `nexus browser init --engine chrome-for-testing`, or set "
                  "browser.engine = chrome-for-testing.", file=sys.stderr)
            return 1
        return status
    if engine == CHROME_FOR_TESTING:
        return _init_chrome_for_testing()
    print(f"Unknown browser engine {engine!r}; choose cef or chrome-for-testing.", file=sys.stderr)
    return 2
