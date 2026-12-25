#!/usr/bin/env python3
"""The terminal client's cases for `nexus check-apps`: the real binary in a pty, read through pyte.

Prints one JSON object per case. Run with nexus-core's Python (it has pyte).
"""
import fcntl
import json
import os
import pty
import select
import signal
import struct
import sys
import termios
import time
import urllib.request
from pathlib import Path

import pyte

binary, repo, shots = sys.argv[1], sys.argv[2], Path(sys.argv[3])
info = json.loads((Path(os.environ["NEXUS10_HOME"]) / "daemon.json").read_text())
control = Path(os.environ["CHECK_APPS_CONTROL"])

screen = pyte.Screen(150, 45)
stream = pyte.ByteStream(screen)
output = bytearray()

pid, fd = pty.fork()
if pid == 0:
    os.environ.update(NEXUS_TUI_NO_START="1", NEXUS10_REDUCED_MOTION="1", TERM="xterm-256color", COLORTERM="truecolor")
    os.chdir(repo)
    os.execv(binary, [binary, "--dark"])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 45, 150, 0, 0))
exited: int | None = None


def pump(seconds):
    end = time.time() + seconds
    while time.time() < end:
        if not select.select([fd], [], [], 0.05)[0]:
            continue
        try:
            data = os.read(fd, 65536)
        except OSError:
            data = b""
        if not data:
            time.sleep(0.05)
            return
        output.extend(data)
        stream.feed(data)
        if b"\x1b[6n" in data:
            os.write(fd, b"\x1b[1;1R")
        if b"\x1b[c" in data:  # Device attributes: the TUI holds input back until a terminal answers.
            os.write(fd, b"\x1b[?62;22c")


def text():
    return "\n".join(screen.display)


def wait(check, what, seconds=20):
    end = time.time() + seconds
    while time.time() < end:
        pump(0.1)
        if b"panicked at" in output:
            raise AssertionError("the TUI panicked: " + output[output.index(b"panicked at"):][:300].decode(errors="replace"))
        if check():
            return
    raise AssertionError(f"timed out after {seconds}s waiting for {what}")


def shown(needle):
    wait(lambda: needle in text(), f"{needle!r} on screen")


def keys(data, settle=0.3):
    os.write(fd, data.encode())
    pump(settle)


def submit(message):
    keys(message, 0.5)
    keys("\r")


def api(path):
    request = urllib.request.Request(info["url"] + path, headers={"authorization": "Bearer " + info["token"]})
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)


def messages(role):
    found = []
    for session in api("/api/snapshot")["sessions"]:
        for message in api(f"/api/session/{session['id']}/message"):
            if message["role"] == role:
                found.append("".join(part.get("text") or "" for part in message["parts"]).strip())
    return found


def once(message):
    count = messages("user").count(message)
    assert count == 1, f"{message!r} is in Core {count} times, expected once"


def start():
    shown("New session in check-repo")


def send():
    submit("tui hello")
    shown("ack: tui hello")
    once("tui hello")


def steer():
    submit("hold tui")
    shown("holding tui")
    submit("tui steer")
    wait(lambda: "tui steer" in text(), "the steer to show as pending")
    (control / "release-tui").touch()
    shown("ack: tui steer")
    once("hold tui")
    once("tui steer")


def interrupt():
    submit("hold tuistop")
    shown("holding tuistop")
    keys("\x1b", 0.5)
    if "interrupt" not in text().lower():
        keys("\x1b", 0.5)
    wait(lambda: not api("/api/snapshot").get("running"), "Core to stop the turn")
    shown("/continue")


def resume():
    submit("/continue")
    shown("continued tuistop")
    once("hold tuistop")


def leave():
    global exited
    os.write(fd, b"\x11")
    end = time.time() + 15
    while time.time() < end:
        pump(0.2)
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            exited = os.waitstatus_to_exitcode(status)
            break
    assert exited is not None, "the TUI did not quit on Ctrl+Q"
    assert exited == 0, f"the TUI exited with {exited}"
    assert b"panicked at" not in output, "the TUI printed a panic"


failed = False
try:
    for name, case in [("start", start), ("send", send), ("steer", steer), ("interrupt", interrupt),
                       ("continue", resume), ("quit", leave)]:
        began = time.time()
        error = None
        try:
            case()
        except Exception as caught:  # noqa: BLE001 - every failure is a case result
            error = f"{caught}"
            failed = True
        (shots / f"tui-{name}.txt").write_text(text())
        print(json.dumps({"case": f"tui {name}", "seconds": time.time() - began, "error": error}), flush=True)
finally:
    if exited is None:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    (shots / "tui-output.log").write_bytes(bytes(output))
sys.exit(1 if failed else 0)
