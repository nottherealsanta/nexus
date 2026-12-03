"""Standalone launcher for browser-use, run by `uvx --from 'browser-use[cli]==...' python browser_launch.py <flag>`.

Not imported by Nexus and importing nothing of it: it runs inside browser-use's own environment.
browser-use 1.0 has no setting or environment variable for headless (`BROWSER_USE_HEADLESS` is ignored), and
`--mcp` / `--cli-mcp` build their own Chromium with `Browser('chromium', ...)`, including the fallback when the
user's Chrome cannot be attached. So this wraps `Browser.__init__` to default `headless` from
`NEXUS_BROWSER_HEADLESS` ("1" or "0") and then runs the stock CLI entry point. It also disables browser-use's automatic Playwright Chromium download.
"""
import functools
import os
import sys


def main() -> int | None:
    here = os.path.dirname(os.path.abspath(__file__))  # nexus/ holds an `mcp` package that would shadow the real one
    sys.path[:] = [p for p in sys.path if os.path.abspath(p or ".") != here]
    from browser_use.browser.browser import Browser
    from browser_use.cli import main as cli_main

    wanted = os.environ.get("NEXUS_BROWSER_HEADLESS")
    if wanted in ("0", "1"):
        original = Browser.__init__

        @functools.wraps(original)
        def init(self, *args, **kwargs):  # headless is keyword-only in practice; an explicit value still wins
            if kwargs.get("headless") is None:
                kwargs["headless"] = wanted == "1"
            return original(self, *args, **kwargs)

        Browser.__init__ = init
    from browser_use.mcp import cli_mcp

    def no_install() -> float:  # Nexus downloads only Nexus Chromium, and only on explicit consent (`nexus browser init`)
        raise RuntimeError("no browser is available; run `nexus browser init` or install Google Chrome or Chromium from your OS")

    cli_mcp._install_chromium = no_install
    sys.argv = ["browser-use", *sys.argv[1:]]
    return cli_main()


if __name__ == "__main__":
    sys.exit(main())
