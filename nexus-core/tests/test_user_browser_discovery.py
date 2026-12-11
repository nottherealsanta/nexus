import pytest

from nexus import browser
from nexus.config import ConfigFile


def test_user_browser_discovery_reports_installed_brands_once(tmp_path, monkeypatch):
    chrome = tmp_path / "chrome"
    brave = tmp_path / "brave"
    chrome.touch()
    brave.touch()
    paths = {"google-chrome": str(chrome), "google-chrome-stable": str(chrome), "brave": str(brave)}
    monkeypatch.setattr(browser.sys, "platform", "linux")
    monkeypatch.setattr(browser.shutil, "which", lambda command: paths.get(command))
    assert browser.detected_user_browsers() == [
        {"name": "Google Chrome", "path": str(chrome)},
        {"name": "Brave Browser", "path": str(brave)},
    ]


def test_macos_user_browser_discovery_includes_all_supported_brands(monkeypatch):
    monkeypatch.setattr(browser.sys, "platform", "darwin")
    monkeypatch.setattr(browser.Path, "is_file", lambda self: str(self).startswith("/Applications/"))
    names = [item["name"] for item in browser.detected_user_browsers()]
    assert names == list(browser._BRANDS)
    assert {"Helium", "Brave Browser", "Vivaldi", "Arc", "Dia", "Comet"} <= set(names)


def test_helium_is_found_by_its_executable_name(monkeypatch):
    monkeypatch.setattr(browser.sys, "platform", "darwin")
    monkeypatch.setattr(browser.Path, "is_file", lambda self: str(self) == "/Applications/Helium.app/Contents/MacOS/Helium")
    assert browser.detected_user_browsers() == [
        {"name": "Helium", "path": "/Applications/Helium.app/Contents/MacOS/Helium"}]


def test_custom_browser_endpoint_and_errors(tmp_path, monkeypatch):
    executable = tmp_path / "custom-browser"
    profile = tmp_path / "profile"
    profile.mkdir()
    values = {"user_browser": "Custom", "user_browser_path": str(executable), "user_browser_profile": str(profile)}
    monkeypatch.setattr(browser.ConfigFile, "read", lambda self: {"values": {"browser": values}})
    with pytest.raises(browser.ChromeUnreachable, match="not installed"):
        browser.user_browser_endpoint()
    executable.touch()
    monkeypatch.setattr(browser.sys, "platform", "darwin")
    monkeypatch.setattr(browser.subprocess, "check_output", lambda *a, **kw: "")
    with pytest.raises(browser.ChromeUnreachable, match="not running"):
        browser.user_browser_endpoint()
    monkeypatch.setattr(browser.subprocess, "check_output", lambda *a, **kw: str(executable) + "\n")
    with pytest.raises(browser.ChromeUnreachable, match="remote debugging is not enabled"):
        browser.user_browser_endpoint()
    (profile / "DevToolsActivePort").write_text("12345\n/devtools/browser/test\n")
    assert browser.user_browser_endpoint() == ("Custom", "ws://127.0.0.1:12345/devtools/browser/test")


async def test_user_connection_passes_selected_endpoint_to_browser_use(monkeypatch, tmp_path):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    monkeypatch.setattr(browser, "user_browser_endpoint", lambda: ("Brave Browser", "http://127.0.0.1:12345"))
    process = browser.BrowserProcess(browser.CHROME, lambda *args: None)
    conn = await process._connection("test")
    assert conn.config.env["BU_CDP_URL"] == "http://127.0.0.1:12345"
    assert conn.config.args[-1] == "--cli-mcp"
    await process.close()


def test_old_allow_setting_migrates_and_new_key_takes_precedence(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text("[browser]\nalways_allow_chrome = true\n")
    assert ConfigFile(path).read()["values"]["browser"]["always_allow_user"] is True
    path.write_text("[browser]\nalways_allow_chrome = true\nalways_allow_user = false\n")
    result = ConfigFile(path).read()
    assert result["values"]["browser"]["always_allow_user"] is False
    assert not result["errors"]


@pytest.mark.parametrize(("name", "directory"), [
    ("Google Chrome", "Google/Chrome"), ("Google Chrome Canary", "Google/Chrome Canary"),
    ("Chromium", "Chromium"), ("Brave Browser", "BraveSoftware/Brave-Browser"),
    ("Microsoft Edge", "Microsoft Edge"), ("Arc", "Arc/User Data"),
    ("Vivaldi", "Vivaldi"), ("Opera", "com.operasoftware.Opera"), ("Helium", "net.imput.helium"),
])
def test_detected_brand_attaches_its_profile(name, directory, tmp_path, monkeypatch):
    executable = tmp_path / "browser"
    executable.touch()
    profile = tmp_path / "Library/Application Support" / directory
    profile.mkdir(parents=True)
    (profile / "DevToolsActivePort").write_text("12345\n/devtools/browser/test\n")
    monkeypatch.setattr(browser.Path, "home", lambda: tmp_path)
    monkeypatch.setattr(browser.sys, "platform", "darwin")
    monkeypatch.setattr(browser, "detected_user_browsers", lambda: [{"name": name, "path": str(executable)}])
    monkeypatch.setattr(browser.ConfigFile, "read", lambda self: {"values": {"browser": {
        "user_browser": name, "user_browser_path": "", "user_browser_profile": ""}}})
    monkeypatch.setattr(browser.subprocess, "check_output", lambda *a, **kw: str(executable) + "\n")
    assert browser.user_browser_endpoint() == (name, "ws://127.0.0.1:12345/devtools/browser/test")
    (profile / "DevToolsActivePort").unlink()
    with pytest.raises(browser.ChromeUnreachable, match="remote debugging is not enabled") as error:
        browser.user_browser_endpoint()
    assert name in str(error.value) and "inspect" in str(error.value)
