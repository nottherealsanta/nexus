"""`nexus doctor`: what is wrong with this install, in one list.

Each check returns a row `{name, status, detail}` with status `ok`, `warn` or
`fail`. A `fail` makes the command exit 1; a `warn` is something optional that
is missing. Checks never start the daemon, load a model or download anything.
"""
from __future__ import annotations

import contextlib
import hashlib
import json
import os
import time
from pathlib import Path
from typing import Any

import httpx

from . import daemon
from .config import ConfigFile
from .llmhub import accounts, catalog
from .llmhub.hub import connected
from .llmhub.providers import PROVIDERS

Row = dict[str, str]
CATALOG_STALE_S = 7 * 24 * 3600
AGY_ACP_MIN_VERSION = (1, 5, 0)  # `agy acp` (ACP v1 over stdio) first appeared in 1.5.0


def _fingerprint_cache() -> Path | None:
    try:
        from .paths import HomeNotMigrated, home
        return home() / "cache" / "source-fingerprint.json"
    except (HomeNotMigrated, OSError):
        return None


def source_fingerprint() -> str:
    """Hash of every `nexus/**/*.py`: a daemon started from other code differs.

    Hashing reads ~8 MB, so the result is cached in the Nexus home, keyed on each file's path, mtime and size;
    contents are only read when that signature changed."""
    root = Path(__file__).parent
    paths = sorted(root.rglob("*.py"))
    stats = [(path.relative_to(root).as_posix(), path.stat()) for path in paths]
    signature = hashlib.sha256(
        "\n".join([str(root), *(f"{name}:{st.st_mtime_ns}:{st.st_size}" for name, st in stats)]).encode()
    ).hexdigest()
    cache = _fingerprint_cache()
    if cache is not None:
        with contextlib.suppress(OSError, ValueError, KeyError):
            saved = json.loads(cache.read_text())
            if saved["signature"] == signature:
                return str(saved["fingerprint"])
    digest = hashlib.sha256()
    for (name, _), path in zip(stats, paths, strict=True):
        digest.update(name.encode())
        digest.update(path.read_bytes())
    fingerprint = digest.hexdigest()[:16]
    if cache is not None:
        with contextlib.suppress(OSError):
            if not cache.parent.parent.is_dir():  # never create the home here: auth needs it 0700
                return fingerprint
            cache.parent.mkdir(mode=0o700, exist_ok=True)
            temp = cache.with_name(f"{cache.name}.{os.getpid()}.tmp")
            temp.write_text(json.dumps({"signature": signature, "fingerprint": fingerprint}))
            os.replace(temp, cache)
    return fingerprint


def _row(name: str, status: str, detail: str) -> Row:
    return {"name": name, "status": status, "detail": detail}


def _get(found: dict[str, Any], path: str) -> Any:
    token = found.get("token")
    response = httpx.get(f"{found['url']}{path}", headers={"authorization": f"Bearer {token}"} if token else {}, timeout=5)
    response.raise_for_status()
    return response.json()


def check_daemon(found: dict[str, Any] | None) -> Row:
    if found is None:
        return _row("daemon", "warn", "not running (`nexus daemon start`)")
    try:
        info = _get(found, "/api/info")
    except (httpx.HTTPError, ValueError) as exc:
        return _row("daemon", "fail", f"{found['url']} answered badly: {exc}")
    running, disk = info.get("code"), source_fingerprint()
    where = f"{found['url']} pid {info['pid']} v{info['version']}"
    if running != disk:
        return _row("daemon", "fail", f"{where} runs other code than the checkout (restart: `nexus daemon stop`)")
    return _row("daemon", "ok", f"{where}, code {disk}")


def check_sign_ins() -> Row:
    try:
        live = [record.label if (record := accounts.get(pid)) else pid for pid in connected() if pid != "mock"]
    except accounts.AccountsError as exc:
        return _row("sign-ins", "fail", str(exc))
    if not live:
        return _row("sign-ins", "fail", f"no provider connected (`nexus login {next(iter(PROVIDERS))}`)")
    return _row("sign-ins", "ok", ", ".join(live))


