"""Launch the browser Core drives: Nexus Browser, or an installed system browser as a fallback.

Chrome for Testing still honours `--load-extension`; branded Chrome may not, so only a
Nexus Browser reports the extension as loaded. On a display host the browser is headed
and its first window is created with `Target.createTarget {background: true}` and then
minimised, so launching it does not steal focus. On a displayless host it runs
`--headless=new` instead. Core reads `DevToolsActivePort`, enables focus emulation for
every page (CDP drops clicks and keys in a minimised window without it), and hands
`BU_CDP_URL` to browser-use, which then drives the browser over CDP.

Display detection is deliberately simple: macOS has a display unless this is an SSH
session; Linux needs `DISPLAY` or `WAYLAND_DISPLAY`; Windows always has one.
"""
from __future__ import annotations

import asyncio
import base64
import contextlib
import hashlib
import json
import logging
import os
import plistlib
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

from . import browser_engines, browser_install
from .browser_cdp import CDP, CDPError
from .browser_engines import Located

LOG = logging.getLogger(__name__)
DEVTOOLS_TIMEOUT = 30.0
START_URL = "about:blank"
ENGINE_ENV = "NEXUS_BROWSER_ENGINE"
RUNE_BIN_ENV = "NEXUS_RUNE_BIN"
RUNE_PROBE = "nexus-rune browser-window"
RUNE_PROBE_TIMEOUT = 5.0
GATEWAY_PORT_FILE = "NexusGatewayPort"
ENGINE_PROFILE_LOCKED_EXIT = 101


class LaunchError(Exception):
    """The browser could not be launched or attached."""


def has_display() -> bool:
    if sys.platform == "darwin":
        return not os.environ.get("SSH_CONNECTION")
    if sys.platform == "win32":
        return True
    return bool(os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"))


def headless() -> bool:
    return not has_display()


def launch_args(binary: Path, profile: Path, extension: Path | None, *, headless: bool,
                theme: Path | None = None) -> list[str]:
    """The flags from the 62.1 spike; the binary itself is the command and added by the caller."""
    args = [
        f"--user-data-dir={profile}",
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-startup-window",
        "--disable-background-timer-throttling",
        "--disable-renderer-backgrounding",
        "--disable-backgrounding-occluded-windows",
        "--use-mock-keychain",
    ]
    if extension is not None:
        loaded = f"{extension},{theme}" if theme is not None else str(extension)
        args += [f"--load-extension={loaded}", f"--disable-extensions-except={loaded}"]
    if sys.platform.startswith("linux") and theme is not None:
        args.append("--class=NexusBrowser")
    if headless:
        args += ["--headless=new", "--window-size=1440,900"]
    return args


async def launch_phone(profile: Path | None = None) -> tuple[Launched, Path]:
    """A separate headless browser on its own temporary profile, for phone device emulation.

    It never loads the Nexus extension or the user's persistent profile, and its window is never shown."""
    found = await asyncio.to_thread(resolve_engine)
    if found.engine == browser_engines.CEF:
        profile = profile or Path(tempfile.mkdtemp(prefix="nexus-phone-"))
        return await _launch_engine(found.binary, profile, log=log_path().with_name("phone.log")), profile
    profile = profile or Path(tempfile.mkdtemp(prefix="nexus-phone-"))
    profile.mkdir(parents=True, exist_ok=True)
    args = launch_args(found.binary, profile, None, headless=True)
    log = log_path().with_name("phone.log")
    log.parent.mkdir(parents=True, exist_ok=True)
    with contextlib.suppress(OSError):
        (profile / "DevToolsActivePort").unlink()
    with log.open("ab") as sink:
        kwargs: dict[str, Any] = {}
        if os.name != "nt":
            kwargs["start_new_session"] = True
        process = await asyncio.create_subprocess_exec(
            str(found.binary), *args, stdin=asyncio.subprocess.DEVNULL, stdout=sink, stderr=sink, **kwargs)
    cdp: CDP | None = None
    try:
        port, ws = await _wait_devtools(profile, process)
        cdp = await CDP.connect(ws)
        await cdp.enable_focus_on_new_pages()
        target = (await cdp.send("Target.createTarget", {"url": START_URL, "background": True}))["targetId"]
        await cdp.focus(target)
        return Launched(process, cdp, port, target, found.binary, found.name, False, "headless", True), profile
    except Exception as exc:
        if cdp is not None:
            with contextlib.suppress(Exception):
                await cdp.close()
        await _stop_process(process)
        if isinstance(exc, LaunchError):
            raise
        raise LaunchError(f"the phone browser could not be attached: {exc}") from exc


def extension_id(extension: Path) -> str:
    manifest = json.loads((extension / "manifest.json").read_text(encoding="utf-8"))
    key = manifest.get("key")
    identity = base64.b64decode(key, validate=True) if key else str(extension.resolve()).encode("utf-8")
    return "".join(chr(ord("a") + int(nibble, 16)) for nibble in hashlib.sha256(identity).hexdigest()[:32])


def allow_extension_microphone(profile: Path, extension: Path) -> None:
    """Merge the extension's mic grant before Chrome opens the profile."""
    lock = profile / "SingletonLock"
    if os.path.lexists(lock):
        try:
            host, separator, pid = os.readlink(lock).rpartition("-")
            if not separator or host != socket.gethostname() or not pid.isdigit() or int(pid) <= 0:
                raise LaunchError("the browser profile lock cannot be verified; close the browser before launching")
            try:
                os.kill(int(pid), 0)
            except ProcessLookupError:
                pass
            else:
                raise LaunchError("the browser profile is locked; close the browser before launching")
        except OSError as exc:
            raise LaunchError("the browser profile lock cannot be verified; close the browser before launching") from exc
    path = profile / "Default" / "Preferences"
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        preferences = json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}
        settings = preferences.setdefault("profile", {}).setdefault("content_settings", {}).setdefault("exceptions", {})
        mic = settings.setdefault("media_stream_mic", {})
        mic[f"chrome-extension://{extension_id(extension)},*"] = {"setting": 1}
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent, delete=False) as handle:
            temporary = Path(handle.name)
            json.dump(preferences, handle)
        try:
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)
    except (OSError, ValueError, TypeError, AttributeError) as exc:
        raise LaunchError(f"could not configure extension microphone permission: {exc}") from exc


