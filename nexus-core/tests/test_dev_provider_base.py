import json
import subprocess
import sys

import pytest

SCRIPT = """
import json
from nexus.llmhub import providers
class Auth:
    base_url = "https://account.example/v1"
made = {k: getattr(providers.make(k, Auth()), "_base_url", None) for k in ("openai", "groq")}
print(json.dumps({"table": {k: v.base_url for k, v in providers.PROVIDERS.items()}, "made": made,
                  "claude": type(providers.make("claude", Auth())).__name__}))
"""


def load(env: dict[str, str]) -> dict:
    out = subprocess.run([sys.executable, "-c", SCRIPT], env={"PATH": "/usr/bin:/bin", **env},
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout)


def test_base_override_needs_dev_and_base() -> None:
    result = load({"NEXUS10_DEV": "1", "NEXUS_DEV_PROVIDER_BASE": "http://127.0.0.1:9/"})
    table = result["table"]
    assert table.pop("mock") == "mock://"
    assert table == {key: f"http://127.0.0.1:9/{key}" for key in table}
    assert result["claude"] == "DevAnthropic"


@pytest.mark.parametrize("env", [{"NEXUS10_DEV": "1"}, {"NEXUS_DEV_PROVIDER_BASE": "http://127.0.0.1:9"}])
def test_either_variable_alone_changes_nothing(env: dict[str, str]) -> None:
    result = load(env)
    assert result["table"]["openai"] == "https://api.openai.com/v1"
    assert result["claude"] == "AnthropicProvider"