def check_catalog() -> Row:
    path = catalog.cache_path()
    if not path.exists():
        return _row("catalog", "warn", "no models.dev cache yet; the next `nexus models` downloads it")
    age = time.time() - path.stat().st_mtime
    text = f"models.dev cache {int(age // 3600)} h old"
    return _row("catalog", "warn" if age > CATALOG_STALE_S else "ok", text)


def check_config() -> Row:
    errors = ConfigFile().read()["errors"]
    if errors:
        return _row("config", "fail", "; ".join(errors[:3]) + (f" (+{len(errors) - 3} more)" if len(errors) > 3 else ""))
    return _row("config", "ok", str(ConfigFile().path))


def check_agents() -> Row:
    """Global agents: delegates with no model (an orchestrator's children inherit its model) and `[agents.models]` or
    `[agents.fallbacks]` keys that name no agent (ignored, for example `plan` after it was removed)."""
    from . import agents
    found, settings = agents.load(None), ConfigFile().read()["values"]["agents"]
    notes = [f"{a.name}: {', '.join(names)} have no model and run on its model"
             for a in found.agents.values() if (names := found.unset_delegates(a, settings["models"]))]
    stale = sorted({name for key in ("models", "fallbacks") for name in settings[key] if name not in found.agents})
    if stale:
        notes.append(f"[agents] lists unknown agent{'s' if len(stale) > 1 else ''} {', '.join(stale)} (ignored unless a project defines it)")
    return _row("agents", "warn", "; ".join(notes)) if notes else _row("agents", "ok", ", ".join(sorted(found.agents)))


def check_containers() -> Row:
    from . import searchservice
    found = searchservice.runtime_status()
    kind = found["kind"] or "no container runtime"
    return _row("containers", "ok" if found["state"] == "ready" else "warn",
                f"{kind}: {found['state']}" + (f"; {found['detail']}" if found["detail"] else ""))


def check_search() -> Row:
    from . import searchservice
    found = searchservice.status()
    if found["state"] == "running":
        return _row("search", "ok", found["url"])
    return _row("search", "warn", f"{found['state']} at {found['url']}"
                + (f": {found['detail']}" if found["detail"] else " (web_search is off until the user starts it)"))


def check_firecrawl() -> Row:
    from . import firecrawl
    found = firecrawl.status()
    if found["state"] == "ready":
        return _row("firecrawl", "ok" if found["detail"] is None else "warn",
                    f"{found['version']} ({found['path']})" + (f"; {found['detail']}" if found["detail"] else ""))
    return _row("firecrawl", "warn", f"{found['detail']} (the firecrawl tool is off)")


def check_browser() -> Row:
    """What browser_exec and browser_screenshot need: uvx and a browser for Nexus's own, and Google Chrome for `browser: "chrome"`."""
    from . import browser
    always = bool(ConfigFile().read()["values"]["browser"]["always_allow_user"])
    needed = browser.requirements(always)
    if needed["problems"]:
        return _row("browser", "warn", "; ".join(needed["problems"]))
    chrome = (f"your Chrome ({needed['chrome']['path']}) " + ("always allowed" if always else "per session")
              + ", remote debugging must be on") if needed["chrome"] else "your Chrome not installed"
    return _row("browser", "ok", f"{needed['browser']['name']} ({needed['browser']['path']}), own profile; {chrome}; "
                                 f"uvx {needed['uvx']}")


def check_mcp(found: dict[str, Any] | None) -> Row:
    if found is None:
        return _row("mcp", "warn", "daemon not running, servers not checked")
    try:
        servers = _get(found, "/api/mcp")["servers"]
    except (httpx.HTTPError, ValueError, KeyError) as exc:
        return _row("mcp", "fail", str(exc))
    bad = [f"{s['server']} ({s['state']}: {s.get('error') or '?'})" for s in servers if s["state"] in ("failed", "invalid")]
    if bad:
        return _row("mcp", "fail", "; ".join(bad))
    return _row("mcp", "ok", f"{len(servers)} server(s)" if servers else "none configured")