def engine_binary() -> Path | None:
    """The CEF engine executable from `NEXUS_BROWSER_ENGINE`, else the installed release under `$PREFIX`, or None."""
    raw = os.environ.get(ENGINE_ENV, "").strip()
    if not raw:
        return browser_install.installed_engine_binary()
    path = Path(raw).expanduser()
    if path.is_dir() and path.suffix == ".app":
        macos = path / "Contents" / "MacOS"
        plist_path = path / "Contents" / "Info.plist"
        if plist_path.is_file():
            with contextlib.suppress(OSError, plistlib.InvalidFileException):
                with plist_path.open("rb") as handle:
                    exe = plistlib.load(handle).get("CFBundleExecutable")
                if isinstance(exe, str) and exe:
                    candidate = macos / exe
                    if candidate.is_file():
                        return candidate
        candidate = macos / "nexus-browser-engine"
        if candidate.is_file():
            return candidate
        raise LaunchError(f"{ENGINE_ENV} app bundle has no engine executable in {macos}")
    if path.is_file():
        return path
    raise LaunchError(f"{ENGINE_ENV} does not point to an existing engine binary or .app: {path}")


def configured_engine() -> str:
    """The `browser.engine` setting; `auto` when it is unset, unreadable or not a choice."""
    try:
        from .config import ConfigFile
        value = ConfigFile().read()["values"]["browser"].get("engine", browser_engines.DEFAULT)
    except Exception:  # noqa: BLE001 - an unclaimed home must not break a browser call
        return browser_engines.DEFAULT
    return value if value in browser_engines.CHOICES else browser_engines.DEFAULT


def _locate_cef() -> Located | None:
    binary = engine_binary()
    return None if binary is None else Located(browser_engines.CEF, "Nexus Browser", binary, True)


def _locate_chrome_for_testing() -> Located | None:
    binary = browser_install.launch_binary()
    return (None if binary is None
            else Located(browser_engines.CHROME_FOR_TESTING, "Nexus Browser", binary, True))


