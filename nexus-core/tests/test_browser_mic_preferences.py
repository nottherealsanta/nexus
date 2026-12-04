import base64
import hashlib
import json
import os
import socket

import pytest

from nexus.browser_launcher import LaunchError, allow_extension_microphone, extension_id


def test_microphone_grant_merges_only_extension_origin(tmp_path):
    extension = tmp_path / "extension"
    extension.mkdir()
    (extension / "manifest.json").write_text('{}')
    profile = tmp_path / "profile"
    prefs = profile / "Default" / "Preferences"
    prefs.parent.mkdir(parents=True)
    prefs.write_text(json.dumps({"other": 3, "profile": {"content_settings": {"exceptions": {
        "media_stream_mic": {"https://example.com,*": {"setting": 2}}
    }}}}))
    allow_extension_microphone(profile, extension)
    data = json.loads(prefs.read_text())
    assert data["other"] == 3
    mic = data["profile"]["content_settings"]["exceptions"]["media_stream_mic"]
    assert mic == {"https://example.com,*": {"setting": 2},
                   f"chrome-extension://{extension_id(extension)},*": {"setting": 1}}
    expected = hashlib.sha256(str(extension.resolve()).encode()).hexdigest()[:32]
    assert extension_id(extension) == ''.join(chr(ord('a') + int(c, 16)) for c in expected)


def test_manifest_key_and_locked_profile(tmp_path):
    extension = tmp_path / "extension"
    extension.mkdir()
    key = b"public key"
    (extension / "manifest.json").write_text(json.dumps({"key": base64.b64encode(key).decode()}))
    expected = hashlib.sha256(key).hexdigest()[:32]
    assert extension_id(extension) == ''.join(chr(ord('a') + int(c, 16)) for c in expected)
    profile = tmp_path / "profile"
    profile.mkdir()
    lock = profile / "SingletonLock"
    lock.symlink_to(f"{socket.gethostname()}-{os.getpid()}")
    with pytest.raises(LaunchError):
        allow_extension_microphone(profile, extension)
    assert not (profile / "Default" / "Preferences").exists()
    lock.unlink()
    lock.symlink_to(f"{socket.gethostname()}-99999999")
    allow_extension_microphone(profile, extension)
    assert (profile / "Default" / "Preferences").exists()