def check_lsp(found: dict[str, Any] | None) -> list[Row]:
    if found is None:
        return [_row("lsp", "warn", "daemon not running, servers not checked")]
    try:
        body = _get(found, "/api/lsp")
        enabled, servers = body["enabled"], body["servers"]
    except (httpx.HTTPError, ValueError, KeyError) as exc:
        return [_row("lsp", "fail", str(exc))]
    config_errors = [s for s in servers if s["language"] is None]
    if config_errors:
        return [_row("lsp", "fail", s["reason"]) for s in config_errors]
    if not enabled:
        return [_row("lsp", "ok", "off")]
    rows = []
    for server in servers:
        state = server["state"]
        facts = [state, "enabled" if server["enabled"] else "switched off"]
        if server.get("pid") is not None:
            facts.append(f"pid {server['pid']}")
        if server.get("memory_mb") is not None:
            facts.append(f"{server['memory_mb']} MB")
        roots = server.get("roots") or ([server["root"]] if server.get("root") else [])
        if roots:
            facts.append(", ".join(roots))
        if server.get("server"):
            facts.append(server["server"])
        if server.get("reason"):
            facts.append(server["reason"])
        if state == "not_installed" and server.get("install_command"):
            facts.append(f"install: {server['install_command']}")
        level = "fail" if state == "failed" else "warn" if state == "not_installed" else "ok"
        rows.append(_row(f"lsp {server['language']}", level, "; ".join(facts)))
    return rows


def check_voice() -> list[Row]:
    from .voice import status
    rows = []
    for name, entry in status.status().items():
        state = entry["state"]
        level = "ok" if state == "ready" else "fail" if state == "error" else "warn"
        detail = f"{state} ({entry['repo']})" + (f": {entry['error']}" if entry["error"] else "")
        rows.append(_row(f"voice {name}", level, detail))
        rows.append(_row(f"hf cache {name}", "ok" if state in ("ready", "runtime_missing") else "warn",
                         f"{entry['cache_path']}" + ("" if state in ("ready", "runtime_missing") else f" ({state})")))
    return rows


def check_rg() -> Row:
    from . import executables
    path = executables.find("rg")
    if path:
        return _row("rg", "ok", path)
    return _row("rg", "warn", "not installed; grep falls back to a slower scan")


def check_zmx() -> list[Row]:
    """External worker CLIs: version and required transport, only for a vendor switched on (never probed while off)."""
    import asyncio
    import os

    from .workers import records, registry
    from .workers.antigravity import AntigravityAcpWorker
    from .workers.base import WorkerError

    if os.name != "posix":
        return [_row("workers", "warn", "unavailable on this platform: external workers need POSIX PTYs and process groups")]
    rows = []
    for pid in registry.IDS:
        if pid == "claude-code":
            continue
        label = registry.LABELS[pid]
        if not registry.enabled(pid):
            rows.append(_row(f"workers {pid}", "ok", f"{label}: off (no CLI probed)"))
            continue
        path = registry.cli_path(pid)
        if not path:
            rows.append(_row(f"workers {pid}", "fail", f"{label}: switched on but the CLI is not installed"
                             + (" (`agy` or `$NEXUS10_AGY_CLI`)" if pid == "agy" else " (`claude`)")))
            continue
        try:
            version = asyncio.run(AntigravityAcpWorker(path).preflight())
            if tuple(int(part) for part in version.split(".")) < AGY_ACP_MIN_VERSION:
                minimum = ".".join(str(part) for part in AGY_ACP_MIN_VERSION)
                raise WorkerError(f"version {version} predates ACP (`agy acp`); agy {minimum} or newer is required "
                                  "(upgrade with `agy update`)")
            detail = (f"{label}: {path} version {version}, ACP v1 stdio (`agy acp`); "
                      "sign-in not verified (run `agy acp --login`)")
            rows.append(_row(f"workers {pid}", "ok", detail))
        except (WorkerError, OSError) as exc:
            rows.append(_row(f"workers {pid}", "fail", f"{label}: {path}: {exc}"))
    live = records.orphans()
    if live:
        rows.append(_row("workers processes", "warn", "; ".join(f"{r['provider']} pid {r['pid']} ({r.get('directory', '?')})" for r in live)
                         + " still running after Nexus; stop on request with `nexus workers clean`"))
    return rows