def _locate_system() -> Located | None:
    from .browser import find_browser as system_browser
    found = system_browser()
    if found is None:
        return None
    return Located(browser_engines.SYSTEM, found["name"], Path(found["path"]), False)


ENGINES: dict[str, browser_engines.BrowserEngine] = {
    browser_engines.CEF: browser_engines.BrowserEngine(
        browser_engines.CEF, browser_engines.LABELS[browser_engines.CEF], True, _locate_cef,
        lambda: browser_install.init(browser_engines.CEF)),
    browser_engines.CHROME_FOR_TESTING: browser_engines.BrowserEngine(
        browser_engines.CHROME_FOR_TESTING,
        browser_engines.LABELS[browser_engines.CHROME_FOR_TESTING], False, _locate_chrome_for_testing,
        lambda: browser_install.init(browser_engines.CHROME_FOR_TESTING)),
    browser_engines.SYSTEM: browser_engines.BrowserEngine(
        browser_engines.SYSTEM, browser_engines.LABELS[browser_engines.SYSTEM], False, _locate_system),
}


def _missing_engine(engine: str) -> str:
    """Say which explicit engine is missing and how to get it, without suggesting a fallback."""
    if engine == browser_engines.CEF:
        return ("browser.engine is 'cef', but no Nexus Browser Engine (CEF) is installed; run "
                "`nexus browser init --engine cef`, or set browser.engine = auto")
    if engine == browser_engines.CHROME_FOR_TESTING:
        return ("browser.engine is 'chrome-for-testing', but Chrome for Testing is not installed; run "
                "`nexus browser init --engine chrome-for-testing`, or set browser.engine = auto")
    return ("browser.engine is 'system', but no Chrome, Chromium or Edge was found; install one from your OS, "
            "or set browser.engine = auto")


def resolve_engine(selection: str | None = None) -> Located:
    """Find the selected engine, or raise `LaunchError` naming an explicit engine that is not installed."""
    selection = selection or configured_engine()
    if selection not in ENGINES:
        selection = browser_engines.AUTO
    order = browser_engines.AUTO_ORDER if selection == browser_engines.AUTO else (selection,)
    for engine in order:
        found = ENGINES[engine].locate()
        if found is not None:
            return found
    if selection == browser_engines.AUTO:
        raise LaunchError("Nexus Browser is not installed and no system browser was found; run "
                          "`nexus browser init` or open Settings > Browser")
    raise LaunchError(_missing_engine(selection))


def engine_status() -> dict[str, Any]:
    """The selected and resolved engines and whether the live viewer is available, for status surfaces."""
    selected = configured_engine()
    engine = ENGINES.get(selected, ENGINES[browser_engines.CEF])
    result: dict[str, Any] = {
        "selected": selected, "resolved": None, "name": None, "label": engine.label,
        "live_viewer": False, "binary": None, "error": None,
    }
    try:
        found = resolve_engine(selected)
    except LaunchError as exc:
        result["error"] = str(exc)
        return result
    resolved = ENGINES[found.engine]
    result.update(resolved=found.engine, name=found.name, label=resolved.label,
                  live_viewer=resolved.live_viewer, binary=str(found.binary))
    return result


def find_browser() -> tuple[str | None, Path | None, bool]:
    """`(name, path, is_nexus)` for the selected engine, or `(None, None, False)` when none is installed."""
    try:
        found = resolve_engine()
    except LaunchError:
        return None, None, False
    return found.name, found.binary, found.is_nexus


def log_path() -> Path:
    from .paths import home
    return home() / "logs" / "browser" / "chromium.log"


