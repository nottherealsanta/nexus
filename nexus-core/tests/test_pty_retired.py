import pytest

from nexus.config import ConfigFile
from nexus.workers import registry


def test_legacy_pty_setting_never_enables_or_routes_worker(tmp_path, monkeypatch):
    monkeypatch.setenv("NEXUS10_HOME", str(tmp_path))
    (tmp_path / "config.toml").write_text('[workers]\nclaude_backend = "cli"\n')
    assert registry.external("claude-code/example")
    assert not registry.enabled("claude-code")
    assert "claude-code" not in registry.visible()
    assert registry.child_ref("claude/example") == "claude/example"
    with pytest.raises(ValueError, match="no longer available"):
        registry.require("claude-code")
    config = ConfigFile()
    with pytest.raises(ValueError, match="no longer available"):
        config.patch(config.read()["revision"], {"zmx.claude_backend": "zmx"}, [])
