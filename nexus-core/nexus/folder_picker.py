"""Open a native folder picker on the Core host."""

import asyncio
import os
import shutil
import sys
from pathlib import Path


class PickerUnavailable(Exception):
    """The host cannot open a folder picker."""


async def pick(directory: str | None = None) -> str | None:
    initial = None
    if directory:
        try:
            candidate = Path(directory).expanduser().resolve()
            if candidate.is_dir():
                initial = str(candidate)
        except (OSError, RuntimeError, ValueError):
            pass

    if sys.platform == "darwin":
        script = ('on run argv\nactivate\n'
                  'if (count of argv) > 0 then\n'
                  'return POSIX path of (choose folder with prompt "Choose a project folder" default location (POSIX file (item 1 of argv)))\n'
                  'else\nreturn POSIX path of (choose folder with prompt "Choose a project folder")\nend if\nend run')
        args = ["osascript", "-e", script, *([initial] if initial else [])]
    elif sys.platform.startswith("linux"):
        if not (os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY")):
            raise PickerUnavailable("No graphical display is available on the Core host")
        if executable := shutil.which("zenity"):
            args = [executable, "--file-selection", "--directory", "--title=Choose a project folder"]
            if initial:
                args.append(f"--filename={initial.rstrip('/')}/")
        elif executable := shutil.which("kdialog"):
            args = [executable, "--getexistingdirectory", initial or ""]
        else:
            raise PickerUnavailable("Neither zenity nor kdialog is installed on the Core host")
    else:
        raise PickerUnavailable("No folder picker is available on this operating system")

    try:
        process = await asyncio.create_subprocess_exec(*args, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        try:
            stdout, stderr = await process.communicate()
        except asyncio.CancelledError:
            process.kill()
            await process.communicate()
            raise
    except OSError as exc:
        raise PickerUnavailable(f"Could not launch folder picker: {exc}") from exc
    error = stderr.decode(errors="replace").strip()
    if process.returncode:
        if process.returncode == 1 and (sys.platform != "darwin" or "-128" in error or "user canceled" in error.lower()):
            return None
        raise PickerUnavailable(error or f"Folder picker exited with status {process.returncode}")
    result = stdout.decode(errors="replace").rstrip("\n")
    if not result:
        raise PickerUnavailable("Folder picker returned an empty path")
    return str(Path(result).expanduser().resolve())