class Launched:
    """The Chromium process and the CDP connection Core keeps for window management."""

    def __init__(self, process: asyncio.subprocess.Process, cdp: CDP, port: int, target: str,
                 binary: Path, name: str, extension: bool, window: str, headless: bool,
                 *, cdp_token: str | None = None, is_engine: bool = False,
                 control_socket: Path | None = None, viewer_token: str | None = None,
                 engine_version: str | None = None, viewers: int = 0) -> None:
        self.process = process
        self.cdp = cdp
        self.port = port
        self.target = target
        self.binary = binary
        self.name = name
        self.extension = extension
        self.window = window
        self.headless = headless
        self.cdp_token = cdp_token
        self.is_engine = is_engine
        self.control_socket = control_socket
        self.viewer_token = viewer_token
        self.engine_version = engine_version
        self.viewers = viewers
        if cdp is not None and hasattr(cdp, "listeners"):
            cdp.listeners.append(self._on_cdp_event)

    def _on_cdp_event(self, message: dict[str, Any]) -> None:
        if message.get("method") == "NexusEngine.viewersChanged":
            count = (message.get("params") or {}).get("count")
            if isinstance(count, int):
                self.viewers = count

    @property
    def cdp_url(self) -> str:
        if self.cdp_token:
            return f"http://127.0.0.1:{self.port}/devtools/{self.cdp_token}"
        return f"http://127.0.0.1:{self.port}"

    def alive(self) -> bool:
        return self.process.returncode is None

    async def _bounds(self, target: str, state: str) -> None:
        """Set the window state. Chrome answers `Browser.setWindowBounds` for a state change only once the window
        reports it, which can take seconds (or longer when the app is in the background), so a late answer is
        checked against the window's real state instead of being an error."""
        window = await self.cdp.send("Browser.getWindowForTarget", {"targetId": target}, timeout=6)
        try:
            await self.cdp.send("Browser.setWindowBounds",
                                {"windowId": window["windowId"], "bounds": {"windowState": state}}, timeout=2.5)
            return
        except TimeoutError:
            pass
        for _ in range(8):
            bounds = await self.cdp.send("Browser.getWindowBounds", {"windowId": window["windowId"]}, timeout=2)
            if bounds.get("bounds", {}).get("windowState") == state:
                return
            await asyncio.sleep(0.5)
        raise TimeoutError(f"the window did not become {state}")

    async def show(self, tab: str | None = None) -> None:
        """Restore and focus the window and bring `tab` (default: the startup page) forward."""
        if self.headless:
            return
        target = tab or self.target
        try:
            await self._bounds(target, "normal")
        except CDPError:
            # The page this show named (or the startup page) closed. Restore on any page still open.
            fallback = await self._live_page()
            if fallback is None or fallback == target:
                raise
            target = fallback
            await self._bounds(target, "normal")
        with contextlib.suppress(TimeoutError, CDPError):  # the window is restored; a late answer changes nothing
            await self.cdp.send("Target.activateTarget", {"targetId": target}, timeout=4)
        self.window = "normal"

    async def _live_page(self) -> str | None:
        """The first open page target, or None if the browser did not answer."""
        try:
            infos = (await self.cdp.send("Target.getTargets", timeout=3)).get("targetInfos", [])
        except Exception:  # noqa: BLE001 - the fallback is a convenience; show reports the original error
            return None
        return next((str(info["targetId"]) for info in infos if info.get("type") == "page"), None)

    async def hide(self) -> None:
        """Minimise the window."""
        if self.headless:
            return
        await self._bounds(self.target, "minimized")
        self.window = "minimized"

    async def overlay(self, targets: list[str], expression: str) -> None:
        """Evaluate `expression` in each page on Core's own connection (the agent overlay's hide/show; nothing of the
        agent's: no browser-use call, no focus change)."""
        for target in targets:
            try:
                session = (await self.cdp.send("Target.attachToTarget", {"targetId": target, "flatten": True},
                                               timeout=2))["sessionId"]
            except Exception:  # noqa: BLE001, S112 - the page is gone
                continue
            try:
                await self.cdp.send("Runtime.evaluate", {"expression": expression}, session_id=session, timeout=2)
            finally:
                with contextlib.suppress(Exception):
                    await self.cdp.send("Target.detachFromTarget", {"sessionId": session}, timeout=2)

    async def close(self) -> None:
        picker = getattr(self, "picker", None)
        if picker is not None:
            picker.close()
        if self.cdp is not None:
            with contextlib.suppress(Exception):
                await self.cdp.send("Browser.close", timeout=5)
            # Let Chrome exit on its own so it flushes the profile (localStorage and friends).
            with contextlib.suppress(TimeoutError):
                await asyncio.wait_for(self.process.wait(), 10)
            with contextlib.suppress(Exception):
                await self.cdp.close()
        await _stop_process(self.process)
        if self.control_socket is not None:
            with contextlib.suppress(OSError):
                self.control_socket.unlink()


