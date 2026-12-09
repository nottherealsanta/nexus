import asyncio

import pytest

from nexus import folder_picker


class Process:
    def __init__(self, code=0, out=b"/tmp/example/\n", err=b""):
        self.returncode = code
        self.out = out
        self.err = err

    async def communicate(self):
        return self.out, self.err


async def test_macos_arguments_and_results(monkeypatch, tmp_path):
    monkeypatch.setattr(folder_picker.sys, "platform", "darwin")
    directory = tmp_path / 'a "quote" \\ folder'
    directory.mkdir()
    calls = []
    process = Process(out=(str(directory) + "/\n").encode())

    async def spawn(*args, **kwargs):
        calls.append(args)
        return process

    monkeypatch.setattr(asyncio, "create_subprocess_exec", spawn)
    assert await folder_picker.pick(str(directory)) == str(directory)
    assert calls[0][:2] == ("osascript", "-e")
    assert calls[0][-1] == str(directory)
    assert str(directory) not in calls[0][2]
    assert "activate" in calls[0][2]
    process.returncode, process.err = 1, b'User canceled. (-128)'
    assert await folder_picker.pick(str(tmp_path / "missing")) is None
    assert len(calls[-1]) == 3
    process.err = b"unexpected failure"
    with pytest.raises(folder_picker.PickerUnavailable, match="unexpected failure"):
        await folder_picker.pick()


async def test_linux_picker_and_unavailable(monkeypatch, tmp_path):
    monkeypatch.setattr(folder_picker.sys, "platform", "linux")
    monkeypatch.delenv("DISPLAY", raising=False)
    monkeypatch.delenv("WAYLAND_DISPLAY", raising=False)
    with pytest.raises(folder_picker.PickerUnavailable, match="display"):
        await folder_picker.pick()
    monkeypatch.setenv("DISPLAY", ":1")
    monkeypatch.setattr(folder_picker.shutil, "which", lambda name: None)
    with pytest.raises(folder_picker.PickerUnavailable, match="zenity"):
        await folder_picker.pick()
    calls = []

    async def spawn(*args, **kwargs):
        calls.append(args)
        return Process(code=1)

    monkeypatch.setattr(asyncio, "create_subprocess_exec", spawn)
    monkeypatch.setattr(folder_picker.shutil, "which", lambda name: "/bin/zenity" if name == "zenity" else None)
    assert await folder_picker.pick(str(tmp_path)) is None
    assert calls[-1][-1] == f"--filename={tmp_path}/"
    monkeypatch.setattr(folder_picker.shutil, "which", lambda name: "/bin/kdialog" if name == "kdialog" else None)
    assert await folder_picker.pick(str(tmp_path)) is None
    assert calls[-1] == ("/bin/kdialog", "--getexistingdirectory", str(tmp_path))
