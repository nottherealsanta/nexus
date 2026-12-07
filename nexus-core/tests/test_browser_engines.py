"""`browser.engine`: the selectable agent browser engine (plan 67 composability)."""
import pytest

from nexus import browser as browser_control
from nexus import browser_engines, browser_install, browser_launcher
from nexus.config import ConfigFile


@pytest.fixture
def binaries(tmp_path, monkeypatch):
    monkeypatch.delenv(browser_launcher.ENGINE_ENV, raising=False)
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    monkeypatch.setenv("PREFIX", str(tmp_path / "prefix"))
    paths = {}
    for name in ("cef", "chrome-for-testing", "system"):
        path = tmp_path / name
        path.write_text("#!/bin/sh\n", encoding="utf-8")
        paths[name] = path
    return paths


def _locate(monkeypatch, *, cef=None, cft=None, system=None):
    monkeypatch.setattr(browser_launcher, "engine_binary", lambda: cef)
    monkeypatch.setattr(browser_install, "launch_binary", lambda *a, **k: cft)
    monkeypatch.setattr(browser_control, "find_browser",
                        lambda **k: None if system is None else {"name": "Chrome", "path": str(system)})


def test_auto_keeps_the_existing_cef_cft_system_precedence(monkeypatch, binaries):
    _locate(monkeypatch, cef=binaries["cef"], cft=binaries["chrome-for-testing"], system=binaries["system"])
    assert browser_launcher.resolve_engine(browser_engines.AUTO).engine == browser_engines.CEF

    _locate(monkeypatch, cft=binaries["chrome-for-testing"], system=binaries["system"])
    assert browser_launcher.resolve_engine(browser_engines.AUTO).engine == browser_engines.CHROME_FOR_TESTING

    _locate(monkeypatch, system=binaries["system"])
    found = browser_launcher.resolve_engine(browser_engines.AUTO)
    assert found.engine == browser_engines.SYSTEM and found.binary == binaries["system"]


def test_each_explicit_engine_resolves_to_its_own_binary(monkeypatch, binaries):
    _locate(monkeypatch, cef=binaries["cef"], cft=binaries["chrome-for-testing"], system=binaries["system"])
    assert browser_launcher.resolve_engine(browser_engines.CEF).binary == binaries["cef"]
    assert browser_launcher.resolve_engine(browser_engines.CHROME_FOR_TESTING).binary == binaries["chrome-for-testing"]
    assert browser_launcher.resolve_engine(browser_engines.SYSTEM).binary == binaries["system"]


@pytest.mark.parametrize("engine", [browser_engines.CEF, browser_engines.CHROME_FOR_TESTING, browser_engines.SYSTEM])
def test_an_explicit_missing_engine_errors_clearly_without_falling_back(monkeypatch, binaries, engine):
    # Every other engine is available: an explicit choice must still fail rather than use one of them.
    available = {browser_engines.CEF: {"cft": binaries["chrome-for-testing"], "system": binaries["system"]},
                 browser_engines.CHROME_FOR_TESTING: {"cef": binaries["cef"], "system": binaries["system"]},
                 browser_engines.SYSTEM: {"cef": binaries["cef"], "cft": binaries["chrome-for-testing"]}}[engine]
    _locate(monkeypatch, **available)
    with pytest.raises(browser_launcher.LaunchError) as error:
        browser_launcher.resolve_engine(engine)
    assert f"browser.engine is '{engine}'" in str(error.value)
    assert "browser.engine = auto" in str(error.value)


def test_the_engine_env_keeps_working_for_cef(monkeypatch, binaries):
    exe = binaries["cef"]
    monkeypatch.setenv(browser_launcher.ENGINE_ENV, str(exe))
    monkeypatch.setattr(browser_install, "launch_binary", lambda *a, **k: binaries["chrome-for-testing"])
    assert browser_launcher.resolve_engine(browser_engines.AUTO).binary == exe
    assert browser_launcher.resolve_engine(browser_engines.CEF).binary == exe
    # An explicit other engine is still honoured; the env path is only the CEF candidate.
    assert browser_launcher.resolve_engine(browser_engines.CHROME_FOR_TESTING).binary == binaries["chrome-for-testing"]


def test_config_validates_the_engine_choices(tmp_path):
    config = ConfigFile(tmp_path / "config.toml")
    config.path.write_text('[browser]\nengine = "chrome-for-testing"\n', encoding="utf-8")
    read = config.read()
    assert read["values"]["browser"]["engine"] == "chrome-for-testing" and not read["errors"]

    config.path.write_text('[browser]\nengine = "flamefox"\n', encoding="utf-8")
    read = config.read()
    assert read["values"]["browser"]["engine"] == browser_engines.DEFAULT
    assert any("browser.engine" in error for error in read["errors"])


def test_engine_status_reports_selected_resolved_and_live_viewer(monkeypatch, binaries):
    _locate(monkeypatch, cef=binaries["cef"])
    monkeypatch.setattr(browser_launcher, "configured_engine", lambda: browser_engines.CEF)
    status = browser_launcher.engine_status()
    assert status["selected"] == browser_engines.CEF and status["resolved"] == browser_engines.CEF
    assert status["binary"] == str(binaries["cef"]) and status["live_viewer"] is True
    assert status["error"] is None

    monkeypatch.setattr(browser_launcher, "configured_engine", lambda: browser_engines.SYSTEM)
    missing = browser_launcher.engine_status()
    assert missing["selected"] == browser_engines.SYSTEM and missing["resolved"] is None
    assert missing["live_viewer"] is False and "browser.engine is 'system'" in missing["error"]


@pytest.mark.parametrize("engine, expected", [
    (browser_engines.CEF, 0),
    (browser_engines.CHROME_FOR_TESTING, 0),
])
def test_init_with_an_explicit_engine_installs_only_that_engine(monkeypatch, tmp_path, engine, expected):
    installed = tmp_path / engine
    installed.write_text("")
    calls = []

    async def fake_engine(*args, **kwargs):
        calls.append("cef")
        return installed

    class FakeInstaller:
        async def run(self, publish=None):
            calls.append("chrome-for-testing")
            if publish is not None:
                publish({"state": "ready", "bytes": 1, "total": 1})

    monkeypatch.setattr(browser_install, "install_engine", fake_engine)
    monkeypatch.setattr(browser_install, "Installer", FakeInstaller)
    monkeypatch.setattr(browser_install, "binary", lambda *a, **k: installed)
    assert browser_install.init(engine) == expected
    assert calls == [engine]


def test_init_with_an_explicit_cef_does_not_fall_back(monkeypatch):
    calls = []

    async def no_asset(*args, **kwargs):
        calls.append("cef")

    class FakeInstaller:
        async def run(self, publish=None):
            calls.append("chrome-for-testing")

    monkeypatch.setattr(browser_install, "install_engine", no_asset)
    monkeypatch.setattr(browser_install, "Installer", FakeInstaller)
    assert browser_install.init(browser_engines.CEF) == 1
    assert calls == ["cef"]