def supports_browser_window(binary: Path) -> bool:
    """Whether this `nexus-rune` really has `--browser-window` (an older build would open the full app)."""
    try:
        result = subprocess.run(
            [str(binary), "--browser-window", "--probe"],
            capture_output=True, text=True, timeout=RUNE_PROBE_TIMEOUT, check=False)
    except (OSError, subprocess.SubprocessError):
        return False
    return result.returncode == 0 and RUNE_PROBE in result.stdout


def rune_candidates() -> list[Path]:
    """Where `nexus-rune` may be: `NEXUS_RUNE_BIN`, the install prefix, then a checkout build."""
    override = os.environ.get(RUNE_BIN_ENV, "").strip()
    if override:
        return [Path(override).expanduser()]
    prefix = os.environ.get("PREFIX")
    base = Path(prefix).expanduser() if prefix else Path.home() / ".local"
    root = Path(__file__).resolve().parents[2]
    return [
        base / "bin" / "nexus-rune",
        root / "nexus-rune" / "target" / "release" / "nexus-rune",
        root / "nexus-rune" / "target" / "debug" / "nexus-rune",
    ]


def find_rune_binary() -> Path | None:
    """Locate a `nexus-rune` that supports `--browser-window`; an explicit override is not replaced by another."""
    override = bool(os.environ.get(RUNE_BIN_ENV, "").strip())
    for path in rune_candidates():
        if path.is_file() and supports_browser_window(path):
            return path
        if override:
            return None
    return None


class BrowserWindow:
    """Core-owned `nexus-rune --browser-window` process for TUI-only users (plan 67 §4.4)."""

    def __init__(self) -> None:
        self.process: asyncio.subprocess.Process | None = None
        self.closed_by_user = False

    def alive(self) -> bool:
        return self.process is not None and self.process.returncode is None

    async def open(self, core_url: str | None = None, core_token: str | None = None,
                   tab: str | None = None) -> bool:
        """Start `nexus-rune --browser-window` if not already running and the binary is present."""
        if self.alive():
            self.closed_by_user = False
            return True
        if not has_display():
            return False
        binary = await asyncio.to_thread(find_rune_binary)
        if binary is None:
            LOG.debug("a nexus-rune with --browser-window was not found; skipping browser window launch")
            return False
        self.closed_by_user = False
        env = dict(os.environ)
        if core_url:
            env["NEXUS_URL"] = core_url
        if core_token:
            env["NEXUS_TOKEN"] = core_token
        env.pop("NEXUS_BROWSER_TAB", None)
        if tab:
            env["NEXUS_BROWSER_TAB"] = tab
        kwargs: dict[str, Any] = {}
        if os.name != "nt":
            kwargs["start_new_session"] = True
        self.process = await asyncio.create_subprocess_exec(
            str(binary), "--browser-window",
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
            env=env,
            **kwargs,
        )
        self._watch(self.process)
        return True

    def _watch(self, proc: asyncio.subprocess.Process) -> None:
        async def wait() -> None:
            with contextlib.suppress(Exception):
                rc = await proc.wait()
                if self.process is proc:
                    self.process = None
                    if rc == 0:
                        self.closed_by_user = True
        try:
            asyncio.get_running_loop().create_task(wait(), name="browser-window-wait")
        except RuntimeError:
            pass

    async def close(self, *, user_closed: bool = False) -> None:
        proc, self.process = self.process, None
        if user_closed:
            self.closed_by_user = True
        if proc is None:
            return
        await _stop_process(proc)


async def _stop_process(process: asyncio.subprocess.Process) -> None:
    if process.returncode is not None:
        return
    with contextlib.suppress(ProcessLookupError):
        process.terminate()
    try:
        await asyncio.wait_for(process.wait(), 5)
    except TimeoutError:
        with contextlib.suppress(ProcessLookupError):
            process.kill()
        with contextlib.suppress(ProcessLookupError):
            await process.wait()


