"""The browser engines Core can drive, and the `browser.engine` setting's choices.

The agent's Nexus browser is one of three composable components: the CEF
`nexus-browser-engine` (paired with Rune's live pane), a separately installed
Chrome for Testing, or a system Chrome/Chromium/Edge. `auto` keeps the original
precedence: CEF, then Chrome for Testing, then a system browser. The user's own
browser (`browser: "user"`) is a separate feature, not an engine.
"""
from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

AUTO = "auto"
CEF = "cef"
CHROME_FOR_TESTING = "chrome-for-testing"
SYSTEM = "system"

CHOICES: tuple[str, ...] = (AUTO, CEF, CHROME_FOR_TESTING, SYSTEM)
DEFAULT = AUTO
AUTO_ORDER: tuple[str, ...] = (CEF, CHROME_FOR_TESTING, SYSTEM)
INSTALLABLE: tuple[str, ...] = (CEF, CHROME_FOR_TESTING)

LABELS = {
    AUTO: "Automatic",
    CEF: "Nexus engine (CEF)",
    CHROME_FOR_TESTING: "Chrome for Testing",
    SYSTEM: "System Chrome/Chromium/Edge",
}


@dataclass(frozen=True)
class Located:
    """An engine found on this machine."""

    engine: str
    name: str
    binary: Path
    is_nexus: bool


@dataclass(frozen=True)
class BrowserEngine:
    """Discovery and install for one engine family. Launching stays in `browser_launcher`."""

    id: str
    label: str
    live_viewer: bool
    locate: Callable[[], Located | None]
    install: Callable[[], int] | None = None
