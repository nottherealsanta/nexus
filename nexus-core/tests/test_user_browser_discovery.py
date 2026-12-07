from nexus import browser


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
    assert [item["name"] for item in browser.detected_user_browsers()] == [
        "Google Chrome", "Google Chrome Canary", "Chromium", "Brave Browser",
        "Microsoft Edge", "Arc", "Vivaldi", "Opera",
    ]