async def _wait_devtools(profile: Path, process: asyncio.subprocess.Process) -> tuple[int, str]:
    active = profile / "DevToolsActivePort"
    deadline = time.monotonic() + DEVTOOLS_TIMEOUT
    while time.monotonic() < deadline:
        if process.returncode is not None:
            raise LaunchError(f"the browser exited with code {process.returncode} before it was ready")
        try:
            lines = active.read_text(encoding="utf-8").splitlines()
        except OSError:
            lines = []
        if len(lines) >= 2 and lines[0].strip().isdigit():
            port = int(lines[0].strip())
            return port, f"ws://127.0.0.1:{port}{lines[1].strip()}"
        await asyncio.sleep(0.1)
    raise LaunchError(f"the browser did not open its debugging port within {DEVTOOLS_TIMEOUT:.0f}s")


def parse_gateway_port(path: Path) -> tuple[int, str] | None:
    """Parse `<profile>/NexusGatewayPort` -> `(port, ws_url)`, or None if not ready."""
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError:
        return None
    if len(lines) >= 2 and lines[0].strip().isdigit():
        port = int(lines[0].strip())
        ws_path = lines[1].strip()
        if port > 0 and ws_path.startswith("/"):
            return port, f"ws://127.0.0.1:{port}{ws_path}"
    return None


async def _wait_gateway(profile: Path, process: asyncio.subprocess.Process) -> tuple[int, str]:
    active = profile / GATEWAY_PORT_FILE
    # With a profile it cannot decrypt, the engine runs in `<profiles>/profile-throwaway/pid-<pid>/` instead.
    fallback = profile.parent / "profile-throwaway" / f"pid-{getattr(process, 'pid', 0)}" / GATEWAY_PORT_FILE
    deadline = time.monotonic() + DEVTOOLS_TIMEOUT
    while time.monotonic() < deadline:
        if process.returncode is not None:
            if process.returncode == ENGINE_PROFILE_LOCKED_EXIT:
                raise LaunchError("the browser profile is already in use by another process; close it before launching")
            raise LaunchError(f"the browser engine exited with code {process.returncode} before it was ready")
        parsed = parse_gateway_port(active) or parse_gateway_port(fallback)
        if parsed is not None:
            return parsed
        await asyncio.sleep(0.05)
    raise LaunchError(f"the browser engine did not open its debugging port within {DEVTOOLS_TIMEOUT:.0f}s")


async def _launch_engine(binary: Path, profile: Path, *, log: Path, with_viewer: bool = False) -> Launched:
    """Start the CEF browser engine in gateway mode and attach Core's CDP client."""
    profile.mkdir(parents=True, exist_ok=True)
    token = secrets.token_urlsafe(24)
    with contextlib.suppress(OSError):
        (profile / GATEWAY_PORT_FILE).unlink()
    log.parent.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env.pop("NEXUS_BROWSER_PROFILE", None)
    env["NEXUS_BROWSER_CDP_TOKEN"] = token
    env["NEXUS_BROWSER_MOCK_KEYCHAIN"] = "1"
    args = ["--profile", str(profile)]
    control_socket: Path | None = None
    viewer_token: str | None = None
    if with_viewer:
        from .paths import home
        run_dir = home() / "run"
        run_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        with contextlib.suppress(OSError):
            os.chmod(run_dir, 0o700)
        control_socket = run_dir / f"browser-{secrets.token_hex(6)}.sock"
        with contextlib.suppress(OSError):
            control_socket.unlink()
        viewer_token = secrets.token_urlsafe(24)
        env["NEXUS_BROWSER_VIEWER_TOKEN"] = viewer_token
        args += ["--socket", str(control_socket)]
    else:
        env.pop("NEXUS_BROWSER_VIEWER_TOKEN", None)
    with log.open("ab") as sink:
        kwargs: dict[str, Any] = {}
        if os.name != "nt":
            kwargs["start_new_session"] = True
        process = await asyncio.create_subprocess_exec(
            str(binary), *args, stdin=asyncio.subprocess.DEVNULL, stdout=sink, stderr=sink, env=env, **kwargs)
    cdp: CDP | None = None
    try:
        port, ws = await _wait_gateway(profile, process)
        cdp = await CDP.connect(ws)
        picker = None
        if with_viewer:
            from .browser_picker import Picker
            picker = Picker(cdp)
        await cdp.enable_focus_on_new_pages()
        target = (await cdp.send("Target.createTarget", {"url": START_URL, "background": True}))["targetId"]
        await cdp.focus(target)
        engine_version: str | None = None
        viewers = 0
        if with_viewer:
            with contextlib.suppress(CDPError, TimeoutError):
                info = await cdp.send("NexusEngine.getInfo", timeout=3)
                if isinstance(info, dict):
                    version = info.get("version")
                    if isinstance(version, str) and version:
                        engine_version = version
            with contextlib.suppress(CDPError, TimeoutError):
                res = await cdp.send("NexusEngine.getViewers", timeout=3)
                if isinstance(res, dict) and isinstance(res.get("count"), int):
                    viewers = res["count"]
        launched = Launched(process, cdp, port, target, binary, "Nexus Browser", False, "headless", True,
                            cdp_token=token, is_engine=True, control_socket=control_socket,
                            viewer_token=viewer_token, engine_version=engine_version, viewers=viewers)
        launched.picker = picker
        return launched
    except Exception as exc:
        if cdp is not None:
            with contextlib.suppress(Exception):
                await cdp.close()
        await _stop_process(process)
        if isinstance(exc, LaunchError):
            raise
        raise LaunchError(f"the browser engine could not be attached: {exc}") from exc