def check_rust_builds() -> list[Row]:
    """Size of the shared Rust build folders (plan 36); nothing removes them automatically."""
    from . import cargo_env
    found = cargo_env.folders()
    if not found:
        return []
    total = 0
    for folder in found:
        for path in folder.rglob("*"):
            with contextlib.suppress(OSError):
                if path.is_file() and not path.is_symlink():
                    total += path.stat().st_size
    size = f"{total / 2**30:.1f} GiB" if total >= 2**30 else f"{total / 2**20:.0f} MiB"
    return [_row("rust builds", "ok", f"{len(found)} shared build folder(s) under {cargo_env.cargo_home() / 'build'}, {size}; "
                 f"remove with `rm -rf {cargo_env.cargo_home() / 'build'}/{cargo_env.PREFIX}*` (rebuilt on the next cargo build)")]


def check_disk() -> Row:
    """Free space on the home's and the temporary folder's volumes; low space names the largest build folders."""
    from . import diskspace

    measured = diskspace.measure()
    state = diskspace.classify(measured.get("free_bytes"))
    volumes = "; ".join(f"{volume['name']} {volume['path']}: {diskspace.format_bytes(volume['free_bytes'])} free"
                        for volume in measured["volumes"])
    if state == "ok":
        return _row("disk", "ok", volumes)
    folders = diskspace.scan_build_folders()
    if folders:
        volumes += "; largest Nexus build folders: " + ", ".join(
            f"{item['path']} ({diskspace.format_bytes(item['bytes'])})" for item in folders)
    return _row("disk", "fail" if state == "critical" else "warn", volumes + " (remove with `rm -rf ~/.cargo/build/nexus-*`)")


def run() -> list[Row]:
    found = daemon.discover()
    return [check_daemon(found), check_sign_ins(), check_catalog(), check_config(), check_agents(), check_containers(), check_search(),
            check_firecrawl(), check_browser(), check_mcp(found), *check_lsp(found), *check_voice(), check_rg(), *check_zmx(),
            check_disk(), *check_rust_builds()]


RELEASES_URL = "https://api.github.com/repos/nottherealsanta/nexus/releases/latest"


def _version_key(text: str) -> tuple[tuple[int, ...], int]:
    """`0.10.0.dev0` sorts before `0.10.0`; anything else non-numeric is ignored."""
    core, dev, _ = text.lstrip("v").lower().partition("dev")
    numbers = tuple(int(x) for x in core.replace("-", ".").split(".") if x.isdigit())
    return numbers, 0 if dev else 1


def check_release(current: str) -> tuple[dict[str, Any], dict[str, Any] | None]:
    """Compare with the latest GitHub release and return the report plus the release itself."""
    try:
        response = httpx.get(RELEASES_URL, headers={"accept": "application/vnd.github+json"}, timeout=10)
    except httpx.HTTPError as exc:
        return {"current": current, "latest": None, "state": "unknown", "detail": f"could not reach GitHub: {exc}"}, None
    if response.status_code == 404:
        return {"current": current, "latest": None, "state": "none", "detail": "no release has been published yet"}, None
    if response.status_code != 200:
        return {"current": current, "latest": None, "state": "unknown",
                "detail": f"GitHub answered HTTP {response.status_code}"}, None
    try:
        release = response.json()
    except ValueError as exc:
        return {"current": current, "latest": None, "state": "unknown",
                "detail": f"GitHub sent an unreadable release: {exc}"}, None
    if not isinstance(release, dict):
        return {"current": current, "latest": None, "state": "unknown",
                "detail": "GitHub sent an unexpected release"}, None
    latest = str(release.get("tag_name", "")).lstrip("v")
    newer = _version_key(latest) > _version_key(current)
    return {"current": current, "latest": latest, "url": release.get("html_url"),
            "state": "available" if newer else "current",
            "detail": f"{latest} is available" if newer else f"{current} is the latest release"}, release


def update_check(current: str) -> dict[str, Any]:
    """Compare with the latest GitHub release. Reports only; never installs."""
    return check_release(current)[0]
