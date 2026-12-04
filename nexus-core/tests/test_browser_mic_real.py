"""Opt-in real microphone diagnostic; only scratch profile and extension are modified."""
import asyncio
import json
import os
import socket
import subprocess
from pathlib import Path

import pytest

from nexus import browser_install, browser_launcher


@pytest.mark.skipif(os.environ.get("NEXUS_REAL_MIC_TEST") != "1", reason="real microphone diagnostic is opt-in")
@pytest.mark.asyncio
async def test_real_extension_microphone(tmp_path, monkeypatch):
    source = Path(os.environ["NEXUS_MIC_BROWSER_BINARY"])
    assert source.is_file(), "installed browser not found"
    app = source.parents[2]
    copied_app = tmp_path / app.name
    await asyncio.to_thread(subprocess.run, ["cp", "-cR", str(app), str(copied_app)], check=True)
    binary = copied_app / "Contents" / "MacOS" / source.name
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path / "home"))
    extension = browser_install.ensure_extension()
    assert extension is not None
    manifest_path = extension / "manifest.json"
    manifest = json.loads(manifest_path.read_text())
    if "offscreen" not in manifest["permissions"]:
        manifest["permissions"].append("offscreen")
    manifest_path.write_text(json.dumps(manifest))
    (extension / "mic-diagnostic.html").write_text("<!doctype html><title>Microphone diagnostic</title>")
    profile = browser_install.profile_dir()
    pref = profile / "Default" / "Preferences"
    pref.parent.mkdir(parents=True)
    pref.write_text(json.dumps({"nexus_mic_test_marker": "preserved", "profile": {"content_settings": {
        "exceptions": {"media_stream_mic": {"https://example.com,*": {"setting": 2}}}}}}))
    (profile / "SingletonLock").symlink_to(f"{socket.gethostname()}-99999999")
    monkeypatch.setattr(browser_launcher, "find_browser", lambda: ("Nexus Browser", binary, True))
    monkeypatch.setattr(browser_launcher, "has_display", lambda: True)
    launched = await browser_launcher.launch(extension_config={"core": "http://127.0.0.1:1", "token": "test"})
    try:
        cdp = launched.cdp
        eid = browser_launcher.extension_id(extension)
        print("extension_id:", eid)
        for _ in range(100):
            targets = (await cdp.send("Target.getTargets"))["targetInfos"]
            workers = [t for t in targets if t["type"] == "service_worker" and t["url"].startswith(f"chrome-extension://{eid}/")]
            if workers:
                break
            await asyncio.sleep(0.1)
        assert workers, targets
        page_target = (await cdp.send("Target.createTarget", {"url": f"chrome-extension://{eid}/mic-diagnostic.html"}))["targetId"]
        initiator = (await cdp.send("Target.attachToTarget", {"targetId": page_target, "flatten": True}))["sessionId"]
        await cdp.send("Runtime.enable", session_id=initiator)
        await asyncio.sleep(1)
        created = await cdp.send("Runtime.evaluate", {"expression": "chrome.offscreen.createDocument({url:'mic-diagnostic.html', reasons:['USER_MEDIA'], justification:'Test microphone permission'})", "awaitPromise": True, "returnByValue": True}, session_id=initiator)
        print("offscreen_create:", created)
        assert "exceptionDetails" not in created
        targets = (await cdp.send("Target.getTargets"))["targetInfos"]
        pages = [t for t in targets if t["url"] == f"chrome-extension://{eid}/mic-diagnostic.html" and t["targetId"] != page_target]
        assert pages, targets
        page = (await cdp.send("Target.attachToTarget", {"targetId": pages[0]["targetId"], "flatten": True}))["sessionId"]
        async def evaluate(expression):
            return await cdp.send("Runtime.evaluate", {"expression": expression, "awaitPromise": True, "returnByValue": True}, session_id=page, timeout=25)
        permission = await evaluate("navigator.permissions.query({name:'microphone'}).then(p => p.state)")
        print("permission:", permission)
        capture = await evaluate("navigator.mediaDevices.getUserMedia({audio:true}).then(s => {const t=s.getAudioTracks()[0]; const result={state:t.readyState,enabled:t.enabled}; s.getTracks().forEach(t=>t.stop()); return result}, e => ({error:e.name,message:e.message}))")
        print("capture:", capture)
        assert permission["result"].get("value") == "granted"
        assert capture["result"].get("value", {}).get("state") == "live"
    finally:
        await launched.close()
        prefs = json.loads(pref.read_text())
        print("marker_after:", prefs.get("nexus_mic_test_marker"))
        print("mic_after:", prefs.get("profile", {}).get("content_settings", {}).get("exceptions", {}).get("media_stream_mic"))
        assert prefs.get("nexus_mic_test_marker") == "preserved"
        mic = prefs["profile"]["content_settings"]["exceptions"]["media_stream_mic"]
        assert mic["https://example.com,*"]["setting"] == 2
        assert mic[f"chrome-extension://{browser_launcher.extension_id(extension)}/,*"]["setting"] == 1