async def launch(*, restore: bool = False, extension_config: dict[str, str] | None = None) -> Launched:
    """Start the browser, create its first page in the background and minimise it unless `restore`."""
    found = await asyncio.to_thread(resolve_engine)
    if found.engine == browser_engines.CEF:
        return await _launch_engine(found.binary, browser_install.profile_dir(), log=log_path(), with_viewer=True)
    binary, nexus = found.binary, found.is_nexus
    profile = browser_install.profile_dir()
    profile.mkdir(parents=True, exist_ok=True)
    extension = browser_install.ensure_extension()
    if extension is not None and extension_config:
        write_extension_config(extension, extension_config)
    if nexus and extension is not None:
        allow_extension_microphone(profile, extension)
    theme = browser_install.ensure_theme() if nexus and extension is not None else None
    heading = headless()
    args = launch_args(binary, profile, extension, headless=heading, theme=theme)
    log = log_path()
    log.parent.mkdir(parents=True, exist_ok=True)
    with contextlib.suppress(OSError):
        (profile / "DevToolsActivePort").unlink()
    with log.open("ab") as sink:
        kwargs: dict[str, Any] = {}
        if os.name != "nt":
            kwargs["start_new_session"] = True
        process = await asyncio.create_subprocess_exec(
            str(binary), *args, stdin=asyncio.subprocess.DEVNULL, stdout=sink, stderr=sink, **kwargs)
    cdp: CDP | None = None
    try:
        port, ws = await _wait_devtools(profile, process)
        cdp = await CDP.connect(ws)
        await cdp.enable_focus_on_new_pages()
        target = (await cdp.send("Target.createTarget", {"url": START_URL, "background": True}))["targetId"]
        window = "headless" if heading else ("normal" if restore else "minimized")
        if not heading and not restore:
            with contextlib.suppress(CDPError):
                bounds = await cdp.send("Browser.getWindowForTarget", {"targetId": target})
                await cdp.send("Browser.setWindowBounds",
                               {"windowId": bounds["windowId"], "bounds": {"windowState": "minimized"}})
        await cdp.focus(target)
        return Launched(process, cdp, port, target, binary, found.name, nexus and extension is not None,
                        window, heading)
    except Exception as exc:
        if cdp is not None:
            with contextlib.suppress(Exception):
                await cdp.close()
        await _stop_process(process)
        if isinstance(exc, LaunchError):
            raise
        raise LaunchError(f"the browser could not be attached: {exc}") from exc


def write_extension_config(extension: Path, config: dict[str, str]) -> None:
    """`config.json` in the copied extension: Core's loopback URL and this launch's token (mode 0600)."""
    path = extension / "config.json"
    with contextlib.suppress(OSError):
        path.unlink()
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
        json.dump(config, handle)


def clear_profile() -> None:
    """Delete the persistent Nexus profile (the caller has stopped the browser first)."""
    shutil.rmtree(browser_install.profile_dir(), ignore_errors=True)
