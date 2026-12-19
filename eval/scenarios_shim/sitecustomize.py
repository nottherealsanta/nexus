"""Load the trials' mock scenarios into whichever Core checkout is running.

The runner puts the directory holding this file on PYTHONPATH and sets
NEXUS_EVAL_SCENARIOS to the trials checkout's mock scenarios directory. The
baseline Core does not know the new scenario modules; extending the package
path here registers them without changing any tracked baseline file.
"""

from __future__ import annotations

import importlib
import os
from pathlib import Path


def _install() -> None:
    extra = os.environ.get("NEXUS_EVAL_SCENARIOS")
    if not extra:
        return
    directory = Path(extra)
    if not directory.is_dir():
        return
    try:
        import nexus.mock.scenarios as scenarios
    except Exception:
        return
    if str(directory) not in scenarios.__path__:
        scenarios.__path__.append(str(directory))
    for path in sorted(directory.glob("eval_*.py")):
        try:
            module = importlib.import_module(f"nexus.mock.scenarios.{path.stem}")
            scenario = module.SCENARIO
            scenarios.CATALOG[scenario.name] = scenario
        except Exception:
            continue


_install()
